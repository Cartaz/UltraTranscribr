//! Whisper and meeting model preparation, with progress and cancellation.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::{AppController, locked};
use crate::whisper_models::WhisperModelInfo;
use crate::xpu_worker::{QwenModelsStatus, XpuStage, inspect_qwen_models_status, run_xpu_stage};

/// Progress of the Whisper model download in course.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelOperation {
    pub model: String,
    pub done_bytes: u64,
    pub total_bytes: u64,
}

pub(super) struct ModelsState {
    download: Option<ModelOperation>,
    download_cancel: Option<CancellationToken>,
    qwen: QwenModelsStatus,
    qwen_cancel: Option<CancellationToken>,
}

impl ModelsState {
    pub(super) fn new(qwen: QwenModelsStatus) -> Self {
        Self {
            download: None,
            download_cancel: None,
            qwen,
            qwen_cancel: None,
        }
    }
}

impl AppController {
    pub fn is_model_busy(&self) -> bool {
        let state = locked(&self.models);
        state.download.is_some() || state.qwen_cancel.is_some()
    }

    pub fn list_whisper_models(&self) -> Vec<WhisperModelInfo> {
        self.whisper_models
            .list_ui_models(&self.settings().model_size)
    }

    pub fn model_operation(&self) -> Option<ModelOperation> {
        locked(&self.models).download.clone()
    }

    /// Downloads a model on user request.
    pub fn start_model_download(self: &Arc<Self>, model: &str) -> Result<(), String> {
        let cancel = CancellationToken::new();
        {
            let mut state = locked(&self.models);
            if state.download.is_some() {
                return Err("Un download è già in corso.".to_string());
            }
            state.download = Some(ModelOperation {
                model: model.to_string(),
                ..Default::default()
            });
            state.download_cancel = Some(cancel.clone());
        }
        let (ctrl, model) = (Arc::clone(self), model.to_string());
        tokio::spawn(async move {
            let result = ctrl.fetch_model(&model, &cancel).await;
            {
                let mut state = locked(&ctrl.models);
                state.download = None;
                state.download_cancel = None;
            }
            match result {
                Ok(_) => ctrl.info(&format!("Modello {model} pronto")),
                Err(_) if cancel.is_cancelled() => ctrl.info("Download del modello annullato"),
                Err(e) => ctrl.notify_error(e),
            }
        });
        Ok(())
    }

    pub fn cancel_model_download(&self) {
        if let Some(cancel) = &locked(&self.models).download_cancel {
            cancel.cancel();
        }
    }

    /// Download needed by an activity that is starting.
    pub(super) async fn download_whisper_model(
        &self,
        model: &str,
        cancel: CancellationToken,
    ) -> Result<PathBuf, String> {
        // Another activity may be downloading: its model is probably the one needed here.
        let mut awaited = false;
        loop {
            {
                let mut state = locked(&self.models);
                match &state.download {
                    Some(running) => awaited |= running.model == model,
                    None => {
                        if let Some(path) = self.whisper_models.cached_model_path(model) {
                            return Ok(path);
                        }
                        if awaited {
                            return Err("Download del modello non completato.".to_string());
                        }
                        state.download = Some(ModelOperation {
                            model: model.to_string(),
                            ..Default::default()
                        });
                        state.download_cancel = Some(cancel.clone());
                        break;
                    }
                }
            }
            tokio::select! {
                () = cancel.cancelled() => return Err("Download annullato".to_string()),
                () = tokio::time::sleep(Duration::from_millis(200)) => {}
            }
        }
        let result = self.fetch_model(model, &cancel).await;
        let mut state = locked(&self.models);
        state.download = None;
        state.download_cancel = None;
        result
    }

    async fn fetch_model(
        &self,
        model: &str,
        cancel: &CancellationToken,
    ) -> Result<PathBuf, String> {
        self.whisper_models
            .download_model(model, cancel.clone(), |done, total| {
                if let Some(op) = &mut locked(&self.models).download {
                    op.done_bytes = done;
                    op.total_bytes = total;
                }
            })
            .await
    }

    pub fn delete_whisper_model(&self, model: &str) -> Result<bool, String> {
        if locked(&self.models).download.is_some() {
            return Err("Annulla prima il download in corso.".to_string());
        }
        if self.whisper.active_users() > 0 {
            return Err(
                "Termina le trascrizioni in corso prima di eliminare un modello.".to_string(),
            );
        }
        let loaded = self.whisper.loaded_model();
        if loaded.is_some() && loaded == self.whisper_models.cached_model_path(model) {
            self.whisper.stop()?;
        }
        let removed = self.whisper_models.delete_model(model)?;
        if removed {
            self.info(&format!("Modello {model} eliminato"));
        }
        Ok(removed)
    }

    // ---- Meeting models ----

    pub fn qwen_status(&self) -> QwenModelsStatus {
        locked(&self.models).qwen.clone()
    }

    /// Re-reads the disk; keeps the running preparation and its last error.
    pub fn refresh_qwen_status(&self) -> QwenModelsStatus {
        let fresh = inspect_qwen_models_status(&self.project_root, &self.paths.english_models_dir);
        let mut state = locked(&self.models);
        let busy = state.qwen_cancel.is_some();
        state.qwen = QwenModelsStatus {
            busy,
            ready: fresh.ready && !busy,
            progress: state.qwen.progress,
            error: if fresh.error.is_empty() && !fresh.ready {
                state.qwen.error.clone()
            } else {
                fresh.error.clone()
            },
            ..fresh
        };
        state.qwen.clone()
    }

    /// Downloads and verifies the meeting models.
    pub fn prepare_qwen_models(self: &Arc<Self>) -> Result<(), String> {
        if self.is_meeting_busy() || self.is_batch_busy() {
            return Err("Una riunione è in corso.".to_string());
        }
        let status = self.refresh_qwen_status();
        if !status.dependencies_ready {
            return Err(status.error);
        }
        let cancel = CancellationToken::new();
        {
            let mut state = locked(&self.models);
            if state.qwen_cancel.is_some() {
                return Ok(());
            }
            state.qwen_cancel = Some(cancel.clone());
            state.qwen.busy = true;
            state.qwen.ready = false;
            state.qwen.progress = 0;
            state.qwen.error.clear();
        }
        let ctrl = Arc::clone(self);
        tokio::spawn(async move {
            let result = ctrl.run_qwen_download(&cancel).await;
            locked(&ctrl.models).qwen_cancel = None;
            if let Err(e) = result {
                if cancel.is_cancelled() {
                    ctrl.info("Preparazione dei modelli riunioni annullata");
                } else {
                    locked(&ctrl.models).qwen.error = e.clone();
                    ctrl.notify_error(format!("Preparazione modelli riunioni: {e}"));
                }
            } else {
                ctrl.info("Modelli riunioni pronti");
            }
            ctrl.refresh_qwen_status();
        });
        Ok(())
    }

    async fn run_qwen_download(&self, cancel: &CancellationToken) -> Result<(), String> {
        let work = tempfile::Builder::new()
            .prefix("qwen-models-")
            .tempdir_in(&self.paths.cache_dir)
            .map_err(|e| e.to_string())?;
        let logs = self.paths.cache_dir.join("logs");
        run_xpu_stage(
            XpuStage {
                project_root: &self.project_root,
                stage: "download",
                source: &self.paths.cache_dir,
                work_dir: work.path(),
                models_dir: &self.paths.english_models_dir,
                diarization_models: None,
                speakers: 0,
                language: "en",
                logs_dir: &logs,
            },
            &self.gpu_guard,
            cancel,
            |p| locked(&self.models).qwen.progress = p,
        )
        .await
        .map(|_| ())
    }

    pub fn cancel_qwen_preparation(&self) {
        if let Some(cancel) = &locked(&self.models).qwen_cancel {
            cancel.cancel();
        }
    }

    pub(super) fn cancel_model_operations(&self) {
        self.cancel_model_download();
        self.cancel_qwen_preparation();
    }
}
