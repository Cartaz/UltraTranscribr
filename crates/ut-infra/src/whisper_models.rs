//! Resumable, revision-pinned and hash-verified download of the Whisper and VAD models.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use ut_core::models::hex_lower;

struct ModelAsset {
    model: &'static str,
    repo: &'static str,
    revision: &'static str,
    filename: &'static str,
    bytes: u64,
    sha256: &'static str,
}

const WHISPER_REPO: &str = "ggerganov/whisper.cpp";
const WHISPER_REVISION: &str = "5359861c739e955e79d9a303bcbc70fb988958b1";

const ASR_ASSETS: &[ModelAsset] = &[
    ModelAsset {
        model: "large-v3",
        repo: WHISPER_REPO,
        revision: WHISPER_REVISION,
        filename: "ggml-large-v3.bin",
        bytes: 3_095_033_483,
        sha256: "64d182b440b98d5203c4f9bd541544d84c605196c4f7b845dfa11fb23594d1e2",
    },
    ModelAsset {
        model: "large-v3-turbo",
        repo: WHISPER_REPO,
        revision: WHISPER_REVISION,
        filename: "ggml-large-v3-turbo.bin",
        bytes: 1_624_555_275,
        sha256: "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69",
    },
    ModelAsset {
        model: "medium",
        repo: WHISPER_REPO,
        revision: WHISPER_REVISION,
        filename: "ggml-medium.bin",
        bytes: 1_533_763_059,
        sha256: "6c14d5adee5f86394037b4e4e8b59f1673b6cee10e3cf0b11bbdbee79c156208",
    },
];

const VAD_ASSET: ModelAsset = ModelAsset {
    model: "vad",
    repo: "ggml-org/whisper-vad",
    revision: "9ffd54a1e1ee413ddf265af9913beaf518d1639b",
    filename: "ggml-silero-v6.2.0.bin",
    bytes: 885_098,
    sha256: "2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987",
};

#[derive(Debug, Clone)]
pub struct WhisperModelInfo {
    pub model: String,
    pub filename: String,
    pub path: PathBuf,
    pub installed: bool,
    pub size_bytes: u64,
    pub partial_bytes: u64,
    pub expected_bytes: u64,
}

pub struct WhisperModelManager {
    models_dir: PathBuf,
    /// One download at a time: two would write the same partial file.
    fetching: tokio::sync::Mutex<()>,
}

impl WhisperModelManager {
    pub fn new(models_dir: PathBuf) -> Self {
        Self {
            models_dir,
            fetching: tokio::sync::Mutex::new(()),
        }
    }

    fn asset(model: &str) -> Result<&'static ModelAsset, String> {
        ASR_ASSETS
            .iter()
            .find(|a| a.model == model)
            .ok_or_else(|| format!("modello non valido: {model}"))
    }

    pub fn get_model_info(&self, model: &str) -> Result<WhisperModelInfo, String> {
        let asset = Self::asset(model)?;
        let path = self.models_dir.join(asset.filename);
        let size_bytes = file_size(&path);
        Ok(WhisperModelInfo {
            model: model.to_string(),
            filename: asset.filename.to_string(),
            installed: size_bytes == asset.bytes,
            size_bytes,
            partial_bytes: file_size(&self.part_path(asset)),
            expected_bytes: asset.bytes,
            path,
        })
    }

    /// Models managed from the UI: the configured one plus anything already on disk.
    pub fn list_ui_models(&self, configured: &str) -> Vec<WhisperModelInfo> {
        ASR_ASSETS
            .iter()
            .filter_map(|a| self.get_model_info(a.model).ok())
            .filter(|i| i.model == "large-v3" || i.model == configured || i.size_bytes > 0)
            .collect()
    }

    pub fn cached_model_path(&self, model: &str) -> Option<PathBuf> {
        self.get_model_info(model)
            .ok()
            .filter(|i| i.installed)
            .map(|i| i.path)
    }

    pub fn cached_vad_path(&self) -> Option<PathBuf> {
        let path = self.models_dir.join(VAD_ASSET.filename);
        (file_size(&path) == VAD_ASSET.bytes).then_some(path)
    }

    pub fn delete_model(&self, model: &str) -> Result<bool, String> {
        let asset = Self::asset(model)?;
        let mut removed = false;
        for path in [
            self.models_dir.join(asset.filename),
            self.models_dir.join(format!("{}.sha256", asset.filename)),
            self.part_path(asset),
        ] {
            if path.is_file() {
                fs::remove_file(&path)
                    .map_err(|e| format!("Impossibile eliminare {}: {e}", path.display()))?;
                removed = true;
            }
        }
        Ok(removed)
    }

    pub async fn download_model(
        &self,
        model: &str,
        cancel: CancellationToken,
        on_progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<PathBuf, String> {
        self.ensure_asset(Self::asset(model)?, cancel, on_progress)
            .await
    }

    pub async fn ensure_vad_model(&self, cancel: CancellationToken) -> Result<PathBuf, String> {
        self.ensure_asset(&VAD_ASSET, cancel, |_, _| {}).await
    }

    fn part_path(&self, asset: &ModelAsset) -> PathBuf {
        self.models_dir.join(format!("{}.part", asset.filename))
    }

    async fn ensure_asset(
        &self,
        asset: &'static ModelAsset,
        cancel: CancellationToken,
        on_progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<PathBuf, String> {
        let target = self.models_dir.join(asset.filename);
        if file_size(&target) == asset.bytes {
            return Ok(target);
        }
        let _fetching = tokio::select! {
            guard = self.fetching.lock() => guard,
            () = cancel.cancelled() => return Err("Download annullato".to_string()),
        };
        if file_size(&target) == asset.bytes {
            return Ok(target); // Another caller fetched it.
        }
        fs::create_dir_all(&self.models_dir).map_err(|e| e.to_string())?;
        let url = format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            asset.repo, asset.revision, asset.filename
        );
        let part = self.part_path(asset);
        self.fetch(&url, &part, asset.bytes, &cancel, &on_progress)
            .await
            .map_err(|e| format!("Download modello fallito ({}): {e}", asset.filename))?;

        let hashed = part.clone();
        let digest = tokio::task::spawn_blocking(move || sha256_file(&hashed))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        if digest != asset.sha256 {
            let _ = fs::remove_file(&part);
            return Err(format!(
                "Download modello fallito ({}): impronta SHA-256 non corrispondente",
                asset.filename
            ));
        }
        fs::rename(&part, &target).map_err(|e| e.to_string())?;
        on_progress(asset.bytes, asset.bytes);
        Ok(target)
    }

    async fn fetch(
        &self,
        url: &str,
        part: &Path,
        expected: u64,
        cancel: &CancellationToken,
        on_progress: &(impl Fn(u64, u64) + Send + Sync),
    ) -> Result<(), String> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| e.to_string())?;
        let mut existing = file_size(part);
        if existing > expected {
            let _ = fs::remove_file(part);
            existing = 0;
        }
        if existing == expected {
            return Ok(());
        }
        let mut request = client.get(url);
        if existing > 0 {
            request = request.header("Range", format!("bytes={existing}-"));
        }
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err("annullato".to_string()),
            r = request.send() => r.map_err(|e| e.to_string())?,
        };
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status()));
        }
        let resumed = response.status().as_u16() == 206 && existing > 0;
        let mut downloaded = if resumed { existing } else { 0 };
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .append(resumed)
            .truncate(!resumed)
            .open(part)
            .map_err(|e| e.to_string())?;
        on_progress(downloaded, expected);
        let mut stream = response.bytes_stream();
        loop {
            let chunk = tokio::select! {
                _ = cancel.cancelled() => return Err("annullato".to_string()),
                c = stream.next() => c,
            };
            let Some(chunk) = chunk else { break };
            let bytes = chunk.map_err(|e| e.to_string())?;
            file.write_all(&bytes).map_err(|e| e.to_string())?;
            downloaded += bytes.len() as u64;
            on_progress(downloaded, expected);
        }
        file.sync_all().map_err(|e| e.to_string())?;
        if downloaded != expected {
            return Err(format!("download troncato: {downloaded}/{expected} byte"));
        }
        Ok(())
    }
}

fn file_size(path: &Path) -> u64 {
    fs::metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .unwrap_or(0)
}

pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 4 * 1024 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_model_is_not_installed() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = WhisperModelManager::new(dir.path().to_path_buf());
        fs::write(dir.path().join("ggml-large-v3.bin"), b"truncated").unwrap();
        assert!(!mgr.get_model_info("large-v3").unwrap().installed);
        assert!(mgr.cached_model_path("large-v3").is_none());
        assert!(mgr.delete_model("large-v3").unwrap());
        assert!(mgr.get_model_info("tiny").is_err());
    }
}
