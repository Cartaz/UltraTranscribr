//! FIFO queue of meeting files processed one at a time.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use ut_core::languages::meeting_language;

use super::meeting::validate_speakers;
use super::{AppController, locked};

#[derive(Debug, Clone)]
pub struct MeetingBatchEntry {
    pub path: PathBuf,
    pub language: String,
    pub num_speakers: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MeetingBatchJob {
    pub id: String,
    pub path: PathBuf,
    pub language: String,
    pub num_speakers: u32,
    pub status: String,
    pub phase: String,
    pub transcription_progress: u32,
    pub diarization_progress: u32,
    pub session_id: Option<String>,
    pub error: String,
    /// Asked while the meeting was not claimed yet.
    pub cancelled: bool,
}

impl MeetingBatchJob {
    pub fn is_active(&self) -> bool {
        self.status == "running"
    }

    pub fn is_finished(&self) -> bool {
        matches!(self.status.as_str(), "completed" | "error" | "cancelled")
    }
}

impl AppController {
    /// Jobs with the live progress of the meeting being processed.
    pub fn meeting_batch_snapshot(&self) -> Vec<MeetingBatchJob> {
        let runtime = self.meeting_runtime_snapshot();
        let mut jobs = locked(&self.meeting_batch).clone();
        if let Some(job) = jobs
            .iter_mut()
            .find(|j| j.is_active() && j.session_id.as_deref() == Some(&runtime.id))
        {
            job.phase = runtime.status;
            job.transcription_progress = runtime.progress;
            job.diarization_progress = runtime.diarization_progress;
        }
        jobs
    }

    pub fn is_batch_busy(&self) -> bool {
        locked(&self.meeting_batch).iter().any(|j| !j.is_finished())
    }

    /// Validates every entry before queueing any of them; files already queued are skipped.
    pub fn enqueue_meetings(
        self: &Arc<Self>,
        entries: Vec<MeetingBatchEntry>,
    ) -> Result<usize, String> {
        if self.is_shutting_down() {
            return Err("Chiusura in corso.".to_string());
        }
        if entries.is_empty() {
            return Err("Seleziona almeno una registrazione.".to_string());
        }
        let mut added = Vec::new();
        for entry in entries {
            let path = entry
                .path
                .canonicalize()
                .ok()
                .filter(|p| p.is_file())
                .ok_or_else(|| format!("File non trovato: {}", entry.path.display()))?;
            added.push(MeetingBatchJob {
                id: uuid::Uuid::new_v4().simple().to_string(),
                path,
                language: meeting_language(&entry.language)?,
                num_speakers: validate_speakers(entry.num_speakers)?,
                status: "queued".to_string(),
                phase: String::new(),
                transcription_progress: 0,
                diarization_progress: 0,
                session_id: None,
                error: String::new(),
                cancelled: false,
            });
        }
        let status = self.refresh_meeting_models_status();
        if status.transcription_model_missing {
            return Err(super::meeting::transcription_model_missing());
        }
        if !status.ready {
            return Err("Prepara i modelli delle riunioni prima di avviare la coda.".to_string());
        }
        let (count, start) = {
            let mut jobs = locked(&self.meeting_batch);
            let idle = jobs.iter().all(MeetingBatchJob::is_finished);
            if idle
                && (self.is_meeting_busy()
                    || self.is_file_busy()
                    || self.active_live_count() > 0
                    || self.is_dictating())
            {
                return Err("Termina le attività in corso prima di avviare la coda.".to_string());
            }
            let mut known: HashSet<PathBuf> = jobs
                .iter()
                .filter(|j| !j.is_finished())
                .map(|j| j.path.clone())
                .collect();
            added.retain(|j| known.insert(j.path.clone()));
            let count = added.len();
            jobs.extend(added);
            (count, idle && count > 0)
        };
        if start {
            let ctrl = Arc::clone(self);
            tokio::spawn(async move { ctrl.run_meeting_batch().await });
        }
        Ok(count)
    }

    async fn run_meeting_batch(self: Arc<Self>) {
        loop {
            let Some(job) = ({
                let mut jobs = locked(&self.meeting_batch);
                jobs.iter_mut().find(|j| j.status == "queued").map(|job| {
                    job.status = "running".to_string();
                    job.clone()
                })
            }) else {
                return;
            };
            let (status, error) =
                match self.begin_file_meeting(&job.path, &job.language, job.num_speakers) {
                    Ok(run) => {
                        let session_id = run.id.clone();
                        let mut cancelled = false;
                        self.update_batch_job(&job.id, |j| {
                            j.session_id = Some(session_id);
                            cancelled = j.cancelled;
                        });
                        if cancelled {
                            self.cancel_meeting();
                        }
                        self.run_file_meeting(run, job.path.clone()).await;
                        let runtime = self.meeting_runtime_snapshot();
                        match runtime.status.as_str() {
                            "completed" => ("completed", String::new()),
                            "cancelled" | "interrupted" => ("cancelled", String::new()),
                            _ => ("error", runtime.error),
                        }
                    }
                    Err(e) => ("error", e),
                };
            self.update_batch_job(&job.id, |j| {
                j.status = status.to_string();
                j.phase.clear();
                j.error = error;
                if status == "completed" {
                    j.transcription_progress = 100;
                    j.diarization_progress = 100;
                }
            });
        }
    }

    fn update_batch_job(&self, id: &str, update: impl FnOnce(&mut MeetingBatchJob)) {
        if let Some(job) = locked(&self.meeting_batch).iter_mut().find(|j| j.id == id) {
            update(job);
        }
    }

    /// Removes a queued job or cancels the one in progress (the queue then continues).
    pub fn cancel_meeting_job(self: &Arc<Self>, id: &str) {
        let active = {
            let mut jobs = locked(&self.meeting_batch);
            let Some(job) = jobs.iter_mut().find(|j| j.id == id) else {
                return;
            };
            if job.status == "queued" {
                job.status = "cancelled".to_string();
            }
            job.cancelled = true;
            job.is_active()
        };
        if active {
            self.cancel_meeting();
        }
    }

    /// Cancels the job in progress and everything queued.
    pub fn cancel_meeting_batch(self: &Arc<Self>) {
        self.close_meeting_batch();
        let active = locked(&self.meeting_batch)
            .iter_mut()
            .filter(|j| j.is_active())
            .map(|j| j.cancelled = true)
            .count();
        if active > 0 {
            self.cancel_meeting();
        }
    }

    pub(super) fn close_meeting_batch(&self) {
        for job in locked(&self.meeting_batch)
            .iter_mut()
            .filter(|j| j.status == "queued")
        {
            job.status = "cancelled".to_string();
        }
    }

    pub fn clear_finished_meetings(&self) {
        locked(&self.meeting_batch).retain(|j| !j.is_finished());
    }
}
