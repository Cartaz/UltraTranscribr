//! Non-destructive verification of an installation (`ultratranscribr --check`).

use std::path::Path;
use std::process::{Command, Stdio};

use tokio_util::sync::CancellationToken;
use ut_core::constants::ProcessDefaults;
use ut_core::dictation_metrics::DictationMetricSample;

use crate::paths::AppPaths;
use crate::sycl_env::{ONEAPI_SETVARS, build_whisper_sycl_env};
use crate::whisper::{find_whisper_server, verify_sycl_binary};
use crate::whisper_models::WhisperModelManager;
use crate::xpu_worker::{clean_xpu_env, find_xpu_python};

const LIBRARY_DIRS: [&str; 4] = [
    "/usr/lib",
    "/usr/lib64",
    "/usr/lib/x86_64-linux-gnu",
    "/usr/local/lib",
];

/// Prints the report and tells whether every required component works.
pub fn run(paths: &AppPaths) -> bool {
    let root = AppPaths::discover_project_root();
    let mut ok = true;
    let mut report = |name: &str, result: Result<String, String>| {
        let (marker, detail) = match result {
            Ok(detail) => ("OK", detail),
            Err(detail) => {
                ok = false;
                ("ERRORE", detail)
            }
        };
        println!("[{marker:6}] {name}: {detail}");
    };
    report("Cartella programma", project_root(&root));
    report("Intel oneAPI", existing(Path::new(ONEAPI_SETVARS)));
    report("Level Zero", library("libze_loader.so"));
    report("Intel Compute Runtime", library("libze_intel_gpu.so"));
    report("GPU Intel", intel_gpu());
    for tool in ["ffmpeg", "ffprobe"] {
        report(tool, version_of(tool));
    }
    report("whisper-server SYCL", whisper_server(&root));
    let models = WhisperModelManager::new(paths.models_dir.clone());
    report(
        "Modello Whisper",
        models
            .cached_model_path(ProcessDefaults::MODEL_SIZE)
            .map(|p| p.display().to_string())
            .ok_or_else(|| format!("{} non installato", ProcessDefaults::MODEL_SIZE)),
    );
    report(
        "Modello VAD",
        models
            .cached_vad_path()
            .map(|p| p.display().to_string())
            .ok_or_else(|| "non installato".to_string()),
    );
    let worker = python_worker(&root);
    dictation_desktop();
    worker && ok
}

/// Latency summary of the dictation sessions recorded so far.
pub fn dictation_report(path: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let samples: Vec<DictationMetricSample> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(summarize_samples(&samples))
}

/// Checks only the native transcription server of the current installation.
pub fn check_whisper() -> Result<String, String> {
    whisper_server(&AppPaths::discover_project_root())
}

/// Downloads the default Whisper model and the VAD model, when missing.
pub fn prepare_models(paths: &AppPaths) -> Result<(), String> {
    let models = WhisperModelManager::new(paths.models_dir.clone());
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?
        .block_on(async {
            let last = std::sync::atomic::AtomicU64::new(u64::MAX);
            let asr = models
                .download_model(
                    ProcessDefaults::MODEL_SIZE,
                    CancellationToken::new(),
                    |done, total| {
                        let percent = done * 100 / total.max(1);
                        if last.swap(percent, std::sync::atomic::Ordering::Relaxed) != percent {
                            println!("{}: {percent}%", ProcessDefaults::MODEL_SIZE);
                        }
                    },
                )
                .await?;
            println!("Whisper: {}", asr.display());
            let vad = models.ensure_vad_model(CancellationToken::new()).await?;
            println!("VAD: {}", vad.display());
            Ok(())
        })
}

fn project_root(root: &Path) -> Result<String, String> {
    if root.join("core/qwen_worker.py").is_file() {
        Ok(root.display().to_string())
    } else {
        Err(format!("core/qwen_worker.py assente in {}", root.display()))
    }
}

fn existing(path: &Path) -> Result<String, String> {
    if path.is_file() {
        Ok(path.display().to_string())
    } else {
        Err(format!("{} non trovato", path.display()))
    }
}

fn library(prefix: &str) -> Result<String, String> {
    LIBRARY_DIRS
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flat_map(|entries| entries.flatten())
        .find(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
        .map(|entry| entry.path().display().to_string())
        .ok_or_else(|| format!("{prefix} non trovata"))
}

fn intel_gpu() -> Result<String, String> {
    std::fs::read_dir("/sys/class/drm")
        .into_iter()
        .flat_map(|entries| entries.flatten())
        .find(|entry| {
            entry.file_name().to_string_lossy().starts_with("renderD")
                && std::fs::read_to_string(entry.path().join("device/vendor"))
                    .is_ok_and(|vendor| vendor.trim() == "0x8086")
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .ok_or_else(|| "nessuna GPU Intel rilevata".to_string())
}

fn version_of(tool: &str) -> Result<String, String> {
    let output = Command::new(tool)
        .arg("-version")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("non avviabile: {e}"))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let version: Vec<&str> = text.split_whitespace().take(3).collect();
    Ok(version.join(" "))
}

fn whisper_server(root: &Path) -> Result<String, String> {
    let binary = find_whisper_server(root).ok_or_else(|| "non trovato".to_string())?;
    verify_sycl_binary(&binary, root)?;
    let probe = Command::new(&binary)
        .arg("--help")
        .envs(build_whisper_sycl_env(root))
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("non avviabile: {e}"))?;
    if !probe.status.success() {
        let detail = String::from_utf8_lossy(&probe.stderr);
        let last = detail.lines().last().unwrap_or_default();
        return Err(format!("{} non avviabile: {last}", binary.display()));
    }
    Ok(binary.display().to_string())
}

/// The worker prints its own report lines.
fn python_worker(root: &Path) -> bool {
    let run = || {
        let python =
            find_xpu_python(root).ok_or_else(|| "Python non trovato in .venv".to_string())?;
        Command::new(python)
            .args(["-m", "core.environment_check"])
            .current_dir(root)
            .env_clear()
            .envs(clean_xpu_env(root, "check"))
            .stdin(Stdio::null())
            .status()
            .map_err(|e| format!("non avviabile: {e}"))
    };
    run().map_or_else(
        |detail| {
            println!("[ERRORE] Worker XPU: {detail}");
            false
        },
        |status| status.success(),
    )
}

/// What global dictation needs from the desktop. Never fatal: the rest works without it.
fn dictation_desktop() {
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let report = |name: &str, ok: bool, detail: &str| {
        println!("[{:6}] {name}: {detail}", if ok { "OK" } else { "AVVISO" });
    };
    report(
        "Dettatura: sessione Wayland",
        session == "wayland",
        &session,
    );
    let interfaces = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
        .and_then(|runtime| runtime.block_on(portal_interfaces()));
    match interfaces {
        Ok(xml) => {
            for name in ["GlobalShortcuts", "RemoteDesktop"] {
                let found = xml.contains(&format!("org.freedesktop.portal.{name}"));
                report(
                    "Dettatura: portale",
                    found,
                    &format!("{name} {}", if found { "disponibile" } else { "assente" }),
                );
            }
        }
        Err(e) => report("Dettatura: portale", false, &e),
    }
}

async fn portal_interfaces() -> Result<String, String> {
    let call = async {
        let bus = zbus::Connection::session().await?;
        let portal = zbus::fdo::IntrospectableProxy::builder(&bus)
            .destination("org.freedesktop.portal.Desktop")?
            .path("/org/freedesktop/portal/desktop")?
            .build()
            .await?;
        portal.introspect().await.map_err(zbus::Error::from)
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), call)
        .await
        .map_err(|_| "nessuna risposta".to_string())?
        .map_err(|e| e.to_string())
}

fn summarize_samples(samples: &[DictationMetricSample]) -> String {
    type Metric = fn(&DictationMetricSample) -> Option<f64>;
    let metrics: [(&str, Metric); 5] = [
        ("attivazione -> ascolto", |s| s.activation_to_listening_ms),
        ("attivazione -> primo testo", |s| {
            s.activation_to_first_commit_ms
        }),
        ("attivazione -> primo inserimento", |s| {
            s.activation_to_first_insert_ms
        }),
        ("finalizzazione", |s| s.finalization_ms),
        ("attesa massima in coda", |s| Some(s.max_queue_wait_ms)),
    ];
    let mut lines = vec![format!("Sessioni: {}", samples.len())];
    for (name, metric) in metrics {
        let mut values: Vec<f64> = samples.iter().filter_map(metric).collect();
        values.sort_by(f64::total_cmp);
        let missing = samples.len() - values.len();
        let line = if values.is_empty() {
            format!("{name}: nessun dato ({missing} mancanti)")
        } else {
            let rank = |q: f64| values[((q * values.len() as f64).ceil() as usize).max(1) - 1];
            let middle = values.len() / 2;
            let median = if values.len() % 2 == 1 {
                values[middle]
            } else {
                (values[middle - 1] + values[middle]) / 2.0
            };
            format!(
                "{name}: mediana {median:.0} ms, p95 {:.0} ms, massimo {:.0} ms ({missing} mancanti)",
                rank(0.95),
                rank(1.0)
            )
        };
        lines.push(line);
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictation_report_counts_missing_measures() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metrics.jsonl");
        let row = |listening: &str| {
            format!(
                r#"{{"activation_to_listening_ms":{listening},"activation_to_first_commit_ms":null,"activation_to_first_insert_ms":null,"finalization_ms":1.0,"max_queue_wait_ms":0.0}}"#
            )
        };
        let text = [row("100.0"), row("null"), row("300.0")].join("\n");
        std::fs::write(&path, text).unwrap();
        let report = dictation_report(&path).unwrap();
        assert!(report.contains("Sessioni: 3"));
        assert!(report.contains(
            "attivazione -> ascolto: mediana 200 ms, p95 300 ms, massimo 300 ms (1 mancanti)"
        ));
        assert!(report.contains("attivazione -> primo testo: nessun dato (3 mancanti)"));
    }
}
