//! Isolated ephemeral PyTorch XPU worker orchestrator (`qwen_worker.py`)
//! via `suite-process`, strictly isolating `LD_LIBRARY_PATH` and enforcing GPU mutual exclusion.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use suite_process::{
    ProcessSpawner, SpawnSpec, prepare_log_start_offset, read_log_tail_from_offset,
};
use tokio_util::sync::CancellationToken;

use crate::gpu_guard::IntelArcGpuGuard;
use crate::whisper::WhisperBackend;

#[derive(Debug, Clone)]
pub struct QwenModelsStatus {
    pub ready: bool,
    pub dependencies_ready: bool,
    pub busy: bool,
    pub progress: u32,
    pub error: String,
    pub download_gb: f64,
}

/// Builds a clean environment for PyTorch XPU workers:
/// removes oneAPI `LD_LIBRARY_PATH` so PyTorch XPU loads its own bundled Intel runtime (§5.7 #1).
pub fn build_clean_xpu_env(project_root: &Path) -> HashMap<String, String> {
    let mut env: HashMap<String, String> = std::env::vars().collect();
    env.remove("LD_LIBRARY_PATH");
    env.insert(
        "ONEAPI_DEVICE_SELECTOR".to_string(),
        "level_zero:0".to_string(),
    );
    env.insert("HF_HUB_DISABLE_TELEMETRY".to_string(), "1".to_string());
    env.insert(
        "PYTHONPATH".to_string(),
        project_root.to_string_lossy().into_owned(),
    );
    env
}

pub fn find_xpu_python(project_root: &Path) -> Option<PathBuf> {
    let mut candidates = vec![project_root.join(".venv/bin/python")];
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        candidates.push(home.join("Programmi/UltraTranscribr/.venv/bin/python"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

pub fn inspect_qwen_models_status(project_root: &Path, models_dir: &Path) -> QwenModelsStatus {
    let has_py = find_xpu_python(project_root).is_some();
    let manifest_path = project_root.join("config/qwen-models.json");
    let mut download_gb = 6.2;
    let mut all_present = has_py && models_dir.is_dir();

    if let Ok(raw) = fs::read_to_string(&manifest_path)
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
        && let Some(models) = val.get("models").and_then(Value::as_object)
    {
        let mut total_bytes: u64 = 0;
        for (model_key, model_def) in models {
            if let Some(files) = model_def.get("files").and_then(Value::as_array) {
                for f in files {
                    total_bytes += f.get("bytes").and_then(Value::as_u64).unwrap_or(0);
                    if let Some(rel) = f.get("path").and_then(Value::as_str) {
                        let candidate = models_dir.join(model_key).join(rel);
                        if !candidate.is_file() {
                            all_present = false;
                        }
                    }
                }
            }
        }
        if total_bytes > 0 {
            download_gb = (total_bytes as f64 / 1_000_000_000.0 * 10.0).round() / 10.0;
        }
    }

    QwenModelsStatus {
        ready: all_present,
        dependencies_ready: has_py,
        busy: false,
        progress: if all_present { 100 } else { 0 },
        error: if has_py {
            String::new()
        } else {
            "Ambiente PyTorch XPU (.venv) non trovato. Esegui ./install.sh.".to_string()
        },
        download_gb,
    }
}

/// Runs one isolated stage of `core/qwen_worker.py` (`download`, `prepare`, `prepare_diar`,
/// `asr`, `ctc`, `qwen`, `combine`, `diar`, `demucs`, `diar_legacy`) under the strict
/// Intel Arc GPU lock (stopping and reaping `whisper-server` first).
#[allow(clippy::too_many_arguments)]
pub async fn run_xpu_worker_stage(
    project_root: &Path,
    stage: &str,
    source: &Path,
    work_dir: &Path,
    models_dir: &Path,
    diarization_models: Option<&Path>,
    speakers: u32,
    language: &str,
    whisper: &WhisperBackend,
    gpu_guard: &IntelArcGpuGuard,
    cancel: CancellationToken,
    on_progress: impl Fn(u32) + Send + Sync,
) -> Result<Value, String> {
    // 1. Stop & fully reap whisper-server BEFORE acquiring XPU lock (§5.7 #2)
    whisper.stop();
    let _gpu_lease = gpu_guard
        .acquire_for_xpu_worker()
        .map_err(|e| e.to_string())?;

    let python = find_xpu_python(project_root)
        .ok_or_else(|| "Python XPU worker (.venv/bin/python) non trovato".to_string())?;

    fs::create_dir_all(work_dir).map_err(|e| e.to_string())?;
    let log_path = work_dir.join(format!("{stage}.log"));
    let log_offset = prepare_log_start_offset(&log_path, 5 * 1024 * 1024).unwrap_or(0);

    let mut args = vec![
        "-m".to_string(),
        "core.qwen_worker".to_string(),
        "--stage".to_string(),
        stage.to_string(),
        "--source".to_string(),
        source.to_string_lossy().into_owned(),
        "--work".to_string(),
        work_dir.to_string_lossy().into_owned(),
        "--models".to_string(),
        models_dir.to_string_lossy().into_owned(),
        "--speakers".to_string(),
        speakers.to_string(),
        "--language".to_string(),
        language.to_string(),
    ];
    if let Some(dm) = diarization_models {
        args.push("--diarization-models".to_string());
        args.push(dm.to_string_lossy().into_owned());
    }

    let spec = SpawnSpec::new(&python, args)
        .with_env(build_clean_xpu_env(project_root))
        .with_cwd(project_root)
        .with_stdout_log(&log_path);

    let mut proc = ProcessSpawner::global()
        .spawn(spec)
        .map_err(|e| format!("Avvio worker XPU ({stage}) fallito: {e}"))?;

    let mut last_progress = 0u32;
    loop {
        if cancel.is_cancelled() {
            proc.stop_and_reap(Duration::from_secs(5));
            if matches!(proc.try_wait(), Ok(None)) {
                gpu_guard.mark_meeting_child_stuck();
            }
            return Err(format!("Stadio {stage} annullato"));
        }

        // Parse JSON progress lines from the log tail
        let tail = read_log_tail_from_offset(&log_path, log_offset, 4096);
        for line in tail.lines().rev() {
            if let Ok(val) = serde_json::from_str::<Value>(line.trim())
                && let Some(p) = val.get("progress").and_then(Value::as_u64)
            {
                let p = (p as u32).min(100);
                if p != last_progress {
                    last_progress = p;
                    on_progress(p);
                }
                break;
            }
        }

        match proc.try_wait() {
            Ok(Some(status)) => {
                let result_path = work_dir.join(format!("{stage}-result.json"));
                let parsed = fs::read_to_string(&result_path)
                    .ok()
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok());
                if status.success() {
                    on_progress(100);
                    return Ok(parsed.unwrap_or_else(|| serde_json::json!({ "success": true })));
                }
                let err_msg = parsed
                    .as_ref()
                    .and_then(|v| v.get("error").and_then(Value::as_str))
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        let t = read_log_tail_from_offset(&log_path, log_offset, 2000);
                        format!("Stadio {stage} fallito ({status}): {t}")
                    });
                return Err(err_msg);
            }
            Ok(None) => tokio::time::sleep(Duration::from_millis(200)).await,
            Err(e) => {
                proc.stop_and_reap(Duration::from_secs(5));
                return Err(format!("Errore monitoraggio worker {stage}: {e}"));
            }
        }
    }
}
