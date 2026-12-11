//! Ephemeral PyTorch XPU worker processes (`python -m core.xpu_worker`): speaker diarization
//! and Demucs.
//!
//! Each stage owns a process, so joining it releases the whole GPU context.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use suite_process::{ProcessSpawner, SpawnSpec, read_log_tail_from_offset};
use tokio::sync::OwnedMutexGuard;
use tokio_util::sync::CancellationToken;

use crate::asr::AsrBackend;
use crate::gpu_guard::{IntelArcGpuGuard, check_available_ram, read_mem_available_bytes};

#[derive(Debug, Clone, Default)]
pub struct MeetingModelsStatus {
    pub ready: bool,
    pub dependencies_ready: bool,
    pub busy: bool,
    pub progress: u32,
    pub error: String,
    pub download_mb: u64,
    /// The 2B transcription model is not installed (it is managed in Settings).
    pub transcription_model_missing: bool,
}

/// Local assets pinned by `config/meeting-models.json`.
pub struct MeetingManifest {
    root: PathBuf,
    manifest: Value,
}

impl MeetingManifest {
    pub fn load(project_root: &Path, models_root: &Path) -> Result<Self, String> {
        let path = project_root.join("config/meeting-models.json");
        let raw = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self {
            root: models_root.to_path_buf(),
            manifest: serde_json::from_str(&raw).map_err(|e| e.to_string())?,
        })
    }

    fn models(&self) -> &[Value] {
        self.manifest
            .get("models")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn model_dir(&self, model: &Value) -> Option<PathBuf> {
        let name = model.get("name").and_then(Value::as_str)?;
        let dir = model.get("directory").and_then(Value::as_str);
        Some(self.root.join(dir.unwrap_or(name)))
    }

    pub fn path(&self, name: &str) -> Option<PathBuf> {
        let model = self
            .models()
            .iter()
            .find(|m| m.get("name").and_then(Value::as_str) == Some(name))?;
        self.model_dir(model)
    }

    /// Directory expected by the diarization manager (parent of the Community-1 snapshot).
    pub fn diarization_root(&self) -> Option<PathBuf> {
        self.path("community3")?.parent().map(Path::to_path_buf)
    }

    fn files(&self) -> impl Iterator<Item = (Option<PathBuf>, u64)> + '_ {
        self.models().iter().flat_map(move |model| {
            let dir = self.model_dir(model);
            model
                .get("files")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(move |f| {
                    let name = f.get("name").and_then(Value::as_str);
                    (
                        dir.as_ref().zip(name).map(|(d, n)| d.join(n)),
                        f.get("bytes").and_then(Value::as_u64).unwrap_or(0),
                    )
                })
        })
    }

    pub fn complete(&self) -> bool {
        let mut any = false;
        self.files().all(|(path, bytes)| {
            any = true;
            path.and_then(|p| fs::metadata(p).ok())
                .is_some_and(|m| m.is_file() && m.len() == bytes)
        }) && any
    }

    pub fn download_mb(&self) -> u64 {
        let total: u64 = self.files().map(|(_, bytes)| bytes).sum();
        total.div_ceil(1_000_000)
    }
}

pub fn inspect_meeting_models_status(
    project_root: &Path,
    models_dir: &Path,
) -> MeetingModelsStatus {
    let has_python = find_xpu_python(project_root).is_some();
    let mut status = MeetingModelsStatus {
        dependencies_ready: has_python,
        ..Default::default()
    };
    if !has_python {
        status.error = "Ambiente PyTorch XPU (.venv) non trovato. Esegui ./install.sh.".to_string();
    }
    match MeetingManifest::load(project_root, models_dir) {
        Ok(manifest) => {
            status.download_mb = manifest.download_mb();
            status.ready = has_python && manifest.complete();
        }
        Err(e) => status.error = format!("Elenco modelli riunioni non leggibile: {e}"),
    }
    status
}

/// PyTorch XPU loads its own bundled Intel runtime: oneAPI must not leak into its library path.
pub(crate) fn clean_xpu_env(project_root: &Path, stage: &str) -> HashMap<String, String> {
    let mut env: HashMap<String, String> = std::env::vars().collect();
    env.remove("LD_LIBRARY_PATH");
    env.entry("ONEAPI_DEVICE_SELECTOR".to_string())
        .or_insert_with(|| "level_zero:0".to_string());
    let offline = if matches!(stage, "download" | "diar_legacy") {
        "0"
    } else {
        "1"
    };
    for (key, value) in [
        ("HF_HUB_DISABLE_TELEMETRY", "1"),
        ("HF_HUB_OFFLINE", offline),
        ("OMP_NUM_THREADS", "2"),
        ("PYTHONDONTWRITEBYTECODE", "1"),
        ("PYTHONUNBUFFERED", "1"),
    ] {
        env.insert(key.to_string(), value.to_string());
    }
    env.insert(
        "PYTHONPATH".to_string(),
        project_root.to_string_lossy().into_owned(),
    );
    env
}

pub fn find_xpu_python(project_root: &Path) -> Option<PathBuf> {
    let mut candidates = vec![project_root.join(".venv/bin/python")];
    if let Some(dir) = std::env::var_os("ULTRATRANSCRIBR_INSTALL_DIR").map(PathBuf::from) {
        candidates.push(dir.join(".venv/bin/python"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Takes the GPU for a worker sequence: refuses while the transcription engine has active
/// users, then stops it.
pub fn acquire_engine(
    asr: &AsrBackend,
    guard: &IntelArcGpuGuard,
) -> Result<OwnedMutexGuard<()>, String> {
    let lease = guard.acquire_for_xpu_worker().map_err(|e| e.to_string())?;
    if !asr.stop_unused()? {
        return Err(
            "Il motore di trascrizione è in uso da un'altra trascrizione o dalla dettatura: \
             terminala e riprova."
                .to_string(),
        );
    }
    // Only now: an idle transcription engine holds gigabytes.
    check_available_ram(read_mem_available_bytes()).map_err(|e| e.to_string())?;
    Ok(lease)
}

pub struct XpuStage<'a> {
    pub project_root: &'a Path,
    pub stage: &'a str,
    pub source: &'a Path,
    pub work_dir: &'a Path,
    pub models_dir: &'a Path,
    pub diarization_models: Option<&'a Path>,
    pub speakers: u32,
    pub logs_dir: &'a Path,
}

/// Runs one stage to completion. The caller holds the engine lease from [`acquire_engine`]
/// (the `download` stage needs none).
pub async fn run_xpu_stage(
    job: XpuStage<'_>,
    guard: &IntelArcGpuGuard,
    cancel: &CancellationToken,
    on_progress: impl Fn(u32) + Send + Sync,
) -> Result<Value, String> {
    let stage = job.stage;
    let python = find_xpu_python(job.project_root).ok_or_else(|| {
        "Ambiente PyTorch XPU (.venv) non trovato. Esegui ./install.sh.".to_string()
    })?;
    fs::create_dir_all(job.work_dir).map_err(|e| e.to_string())?;
    fs::create_dir_all(job.logs_dir).map_err(|e| e.to_string())?;
    // Kept after the job: the only evidence when a worker dies without a result file.
    let log_path = job.logs_dir.join(format!("xpu-{stage}.log"));
    let _ = fs::remove_file(&log_path);

    let mut args = vec![
        "-m".to_string(),
        "core.xpu_worker".to_string(),
        "--stage".to_string(),
        stage.to_string(),
        "--source".to_string(),
        job.source.to_string_lossy().into_owned(),
        "--work".to_string(),
        job.work_dir.to_string_lossy().into_owned(),
        "--models".to_string(),
        job.models_dir.to_string_lossy().into_owned(),
        "--speakers".to_string(),
        job.speakers.to_string(),
    ];
    if let Some(dir) = job.diarization_models {
        args.push("--diarization-models".to_string());
        args.push(dir.to_string_lossy().into_owned());
    }
    let mut env = clean_xpu_env(job.project_root, stage);
    // Worker temporaries share the fate of the job directory instead of accumulating in /tmp.
    env.insert(
        "TMPDIR".to_string(),
        job.work_dir.to_string_lossy().into_owned(),
    );
    let spec = SpawnSpec::new(&python, args)
        .with_env(env)
        .with_cwd(job.project_root)
        .with_stdout_log(&log_path);
    let mut process = ProcessSpawner::global()
        .spawn(spec)
        .map_err(|e| format!("Avvio del componente {stage} fallito: {e}"))?;

    let mut last_progress = None;
    let mut memory_checked = Instant::now();
    let failure = loop {
        if cancel.is_cancelled() {
            break "Operazione annullata".to_string();
        }
        if stage != "download" && memory_checked.elapsed() >= Duration::from_secs(1) {
            memory_checked = Instant::now();
            if let Err(e) = check_available_ram(read_mem_available_bytes()) {
                break e.to_string();
            }
        }
        if let Some(p) = latest_progress(&read_log_tail_from_offset(&log_path, 0, 4096))
            && last_progress != Some(p)
        {
            last_progress = Some(p);
            on_progress(p);
        }
        match process.try_wait() {
            Ok(Some(status)) => {
                let result = fs::read_to_string(job.work_dir.join(format!("{stage}-result.json")))
                    .ok()
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok());
                if status.success() {
                    on_progress(100);
                    return Ok(result.unwrap_or_else(|| json!({ "success": true })));
                }
                return Err(result
                    .as_ref()
                    .and_then(|v| v.get("error").and_then(Value::as_str))
                    .filter(|e| !e.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        format!(
                            "Il componente {stage} si è interrotto ({status}). Log: {}",
                            log_path.display()
                        )
                    }));
            }
            Ok(None) => tokio::time::sleep(Duration::from_millis(200)).await,
            Err(e) => break format!("Errore durante il controllo del componente {stage}: {e}"),
        }
    };
    process.stop_and_reap(Duration::from_secs(3));
    if matches!(process.try_wait(), Ok(None)) {
        guard.mark_child_stuck(process.pid());
    }
    Err(failure)
}

fn latest_progress(tail: &str) -> Option<u32> {
    tail.lines().rev().find_map(|line| {
        serde_json::from_str::<Value>(line.trim())
            .ok()?
            .get("progress")?
            .as_u64()
            .map(|p| p.min(100) as u32)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(dir: &Path) -> MeetingManifest {
        fs::create_dir_all(dir.join("config")).unwrap();
        fs::write(
            dir.join("config/meeting-models.json"),
            json!({"models": [
                {"name": "extra", "files": [{"name": "a.bin", "bytes": 3}]},
                {"name": "community3", "directory": "diarization/community-1",
                 "files": [{"name": "b.bin", "bytes": 2}]},
            ]})
            .to_string(),
        )
        .unwrap();
        MeetingManifest::load(dir, &dir.join("models")).unwrap()
    }

    #[test]
    fn manifest_list_drives_readiness() {
        let dir = tempfile::tempdir().unwrap();
        let m = manifest(dir.path());
        assert!(!m.complete());
        let models = dir.path().join("models");
        fs::create_dir_all(models.join("extra")).unwrap();
        fs::create_dir_all(models.join("diarization/community-1")).unwrap();
        fs::write(models.join("extra/a.bin"), b"123").unwrap();
        fs::write(models.join("diarization/community-1/b.bin"), b"1").unwrap();
        assert!(!m.complete(), "truncated file must not count as installed");
        fs::write(models.join("diarization/community-1/b.bin"), b"12").unwrap();
        assert!(m.complete());
        assert_eq!(m.diarization_root(), Some(models.join("diarization")));
    }

    #[test]
    fn repository_manifest_is_readable() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let m = MeetingManifest::load(&root, Path::new("/nonexistent")).unwrap();
        assert!(m.download_mb() > 0);
        assert!(m.diarization_root().is_some());
        assert!(!m.complete());
    }

    #[test]
    fn progress_is_read_from_the_last_json_line() {
        assert_eq!(
            latest_progress("{\"progress\": 3}\nnoise\n{\"progress\": 42}\nwarning"),
            Some(42)
        );
        assert_eq!(latest_progress("noise"), None);
    }
}
