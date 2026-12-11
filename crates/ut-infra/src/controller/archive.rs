//! History, recordings and recovered audio: deleting a session also deletes its audio.

use std::path::{Path, PathBuf};

use ut_core::models::{
    RecordingInfo, TranscriptSession, TranscriptSessionSummary, validate_session_id,
};
use ut_core::transcript_postprocess::process_text;

use super::AppController;
use crate::history_store::{RecoveryAudioEntry, TranscriptHistoryStore};
use crate::media::recording_info;

impl AppController {
    pub fn list_history(&self, query: &str, limit: usize) -> Vec<TranscriptSessionSummary> {
        self.history.search(query, limit)
    }

    pub fn get_history_session(&self, id: &str) -> Option<TranscriptSession> {
        self.history.get_session(id)
    }

    pub fn rename_session(&self, id: &str, name: &str) -> Result<String, String> {
        let name = self.history.set_name(id, name)?;
        self.retitle_live_session(id, &name);
        Ok(name)
    }

    pub fn generate_postprocess(&self, session_id: &str, profile: &str) -> Result<String, String> {
        let session = self
            .history
            .get_session(session_id)
            .ok_or_else(|| "Sessione non trovata.".to_string())?;
        let derived = process_text(&session.text, profile)?;
        self.history
            .save_derived_output(session_id, profile, &derived)?;
        Ok(derived)
    }

    fn is_session_active(&self, id: &str) -> bool {
        self.is_live_session_active(id)
            || self.is_file_session_active(id)
            || self.is_meeting_session_active(id)
    }

    pub fn delete_session(&self, id: &str) -> Result<bool, String> {
        if self.is_session_active(id) {
            return Err("Ferma la sessione prima di eliminarla.".to_string());
        }
        let Some(session) = self.history.get_session(id) else {
            return Ok(false);
        };
        if session.kind == "meeting" {
            return self.delete_meeting(id);
        }
        self.delete_live_recording(id)?;
        let deleted = self.history.delete_session(id)?;
        self.remove_live_session(id);
        Ok(deleted)
    }

    pub fn delete_meeting(&self, id: &str) -> Result<bool, String> {
        if self.is_meeting_session_active(id) {
            return Err("Termina la riunione prima di eliminarla.".to_string());
        }
        self.player_release(id);
        self.meetings.delete_meeting(id)
    }

    pub fn delete_meeting_audio(&self, id: &str) -> Result<bool, String> {
        if self.is_meeting_session_active(id) {
            return Err("Termina l'elaborazione prima di eliminare l'audio.".to_string());
        }
        self.player_release(id);
        self.meetings.delete_audio(id)
    }

    fn player_release(&self, id: &str) {
        let playing = self.player.source();
        if playing.is_some_and(|path| self.meetings.owns_audio(id, &path)) {
            self.player.load(None);
        }
    }

    // ---- Live microphone recordings ----

    fn live_recording_files(&self, id: &str) -> Result<[PathBuf; 3], String> {
        validate_session_id(id)?;
        let root = &self.paths.recordings_dir;
        Ok([
            root.join(format!("{id}.flac")),
            root.join(format!("{id}.pcm.part")),
            root.join(format!("{id}.pcm.part.format.json")),
        ])
    }

    pub fn live_recording_path(&self, id: &str) -> Option<PathBuf> {
        let [flac, ..] = self.live_recording_files(id).ok()?;
        flac.is_file().then_some(flac)
    }

    pub fn live_recording_info(&self, id: &str) -> Option<RecordingInfo> {
        recording_info(&self.live_recording_path(id)?).ok()
    }

    pub fn delete_live_recording(&self, id: &str) -> Result<bool, String> {
        if self.is_live_session_active(id) {
            return Err("Ferma la sessione prima di eliminare la registrazione.".to_string());
        }
        let mut deleted = false;
        for path in self.live_recording_files(id)? {
            if self.player.source().as_ref() == Some(&path) {
                self.player.load(None);
            }
            if path.is_file() {
                std::fs::remove_file(&path)
                    .map_err(|e| format!("Impossibile eliminare {}: {e}", path.display()))?;
                deleted = true;
            }
        }
        Ok(deleted)
    }

    // ---- Recovered audio ----

    pub fn list_recovery_wavs(&self) -> Vec<RecoveryAudioEntry> {
        TranscriptHistoryStore::list_recovery_wavs(&self.paths.cache_dir)
    }

    pub fn delete_recovery(&self, path: &Path) -> Result<(), String> {
        let path = TranscriptHistoryStore::resolve_recovery_audio(path, &self.paths.cache_dir)?;
        if self.is_file_busy() {
            return Err("Attendi la fine della trascrizione file in corso.".to_string());
        }
        std::fs::remove_file(&path)
            .map_err(|e| format!("Impossibile eliminare {}: {e}", path.display()))
    }

    // ---- Retention ----

    /// Applies both retention settings; sessions in use are never touched.
    pub(super) fn prune_archives(&self) {
        let cfg = self.settings();
        let mut removed = 0;
        for session in self.history.expired_sessions(cfg.history_retention_days) {
            match self.delete_session(&session.id) {
                Ok(true) => removed += 1,
                Ok(false) => {}
                Err(e) => tracing::warn!("Conservazione: {e}"),
            }
        }
        let mut audio = 0;
        for id in self
            .meetings
            .expired_audio(cfg.meeting_audio_retention_days)
        {
            match self.delete_meeting_audio(&id) {
                Ok(true) => audio += 1,
                Ok(false) => {}
                Err(e) => tracing::warn!("Conservazione: {e}"),
            }
        }
        if removed > 0 || audio > 0 {
            self.info(&format!(
                "Conservazione: eliminate {removed} sessioni e {audio} registrazioni di riunioni"
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::controller::test_support::{fixture, tone};
    use crate::recorder::MicrophoneRecorder;

    #[tokio::test]
    async fn deleting_a_session_deletes_its_recording() {
        let f = fixture(vec![]).await;
        let id = f
            .ctrl
            .history
            .create_session("live", "large-v3", "it", "microphone", "", "completed")
            .unwrap();
        let dir = f.ctrl.paths.recordings_dir.clone();
        let recorder = MicrophoneRecorder::new(id.clone(), dir, 16_000);
        recorder.write(&tone(1.0)).unwrap();
        recorder.finalize().unwrap();
        let info = f.ctrl.live_recording_info(&id).unwrap();
        assert!((info.duration_s - 1.0).abs() < 0.01);
        assert!(f.ctrl.delete_session(&id).unwrap());
        assert!(!std::path::Path::new(&info.path).exists());
        assert!(f.ctrl.history.get_session(&id).is_none());
    }

    #[tokio::test]
    async fn deleting_a_meeting_from_history_removes_metadata_and_every_track() {
        let f = fixture(vec![]).await;
        let id = f
            .ctrl
            .meetings
            .create("cohere-transcribe-2", "it", "microphone", "", "realtime", 0)
            .unwrap();
        let recordings = f.ctrl.paths.recordings_dir.clone();
        for name in [
            format!("{id}.flac"),
            format!("{id}-original.flac"),
            format!("{id}-source-1.flac"),
        ] {
            std::fs::write(recordings.join(name), b"x").unwrap();
        }
        std::fs::write(recordings.join("altro-source-1.flac"), b"x").unwrap();
        assert!(f.ctrl.delete_session(&id).unwrap());
        assert!(f.ctrl.get_meeting(&id).is_none());
        let left: Vec<_> = std::fs::read_dir(recordings).unwrap().flatten().collect();
        assert_eq!(left.len(), 1, "only the unrelated file survives");
    }

    #[tokio::test]
    async fn retention_removes_old_sessions_with_their_audio() {
        let f = fixture(vec![]).await;
        let id = f
            .ctrl
            .history
            .create_session("live", "large-v3", "it", "microphone", "", "completed")
            .unwrap();
        let path = f.ctrl.paths.transcripts_dir.join(format!("{id}.json"));
        let mut raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for key in ["started_at", "updated_at", "ended_at"] {
            raw[key] = serde_json::json!("2001-01-01T00:00:00+00:00");
        }
        std::fs::write(&path, raw.to_string()).unwrap();
        let audio = f.ctrl.paths.recordings_dir.join(format!("{id}.flac"));
        std::fs::write(&audio, b"x").unwrap();
        f.ctrl.prune_archives();
        assert!(!path.exists());
        assert!(!audio.exists());
    }
}
