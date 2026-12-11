//! Coherent process environment for the SYCL CrispASR server.
//!
//! oneAPI must come *before* the application libraries: the `.venv` ships the older Intel runtime
//! bundled with PyTorch XPU, and loading its UR adapters makes the ggml SYCL backend abort at startup.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use ut_core::constants::SyclDefaults;

pub const ONEAPI_SETVARS: &str = "/opt/intel/oneapi/setvars.sh";
const SETVARS_TIMEOUT: Duration = Duration::from_secs(15);

/// `LD_LIBRARY_PATH` exported by `setvars.sh` in a clean shell (empty when oneAPI is absent).
fn oneapi_library_path() -> &'static str {
    static PATH: OnceLock<String> = OnceLock::new();
    PATH.get_or_init(|| {
        if !Path::new(ONEAPI_SETVARS).is_file() {
            return String::new();
        }
        let Ok(mut child) = Command::new("bash")
            .args([
                "-c",
                "SETVARS_ARGS=--force source \"$1\" >/dev/null 2>&1 && printf '%s' \"${LD_LIBRARY_PATH:-}\"",
                "ultratranscribr",
                ONEAPI_SETVARS,
            ])
            .env_remove("LD_LIBRARY_PATH")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return String::new();
        };
        let deadline = Instant::now() + SETVARS_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => {
                    let mut out = String::new();
                    if let Some(mut stdout) = child.stdout.take() {
                        let _ = stdout.read_to_string(&mut out);
                    }
                    return out.trim().to_string();
                }
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    tracing::error!("Lettura dell'ambiente oneAPI fallita: {ONEAPI_SETVARS}");
                    return String::new();
                }
            }
        }
    })
}

/// oneAPI first, then the application libraries, then whatever was inherited; no duplicates.
pub fn merge_library_path(oneapi: &str, app_dirs: &[PathBuf], inherited: &str) -> String {
    let app: Vec<String> = app_dirs
        .iter()
        .map(|d| d.to_string_lossy().into_owned())
        .collect();
    let mut parts: Vec<&str> = Vec::new();
    for dir in oneapi
        .split(':')
        .chain(app.iter().map(String::as_str))
        .chain(inherited.split(':'))
    {
        if !dir.is_empty() && !parts.contains(&dir) {
            parts.push(dir);
        }
    }
    parts.join(":")
}

pub fn build_asr_sycl_env(project_root: &Path) -> HashMap<String, String> {
    let mut env: HashMap<String, String> = std::env::vars().collect();
    let app_dirs: Vec<PathBuf> = [project_root.join(".venv/lib"), project_root.join("lib")]
        .into_iter()
        .filter(|d| d.is_dir())
        .collect();
    let inherited = env.get("LD_LIBRARY_PATH").cloned().unwrap_or_default();
    env.insert(
        "LD_LIBRARY_PATH".to_string(),
        merge_library_path(oneapi_library_path(), &app_dirs, &inherited),
    );
    env.insert("GGML_SYCL".to_string(), "1".to_string());
    env.insert("ZES_ENABLE_SYSMAN".to_string(), "1".to_string());
    env.entry("ONEAPI_DEVICE_SELECTOR".to_string())
        .or_insert_with(|| SyclDefaults::ONEAPI_DEVICE_SELECTOR.to_string());
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oneapi_libraries_precede_the_application_runtime() {
        let merged = merge_library_path(
            "/opt/intel/lib:/opt/intel/tbb",
            &[PathBuf::from("/app/.venv/lib")],
            "/usr/custom:/opt/intel/lib",
        );
        assert_eq!(
            merged,
            "/opt/intel/lib:/opt/intel/tbb:/app/.venv/lib:/usr/custom"
        );
    }
}
