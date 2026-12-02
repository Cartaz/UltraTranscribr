//! Persistent settings, portal restore token, and dictation metrics JSONL stores.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::json;
use suite_platform::atomic_write_bytes;
use ut_core::dictation_metrics::DictationMetricSample;
use ut_core::settings::Settings;

#[derive(Debug, Clone)]
pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Settings {
        match fs::read_to_string(&self.path) {
            Ok(raw) => Settings::from_json_str(&raw),
            Err(_) => Settings::default(),
        }
    }

    pub fn save(&self, settings: &Settings) -> Result<(), String> {
        let validated = settings.clone().validate().map_err(|e| e.0)?;
        let json = serde_json::to_string_pretty(&validated)
            .map_err(|e| format!("Errore serializzazione impostazioni: {e}"))?;
        atomic_write_bytes(&self.path, json.as_bytes(), 0o600)
            .map_err(|e| format!("Errore salvataggio impostazioni: {e}"))
    }
}

/// Private store for RemoteDesktop `restore_token` (`dictation-portal.json`),
/// matching `core/dictation_portal_state.py`.
#[derive(Debug, Clone)]
pub struct DictationPortalStateStore {
    path: PathBuf,
}

impl DictationPortalStateStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn restore_token(&self) -> Option<String> {
        let raw = fs::read_to_string(&self.path).ok()?;
        let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
        let tok = val.get("remote_desktop_restore_token")?.as_str()?;
        if tok.is_empty() || tok.len() > 8192 {
            return None;
        }
        Some(tok.to_string())
    }

    pub fn set_restore_token(&self, token: Option<&str>) -> Result<(), String> {
        match token {
            None => {
                if self.path.exists() {
                    fs::remove_file(&self.path)
                        .map_err(|e| format!("Impossibile rimuovere lo stato portal: {e}"))?;
                }
                Ok(())
            }
            Some(tok) => {
                if tok.is_empty() || tok.len() > 8192 {
                    return Err("restore token RemoteDesktop non valido".to_string());
                }
                let payload = json!({ "remote_desktop_restore_token": tok }).to_string();
                atomic_write_bytes(&self.path, payload.as_bytes(), 0o600)
                    .map_err(|e| format!("Errore salvataggio stato portal: {e}"))
            }
        }
    }
}

/// Append-only JSONL latency log matching `core/dictation_metrics.py`.
pub struct DictationMetricsStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl DictationMetricsStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    pub fn append(&self, sample: &DictationMetricSample) -> Result<(), String> {
        let _guard = self.lock.lock().map_err(|_| "lock poisoned".to_string())?;
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let line = serde_json::to_string(sample).map_err(|e| e.to_string())?;
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| e.to_string())?;
        writeln!(f, "{line}").map_err(|e| e.to_string())
    }
}
