//! XDG directory layout matching `config/constants.py::AppMeta`.

use std::path::{Path, PathBuf};

use suite_platform::{XdgPaths, ensure_dir_0700};
use ut_core::constants::AppMeta;

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub settings_path: PathBuf,
    pub log_path: PathBuf,
    pub dictation_portal_state_path: PathBuf,
    pub data_dir: PathBuf,
    pub transcripts_dir: PathBuf,
    pub meetings_dir: PathBuf,
    pub recordings_dir: PathBuf,
    pub dictation_metrics_path: PathBuf,
    pub cache_dir: PathBuf,
    pub models_dir: PathBuf,
    pub diarization_models_dir: PathBuf,
    pub english_models_dir: PathBuf,
    pub audio_routes_path: PathBuf,
}

impl AppPaths {
    pub fn from_env() -> Self {
        let xdg = XdgPaths::for_app(AppMeta::XDG_DIR_NAME);
        Self::from_roots(xdg.config_dir, xdg.data_dir, xdg.cache_dir)
    }

    pub fn from_roots(config_dir: PathBuf, data_dir: PathBuf, cache_dir: PathBuf) -> Self {
        Self {
            settings_path: config_dir.join(AppMeta::SETTINGS_FILENAME),
            log_path: config_dir.join(AppMeta::LOG_FILENAME),
            dictation_portal_state_path: config_dir.join(AppMeta::DICTATION_PORTAL_STATE_FILENAME),
            transcripts_dir: data_dir.join("transcripts"),
            meetings_dir: data_dir.join("meetings"),
            recordings_dir: data_dir.join("recordings"),
            dictation_metrics_path: data_dir.join(AppMeta::DICTATION_METRICS_FILENAME),
            models_dir: cache_dir.join("models").join("gguf"),
            diarization_models_dir: cache_dir.join("models").join("diarization"),
            english_models_dir: cache_dir.join("models").join("english"),
            audio_routes_path: cache_dir.join("audio_routes.json"),
            config_dir,
            data_dir,
            cache_dir,
        }
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        for dir in [
            &self.config_dir,
            &self.data_dir,
            &self.transcripts_dir,
            &self.meetings_dir,
            &self.recordings_dir,
            &self.cache_dir,
            &self.models_dir,
        ] {
            let _ = ensure_dir_0700(dir);
            if !dir.exists() {
                std::fs::create_dir_all(dir)?;
            }
        }
        Ok(())
    }

    /// Resolves the project root containing `core/qwen_worker.py` and `.venv/bin/whisper-server`.
    pub fn discover_project_root() -> PathBuf {
        if let Ok(explicit) = std::env::var("ULTRATRANSCRIBR_ROOT") {
            let p = PathBuf::from(explicit);
            if p.is_dir() {
                return p;
            }
        }
        if let Ok(cwd) = std::env::current_dir()
            && cwd.join("core").join("qwen_worker.py").is_file()
        {
            return cwd;
        }
        if let Ok(exe) = std::env::current_exe() {
            for ancestor in exe.ancestors() {
                if ancestor.join("core").join("qwen_worker.py").is_file() {
                    return ancestor.to_path_buf();
                }
            }
        }
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            let prog = home.join("Programmi").join("UltraTranscribr");
            if prog.is_dir() {
                return prog;
            }
            let dev = home.join("Sviluppo").join("UltraTranscribr");
            if dev.is_dir() {
                return dev;
            }
        }
        Path::new(".").to_path_buf()
    }
}
