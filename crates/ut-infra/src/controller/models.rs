//! Cohere Transcribe 2 and meeting model preparation, with progress and cancellation.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use ut_core::constants::AsrModel;

use super::{AppController, locked};
use crate::asr_models::AsrModelInfo;
use crate::xpu_worker::{
    MeetingModelsStatus, XpuStage, inspect_meeting_models_status, run_xpu_stage,
};

/// Progress of the transcription model download in course.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelOperation {
    pub model: String,
    pub done_bytes: u64,
    pub total_bytes: u64,
}

pub(super) struct ModelsState {
    download: Option<ModelOperation>,
    download_cancel: Option<CancellationToken>,
    meeting_models: MeetingModelsStatus,
    meeting_models_cancel: Option<CancellationToken>,
}

impl ModelsState {
    pub(super) fn new(meeting_models: MeetingModelsStatus) -> Self {
        Self {
            download: None,
            download_cancel: None,
            meeting_models,
            meeting_models_cancel: None,
        }
    }
}

impl AppController {
    pub fn is_model_busy(&self) -> bool {
        let state = locked(&self.models);
        state.download.is_some() || state.meeting_models_cancel.is_some()
    }

    pub fn list_asr_models(&self) -> Vec<AsrModelInfo> {
        self.asr_models.list_ui_models()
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
    pub(super) async fn download_asr_model(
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
                        if let Some(path) = self.asr_models.cached_model_path(model) {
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
        self.asr_models
            .download_model(model, cancel.clone(), |done, total| {
                if let Some(op) = &mut locked(&self.models).download {
                    op.done_bytes = done;
                    op.total_bytes = total;
                }
            })
            .await
    }

    pub fn delete_asr_model(&self, model: &str) -> Result<bool, String> {
        if locked(&self.models).download.is_some() {
            return Err("Annulla prima il download in corso.".to_string());
        }
        if self.asr.active_users() > 0 {
            return Err(
                "Termina le trascrizioni in corso prima di eliminare un modello.".to_string(),
            );
        }
        let loaded = self.asr.loaded_model();
        if loaded.is_some() && loaded == self.asr_models.cached_model_path(model) {
            self.asr.stop()?;
        }
        let removed = self.asr_models.delete_model(model)?;
        if removed {
            self.info(&format!("Modello {model} eliminato"));
        }
        Ok(removed)
    }

    // ---- Meeting models ----

    pub fn meeting_models_status(&self) -> MeetingModelsStatus {
        locked(&self.models).meeting_models.clone()
    }

    /// Re-reads the disk; keeps the running preparation and its last error.
    pub fn refresh_meeting_models_status(&self) -> MeetingModelsStatus {
        let fresh =
            inspect_meeting_models_status(&self.project_root, &self.paths.meeting_models_dir);
        let mut state = locked(&self.models);
        let busy = state.meeting_models_cancel.is_some();
        state.meeting_models = MeetingModelsStatus {
            busy,
            ready: fresh.ready && !busy,
            progress: state.meeting_models.progress,
            error: if fresh.error.is_empty() && !fresh.ready {
                state.meeting_models.error.clone()
            } else {
                fresh.error.clone()
            },
            transcription_model_missing: self
                .asr_models
                .cached_model_path(AsrModel::Full.id())
                .is_none(),
            ..fresh
        };
        state.meeting_models.clone()
    }

    /// Downloads and verifies the meeting models.
    pub fn prepare_meeting_models(self: &Arc<Self>) -> Result<(), String> {
        if self.is_meeting_busy() || self.is_batch_busy() {
            return Err("Una riunione è in corso.".to_string());
        }
        let status = self.refresh_meeting_models_status();
        if !status.dependencies_ready {
            return Err(status.error);
        }
        let cancel = CancellationToken::new();
        {
            let mut state = locked(&self.models);
            if state.meeting_models_cancel.is_some() {
                return Ok(());
            }
            state.meeting_models_cancel = Some(cancel.clone());
            state.meeting_models.busy = true;
            state.meeting_models.ready = false;
            state.meeting_models.progress = 0;
            state.meeting_models.error.clear();
        }
        let ctrl = Arc::clone(self);
        tokio::spawn(async move {
            let result = ctrl.run_meeting_models_download(&cancel).await;
            locked(&ctrl.models).meeting_models_cancel = None;
            if let Err(e) = result {
                if cancel.is_cancelled() {
                    ctrl.info("Preparazione dei modelli riunioni annullata");
                } else {
                    locked(&ctrl.models).meeting_models.error = e.clone();
                    ctrl.notify_error(format!("Preparazione modelli riunioni: {e}"));
                }
            } else {
                ctrl.info("Modelli riunioni pronti");
            }
            ctrl.refresh_meeting_models_status();
        });
        Ok(())
    }

    async fn run_meeting_models_download(&self, cancel: &CancellationToken) -> Result<(), String> {
        let work = tempfile::Builder::new()
            .prefix("meeting-models-")
            .tempdir_in(&self.paths.cache_dir)
            .map_err(|e| e.to_string())?;
        let logs = self.paths.cache_dir.join("logs");
        run_xpu_stage(
            XpuStage {
                project_root: &self.project_root,
                stage: "download",
                source: &self.paths.cache_dir,
                work_dir: work.path(),
                models_dir: &self.paths.meeting_models_dir,
                diarization_models: None,
                speakers: 0,
                logs_dir: &logs,
            },
            &self.gpu_guard,
            cancel,
            |p| locked(&self.models).meeting_models.progress = p,
        )
        .await
        .map(|_| ())
    }

    pub fn cancel_meeting_models_preparation(&self) {
        if let Some(cancel) = &locked(&self.models).meeting_models_cancel {
            cancel.cancel();
        }
    }

    pub(super) fn cancel_model_operations(&self) {
        self.cancel_model_download();
        self.cancel_meeting_models_preparation();
    }
}
