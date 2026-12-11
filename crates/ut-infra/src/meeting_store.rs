//! Persistent Meeting store compatible 100% with Python `core/meeting_store.py`:
//! - Atomic JSON sidecar in `meetings/{id}.json`
//! - Review drafts in `meetings/review-drafts/{id}.json` with owner/revision/anchor conflict checks
//! - 500-entry persistent Undo/Redo stack with 10 s merge window on same-segment text edits
//! - Verified original audio cache keyed by `(path, size, mtime_ns, ino)` with 2 s racy-clean guard
//! - Strict invariant: NEVER silently falls back to 16 kHz if original metadata exists but file is missing/corrupted.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use suite_platform::atomic_write_bytes;
use tokio_util::sync::CancellationToken;
use ut_core::meeting_alignment::{DiarizationTurn, ReviewSegment};
use ut_core::models::{
    MeetingMetadata, ReviewChange, ReviewDraftCheckpoint, ReviewDraftEdit, TranscriptSession,
    TranscriptSessionSummary, UNDO_MERGE_WINDOW_S, UNDO_STACK_LIMIT, hex_lower,
    render_meeting_export, review_key, validate_session_id,
};

use crate::history_store::TranscriptHistoryStore;

#[derive(Debug, Clone)]
pub struct LoadedMeeting {
    pub session: TranscriptSession,
    pub metadata: MeetingMetadata,
    pub review_keys: Vec<String>,
    pub review_drafts: BTreeMap<usize, String>,
    pub draft_conflicts: Vec<Value>,
    pub draft_recovery_error: Option<String>,
}

type VerifiedOriginalKey = (String, u64, i64, u64);

pub struct MeetingStore {
    history: Arc<TranscriptHistoryStore>,
    root: PathBuf,
    recordings_dir: PathBuf,
    lock: Mutex<()>,
    verified_originals: Mutex<HashMap<VerifiedOriginalKey, String>>,
}

impl MeetingStore {
    pub fn new(
        history: Arc<TranscriptHistoryStore>,
        root: PathBuf,
        recordings_dir: PathBuf,
    ) -> Self {
        Self {
            history,
            root,
            recordings_dir,
            lock: Mutex::new(()),
            verified_originals: Mutex::new(HashMap::new()),
        }
    }

    pub fn create(
        &self,
        model: &str,
        language: &str,
        source: &str,
        source_path: &str,
        acquisition_mode: &str,
        num_speakers: u32,
    ) -> Result<String, String> {
        let resolved_source = source.trim();
        if resolved_source.is_empty() {
            return Err("sorgente riunione non valida".to_string());
        }
        let mode = acquisition_mode.trim().to_ascii_lowercase();
        if !matches!(mode.as_str(), "realtime" | "file") {
            return Err("modalità acquisizione riunione non valida".to_string());
        }
        let status = if mode == "realtime" {
            "recording"
        } else {
            "preparing_file"
        };
        let session_id = self.history.create_session(
            "meeting",
            model,
            language,
            resolved_source,
            source_path.trim(),
            status,
        )?;
        let metadata = MeetingMetadata {
            id: session_id.clone(),
            recording: json!({}),
            original_recording: None,
            acquisition: json!({ "mode": mode, "sources": [] }),
            processing_status: status.to_string(),
            processing_pipeline: None,
            num_speakers,
            diarization_segments: Vec::new(),
            speaker_diarization_segments: Vec::new(),
            speaker_names: HashMap::new(),
            review_segments: Vec::new(),
            review_undo: Vec::new(),
            review_redo: Vec::new(),
            review_revision: 0,
        };
        let _guard = self.lock.lock().map_err(|_| "lock poisoned".to_string())?;
        self.write_meta(&session_id, &metadata)?;
        Ok(session_id)
    }

    pub fn get(&self, session_id: &str) -> Option<LoadedMeeting> {
        let metadata = {
            let _guard = self.lock.lock().ok()?;
            self.read_meta(session_id).ok().flatten()?
        };
        let session = self.history.get_session(session_id)?;
        let review_keys: Vec<String> = metadata
            .review_segments
            .iter()
            .enumerate()
            .map(|(idx, row)| review_key(idx, row))
            .collect();

        let mut review_drafts = BTreeMap::new();
        let mut draft_conflicts = Vec::new();
        let mut draft_recovery_error = None;

        match self.read_drafts(session_id) {
            Ok(Some(checkpoint)) => {
                draft_conflicts.extend(checkpoint.conflicts);
                for (raw_idx, draft) in checkpoint.edits {
                    if let Ok(index) = raw_idx.parse::<usize>() {
                        if let Some(row) = metadata.review_segments.get(index)
                            && draft.review_key == review_keys[index]
                            && draft.base_text == row.text
                        {
                            review_drafts.insert(index, draft.text);
                        } else {
                            let row_text = metadata
                                .review_segments
                                .get(index)
                                .map(|r| r.text.as_str())
                                .unwrap_or("");
                            if metadata.review_segments.get(index).is_none()
                                || draft.text != row_text
                            {
                                draft_conflicts.push(json!({
                                    "index": index,
                                    "text": draft.text,
                                    "base_text": draft.base_text,
                                    "review_key": draft.review_key,
                                }));
                            }
                        }
                    }
                }
            }
            Ok(None) => {}
            Err(exc) => {
                draft_recovery_error = Some(format!("Bozze non leggibili: {exc}"));
            }
        }

        Some(LoadedMeeting {
            session,
            metadata,
            review_keys,
            review_drafts,
            draft_conflicts,
            draft_recovery_error,
        })
    }

    pub fn list_recent(&self, limit: usize) -> Vec<TranscriptSessionSummary> {
        self.history
            .list_recent(limit.max(500))
            .into_iter()
            .filter(|s| s.kind == "meeting" && self.meta_path(&s.id).is_ok_and(|p| p.is_file()))
            .take(limit)
            .collect()
    }

    pub fn set_status(&self, session_id: &str, status: &str, terminal: bool) -> Result<(), String> {
        {
            let _guard = self.lock.lock().map_err(|_| "lock poisoned".to_string())?;
            let mut data = self.require_meta(session_id)?;
            data.processing_status = status.to_string();
            self.write_meta(session_id, &data)?;
        }
        self.history.set_status(session_id, status, terminal)
    }

    pub fn set_recording(&self, session_id: &str, recording: Value) -> Result<(), String> {
        let _guard = self.lock.lock().map_err(|_| "lock poisoned".to_string())?;
        let mut data = self.require_meta(session_id)?;
        data.recording = recording;
        self.write_meta(session_id, &data)
    }

    pub fn set_processing_pipeline(
        &self,
        session_id: &str,
        pipeline: &str,
        provenance: Value,
    ) -> Result<(), String> {
        // Older ids stay valid: their meetings can still recompute the speakers.
        if !matches!(
            pipeline,
            "cohere_meeting" | "whisper" | "english_qwen" | "qwen_meeting"
        ) {
            return Err("percorso riunione non valido".to_string());
        }
        let _guard = self.lock.lock().map_err(|_| "lock poisoned".to_string())?;
        let mut data = self.require_meta(session_id)?;
        data.processing_pipeline = Some(json!({
            "id": pipeline,
            "provenance": provenance,
        }));
        self.write_meta(session_id, &data)
    }

    pub fn set_source_recordings(&self, session_id: &str, sources: Value) -> Result<(), String> {
        let _guard = self.lock.lock().map_err(|_| "lock poisoned".to_string())?;
        let mut data = self.require_meta(session_id)?;
        let mode = data
            .acquisition
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("realtime")
            .to_string();
        data.acquisition = json!({ "mode": mode, "sources": sources });
        self.write_meta(session_id, &data)
    }

    pub fn set_diarization(
        &self,
        session_id: &str,
        diarization_segments: Vec<DiarizationTurn>,
        review_segments: Vec<ReviewSegment>,
        speaker_diarization_segments: Option<Vec<DiarizationTurn>>,
        num_speakers: Option<u32>,
    ) -> Result<(), String> {
        self.replace_diarization(
            session_id,
            None,
            diarization_segments,
            review_segments,
            speaker_diarization_segments,
            num_speakers,
        )
        .map(|_| ())
    }

    /// `false` without writing when the review changed after `revision`.
    pub fn replace_diarization(
        &self,
        session_id: &str,
        revision: Option<u64>,
        diarization_segments: Vec<DiarizationTurn>,
        review_segments: Vec<ReviewSegment>,
        speaker_diarization_segments: Option<Vec<DiarizationTurn>>,
        num_speakers: Option<u32>,
    ) -> Result<bool, String> {
        let _guard = self.lock.lock().map_err(|_| "lock poisoned".to_string())?;
        let mut data = self.require_meta(session_id)?;
        if revision.is_some_and(|r| r != data.review_revision) {
            return Ok(false);
        }
        data.diarization_segments = diarization_segments;
        if let Some(reg) = speaker_diarization_segments {
            data.speaker_diarization_segments = reg;
        }
        if review_segments != data.review_segments {
            data.review_undo.clear();
            data.review_redo.clear();
        }
        data.review_segments = review_segments;
        if let Some(n) = num_speakers {
            data.num_speakers = n;
        }
        self.write_meta(session_id, &data)?;
        Ok(true)
    }

    pub fn retain_original(
        &self,
        session_id: &str,
        source: &Path,
        cancel: &CancellationToken,
    ) -> Result<PathBuf, String> {
        {
            let _guard = self.lock.lock().map_err(|_| "lock poisoned".to_string())?;
            let _ = self.require_meta(session_id)?;
        }
        fs::create_dir_all(&self.recordings_dir).map_err(|e| e.to_string())?;
        let ext = source
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_ascii_lowercase()))
            .unwrap_or_default();
        let target = self
            .recordings_dir
            .join(format!("{session_id}-original{ext}"));

        let in_place = fs::canonicalize(source)
            .ok()
            .zip(fs::canonicalize(&target).ok())
            .is_some_and(|(a, b)| a == b);

        let mut incoming = File::open(source).map_err(|e| e.to_string())?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 1024 * 1024];

        if in_place {
            loop {
                let n = incoming.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
        } else {
            let tmp = target.with_extension(format!(
                "{}.tmp",
                target.extension().and_then(|e| e.to_str()).unwrap_or("bin")
            ));
            let res = (|| -> Result<(), String> {
                let mut out = File::create(&tmp).map_err(|e| e.to_string())?;
                loop {
                    if cancel.is_cancelled() {
                        return Err("import riunione interrotto".to_string());
                    }
                    let n = incoming.read(&mut buf).map_err(|e| e.to_string())?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&buf[..n]);
                    std::io::Write::write_all(&mut out, &buf[..n]).map_err(|e| e.to_string())?;
                }
                out.sync_all().map_err(|e| e.to_string())?;
                fs::rename(&tmp, &target).map_err(|e| e.to_string())?;
                Ok(())
            })();
            if let Err(err) = res {
                let _ = fs::remove_file(&tmp);
                return Err(err);
            }
        }

        let size_bytes = fs::metadata(&target).map_err(|e| e.to_string())?.len();
        let sha256 = hex_lower(&hasher.finalize());
        let _guard = self.lock.lock().map_err(|_| "lock poisoned".to_string())?;
        let mut data = self.require_meta(session_id)?;
        data.original_recording = Some(json!({
            "path": target.to_string_lossy(),
            "size_bytes": size_bytes,
            "sha256": sha256,
        }));
        self.write_meta(session_id, &data)?;
        Ok(target)
    }

    /// Returns verified original audio path, OR canonical FLAC ONLY for legacy meetings
    /// that have no `original_recording` metadata. Never silently falls back when an
    /// original was recorded but is missing or corrupted.
    pub fn playback_path(&self, session_id: &str) -> Option<PathBuf> {
        let has_original = {
            let _guard = self.lock.lock().ok()?;
            let data = self.read_meta(session_id).ok().flatten()?;
            data.original_recording
                .as_ref()
                .and_then(|v| v.get("path"))
                .and_then(Value::as_str)
                .is_some_and(|p| !p.is_empty())
        };
        if has_original {
            self.original_path(session_id)
        } else {
            self.recording_path(session_id)
        }
    }

    pub fn original_path(&self, session_id: &str) -> Option<PathBuf> {
        let original = {
            let _guard = self.lock.lock().ok()?;
            self.read_meta(session_id)
                .ok()
                .flatten()?
                .original_recording?
        };
        let raw_path = original.get("path")?.as_str()?;
        let expected_size = original.get("size_bytes")?.as_u64()?;
        let expected_sha = original.get("sha256")?.as_str()?;

        let resolved = self.resolve_original_path(raw_path).ok()?;
        let meta = fs::metadata(&resolved).ok()?;
        if !meta.is_file() || meta.len() != expected_size {
            return None;
        }
        let mtime_ns = meta.mtime().saturating_mul(1_000_000_000) + meta.mtime_nsec();
        let key: VerifiedOriginalKey = (
            resolved.to_string_lossy().into_owned(),
            meta.len(),
            mtime_ns,
            meta.ino(),
        );

        let cached = self
            .verified_originals
            .lock()
            .ok()
            .and_then(|m| m.get(&key).cloned());
        let verified = match cached {
            Some(digest) => digest,
            None => {
                let mut f = File::open(&resolved).ok()?;
                let mut hasher = Sha256::new();
                let mut buf = vec![0u8; 1024 * 1024];
                loop {
                    let n = f.read(&mut buf).ok()?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&buf[..n]);
                }
                let digest = hex_lower(&hasher.finalize());
                let now_ns = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos() as i128)
                    .unwrap_or(0);
                // Racy-clean 2 s guard matching git and Python MeetingStore.
                if now_ns - (mtime_ns as i128) > 2_000_000_000
                    && let Ok(mut map) = self.verified_originals.lock()
                {
                    map.insert(key, digest.clone());
                }
                digest
            }
        };

        if verified == expected_sha {
            Some(resolved)
        } else {
            None
        }
    }

    pub fn recording_path(&self, session_id: &str) -> Option<PathBuf> {
        let raw = {
            let _guard = self.lock.lock().ok()?;
            let data = self.read_meta(session_id).ok().flatten()?;
            data.recording
                .get("path")
                .and_then(Value::as_str)?
                .trim()
                .to_string()
        };
        if raw.is_empty() {
            return None;
        }
        self.resolve_recording_path(&raw, true).ok()
    }

    pub fn set_speaker_name(
        &self,
        session_id: &str,
        speaker_id: &str,
        name: &str,
    ) -> Result<(), String> {
        let key = speaker_id.trim();
        if !key.starts_with("SPEAKER_") {
            return Err("speaker id non valido".to_string());
        }
        let _guard = self.lock.lock().map_err(|_| "lock poisoned".to_string())?;
        let mut data = self.require_meta(session_id)?;
        let before = data
            .speaker_names
            .get(key)
            .cloned()
            .map(Value::String)
            .unwrap_or(Value::Null);
        let cleaned = name.trim();
        let after = if cleaned.is_empty() {
            data.speaker_names.remove(key);
            Value::Null
        } else {
            data.speaker_names
                .insert(key.to_string(), cleaned.to_string());
            Value::String(cleaned.to_string())
        };
        self.commit_review(
            session_id,
            &mut data,
            vec![ReviewChange {
                scope: "name".to_string(),
                index: None,
                field: key.to_string(),
                key: None,
                before,
                after,
                at: 0.0,
            }],
        )
    }

    pub fn edit_review_segments(
        &self,
        session_id: &str,
        edits: &BTreeMap<usize, ReviewDraftEdit>,
    ) -> Result<(), String> {
        if edits.is_empty() {
            return Ok(());
        }
        let _guard = self.lock.lock().map_err(|_| "lock poisoned".to_string())?;
        let mut data = self.require_meta(session_id)?;
        for (&idx, edit) in edits {
            require_same_segment(&data, idx, &edit.review_key)?;
        }
        let mut changes = Vec::new();
        for (&idx, ReviewDraftEdit { text, .. }) in edits {
            let item = &mut data.review_segments[idx];
            if item.text == *text {
                continue;
            }
            let anchor = review_key(idx, item);
            changes.push(ReviewChange {
                scope: "segment".to_string(),
                index: Some(idx),
                field: "text".to_string(),
                key: Some(anchor),
                before: Value::String(item.text.clone()),
                after: Value::String(text.clone()),
                at: 0.0,
            });
            if item.raw_text.is_empty() {
                item.raw_text = item.text.clone();
            }
            item.text = text.clone();
        }
        if changes.is_empty() {
            return Ok(());
        }
        self.commit_review(session_id, &mut data, changes)
    }

    pub fn set_review_speaker_override(
        &self,
        session_id: &str,
        index: usize,
        key: &str,
        speaker_id: &str,
    ) -> Result<(), String> {
        let ov = speaker_id.trim();
        if !ov.is_empty() && !ov.starts_with("SPEAKER_") {
            return Err("speaker id non valido".to_string());
        }
        let _guard = self.lock.lock().map_err(|_| "lock poisoned".to_string())?;
        let mut data = self.require_meta(session_id)?;
        require_same_segment(&data, index, key)?;
        if !ov.is_empty() {
            let mut known: HashSet<&str> = data
                .diarization_segments
                .iter()
                .chain(data.speaker_diarization_segments.iter())
                .map(|t| t.speaker_id.as_str())
                .filter(|s| !s.is_empty())
                .collect();
            for k in data.speaker_names.keys() {
                known.insert(k.as_str());
            }
            for seg in &data.review_segments {
                if let Some(s) = seg.speaker_id.as_deref() {
                    known.insert(s);
                }
            }
            if !known.contains(ov) {
                return Err("speaker non presente nella riunione".to_string());
            }
        }
        let item = &mut data.review_segments[index];
        let before = item
            .speaker_override
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null);
        let anchor = review_key(index, item);
        let after = if ov.is_empty() {
            item.speaker_override = None;
            Value::Null
        } else {
            item.speaker_override = Some(ov.to_string());
            Value::String(ov.to_string())
        };
        self.commit_review(
            session_id,
            &mut data,
            vec![ReviewChange {
                scope: "segment".to_string(),
                index: Some(index),
                field: "speaker_override".to_string(),
                key: Some(anchor),
                before,
                after,
                at: 0.0,
            }],
        )
    }

    pub fn undo_review(&self, session_id: &str, redo: bool) -> Result<(), String> {
        let _guard = self.lock.lock().map_err(|_| "lock poisoned".to_string())?;
        let mut data = self.require_meta(session_id)?;
        let changes = if redo {
            data.review_redo.pop()
        } else {
            data.review_undo.pop()
        };
        let Some(changes) = changes else {
            return Ok(());
        };
        for change in &changes {
            if change.scope == "segment" {
                let Some(idx) = change.index else {
                    return Err("Interventi cambiati dopo il ricalcolo".to_string());
                };
                if idx >= data.review_segments.len()
                    || change.key.as_deref()
                        != Some(review_key(idx, &data.review_segments[idx]).as_str())
                {
                    return Err(
                        "Interventi cambiati dopo il ricalcolo: annullamento non compatibile"
                            .to_string(),
                    );
                }
            }
        }
        for change in &changes {
            let val = if redo { &change.after } else { &change.before };
            if change.scope == "name" {
                if val.is_null() {
                    data.speaker_names.remove(&change.field);
                } else if let Some(s) = val.as_str() {
                    data.speaker_names
                        .insert(change.field.clone(), s.to_string());
                }
            } else if let Some(idx) = change.index {
                let row = &mut data.review_segments[idx];
                match change.field.as_str() {
                    "text" => {
                        row.text = val.as_str().unwrap_or("").to_string();
                    }
                    "speaker_override" => {
                        row.speaker_override = val.as_str().map(str::to_string);
                    }
                    _ => {}
                }
            }
        }
        let target_stack = if redo {
            &mut data.review_undo
        } else {
            &mut data.review_redo
        };
        target_stack.push(changes);
        if target_stack.len() > UNDO_STACK_LIMIT {
            let excess = target_stack.len() - UNDO_STACK_LIMIT;
            target_stack.drain(..excess);
        }
        data.review_revision += 1;
        self.write_meta(session_id, &data)
    }

    pub fn save_review_drafts(
        &self,
        session_id: &str,
        edits: &BTreeMap<usize, ReviewDraftEdit>,
        owner: &str,
        revision: i64,
    ) -> Result<(), String> {
        let _guard = self.lock.lock().map_err(|_| "lock poisoned".to_string())?;
        let data = self.require_meta(session_id)?;
        let previous = self.read_drafts(session_id)?.unwrap_or_default();
        if previous.owner == owner && previous.revision > revision {
            return Ok(());
        }
        let mut normalized = BTreeMap::new();
        for (&idx, draft) in edits {
            normalized.insert(idx.to_string(), draft.clone());
        }
        let mut conflicts = previous.conflicts;
        for (raw_idx, draft) in previous.edits {
            if let Ok(idx) = raw_idx.parse::<usize>() {
                let stale = match data.review_segments.get(idx) {
                    Some(row) => draft.review_key != review_key(idx, row),
                    None => true,
                };
                if stale {
                    let conflict = json!({
                        "index": idx,
                        "text": draft.text,
                        "base_text": draft.base_text,
                        "review_key": draft.review_key,
                    });
                    if !conflicts.contains(&conflict) {
                        conflicts.push(conflict);
                    }
                }
            }
        }
        let checkpoint = ReviewDraftCheckpoint {
            owner: owner.to_string(),
            revision,
            edits: normalized,
            conflicts,
        };
        let path = self.draft_path(session_id)?;
        let mut bytes = serde_json::to_vec_pretty(&checkpoint).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        atomic_write_bytes(&path, &bytes, 0o600).map_err(|e| e.to_string())
    }

    pub fn export(&self, session_id: &str, target: &Path, fmt: &str) -> Result<PathBuf, String> {
        let loaded = self
            .get(session_id)
            .ok_or_else(|| "riunione non trovata".to_string())?;
        let format_name = fmt
            .trim()
            .to_ascii_lowercase()
            .trim_start_matches('.')
            .to_string();
        let content = render_meeting_export(
            &loaded.metadata.review_segments,
            &loaded.metadata.speaker_names,
            &format_name,
        )?;
        let mut path = target.to_path_buf();
        let has_ext = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case(&format_name));
        if !has_ext {
            path.set_extension(&format_name);
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && !parent.is_dir()
        {
            return Err(format!("directory non trovata: {}", parent.display()));
        }
        atomic_write_bytes(&path, content.as_bytes(), 0o644).map_err(|e| e.to_string())?;
        Ok(path)
    }

    pub fn delete_audio(&self, session_id: &str) -> Result<bool, String> {
        let _guard = self.lock.lock().map_err(|_| "lock poisoned".to_string())?;
        let mut data = self.require_meta(session_id)?;
        let mut deleted = false;
        for path in self.audio_paths(&data) {
            match fs::remove_file(&path) {
                Ok(()) => deleted = true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("Impossibile eliminare {}: {e}", path.display())),
            }
        }
        data.recording = json!({});
        data.original_recording = Some(json!({}));
        if let Some(acq) = data.acquisition.as_object_mut()
            && let Some(sources) = acq.get_mut("sources").and_then(Value::as_array_mut)
        {
            for item in sources {
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("recording".to_string(), json!({}));
                }
            }
        }
        self.write_meta(session_id, &data)?;
        Ok(deleted)
    }

    pub fn delete_meeting(&self, session_id: &str) -> Result<bool, String> {
        if self.meta_path(session_id)?.is_file() {
            self.delete_audio(session_id)?;
        }
        let _guard = self.lock.lock().map_err(|_| "lock poisoned".to_string())?;
        if let Ok(path) = self.meta_path(session_id) {
            let _ = fs::remove_file(path);
        }
        if let Ok(dpath) = self.draft_path(session_id) {
            let _ = fs::remove_file(dpath);
        }
        self.history.delete_session(session_id)
    }

    /// Meetings whose audio is older than the retention.
    pub fn expired_audio(&self, retention_days: u32) -> Vec<String> {
        if retention_days == 0 || !self.root.is_dir() {
            return Vec::new();
        }
        let cutoff = Timestamp::now() - SignedDuration::from_hours((retention_days as i64) * 24);
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut expired = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") || !path.is_file() {
                continue;
            }
            let Some(sid) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(Some(data)) = self.read_meta(sid) else {
                continue;
            };
            let existing: Vec<PathBuf> = self
                .audio_paths(&data)
                .into_iter()
                .filter(|p| p.is_file())
                .collect();
            if existing.is_empty() {
                continue;
            }
            let newest = existing
                .iter()
                .filter_map(|p| fs::metadata(p).ok()?.modified().ok())
                .filter_map(|st| Timestamp::try_from(st).ok())
                .max();
            if newest.is_none_or(|t| t >= cutoff) {
                continue;
            }
            expired.push(sid.to_string());
        }
        expired
    }

    fn commit_review(
        &self,
        session_id: &str,
        data: &mut MeetingMetadata,
        changes: Vec<ReviewChange>,
    ) -> Result<(), String> {
        let mut changes: Vec<ReviewChange> = changes
            .into_iter()
            .filter(|c| c.before != c.after)
            .collect();
        if changes.is_empty() {
            return Ok(());
        }
        let now = unix_now_f64();
        for c in &mut changes {
            c.at = now;
        }
        let can_merge = data.review_redo.is_empty()
            && changes.len() == 1
            && changes[0].scope == "segment"
            && changes[0].field == "text"
            && data.review_undo.last().is_some_and(|top| {
                top.len() == 1
                    && top[0].scope == changes[0].scope
                    && top[0].index == changes[0].index
                    && top[0].key == changes[0].key
                    && top[0].field == changes[0].field
                    && (now - top[0].at) <= UNDO_MERGE_WINDOW_S
            });

        if can_merge {
            let last = data.review_undo.last_mut().unwrap();
            last[0].after = changes[0].after.clone();
            last[0].at = now;
            if last[0].before == last[0].after {
                data.review_undo.pop();
            }
        } else {
            data.review_undo.push(changes);
            if data.review_undo.len() > UNDO_STACK_LIMIT {
                let excess = data.review_undo.len() - UNDO_STACK_LIMIT;
                data.review_undo.drain(..excess);
            }
        }
        data.review_redo.clear();
        data.review_revision += 1;
        self.write_meta(session_id, data)
    }

    /// True for a track or mix of this meeting; unlike `playback_path` it verifies nothing.
    pub fn owns_audio(&self, session_id: &str, path: &Path) -> bool {
        let Ok(path) = fs::canonicalize(path) else {
            return false;
        };
        let data = {
            let _guard = self.lock.lock();
            self.read_meta(session_id).ok().flatten()
        };
        data.is_some_and(|data| self.audio_paths(&data).contains(&path))
    }

    fn audio_paths(&self, data: &MeetingMetadata) -> Vec<PathBuf> {
        let mut result = Vec::new();
        if let Some(orig) = data
            .original_recording
            .as_ref()
            .and_then(|v| v.get("path"))
            .and_then(Value::as_str)
            && let Ok(p) = self.resolve_original_path(orig)
        {
            result.push(p);
        }
        let mut raw_paths = Vec::new();
        if let Some(p) = data.recording.get("path").and_then(Value::as_str) {
            raw_paths.push(p.to_string());
        }
        if let Some(sources) = data.acquisition.get("sources").and_then(Value::as_array) {
            for item in sources {
                if let Some(p) = item
                    .get("recording")
                    .and_then(|r| r.get("path"))
                    .and_then(Value::as_str)
                {
                    raw_paths.push(p.to_string());
                }
            }
        }
        for raw in raw_paths {
            if let Ok(p) = self.resolve_recording_path(&raw, false)
                && !result.contains(&p)
            {
                result.push(p);
            }
        }
        // Tracks and mixes left by an interrupted meeting are not in the metadata yet.
        let prefixes = [".", "-original.", "-source-"].map(|s| format!("{}{s}", data.id));
        for entry in fs::read_dir(&self.recordings_dir)
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = entry.file_name();
            if prefixes
                .iter()
                .any(|p| name.to_string_lossy().starts_with(p))
                && let Ok(path) = fs::canonicalize(entry.path())
                && !result.contains(&path)
            {
                result.push(path);
            }
        }
        result
    }

    fn resolve_original_path(&self, raw: &str) -> Result<PathBuf, String> {
        let root =
            fs::canonicalize(&self.recordings_dir).unwrap_or_else(|_| self.recordings_dir.clone());
        let candidate = PathBuf::from(raw);
        let resolved = fs::canonicalize(&candidate).unwrap_or(candidate);
        let name = resolved.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if resolved.parent() != Some(root.as_path()) || !name.contains("-original") {
            return Err("percorso originale non valido".to_string());
        }
        Ok(resolved)
    }

    fn resolve_recording_path(&self, raw: &str, require_exists: bool) -> Result<PathBuf, String> {
        let root =
            fs::canonicalize(&self.recordings_dir).unwrap_or_else(|_| self.recordings_dir.clone());
        let candidate = PathBuf::from(raw);
        let resolved = if require_exists {
            fs::canonicalize(&candidate).map_err(|e| e.to_string())?
        } else {
            fs::canonicalize(&candidate).unwrap_or(candidate)
        };
        let is_flac = resolved
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("flac"));
        if resolved.parent() != Some(root.as_path()) || !is_flac {
            return Err("percorso registrazione non valido".to_string());
        }
        Ok(resolved)
    }

    fn meta_path(&self, session_id: &str) -> Result<PathBuf, String> {
        let safe = validate_session_id(session_id)?;
        Ok(self.root.join(format!("{safe}.json")))
    }

    fn draft_path(&self, session_id: &str) -> Result<PathBuf, String> {
        let safe = validate_session_id(session_id)?;
        Ok(self.root.join("review-drafts").join(format!("{safe}.json")))
    }

    fn read_meta(&self, session_id: &str) -> Result<Option<MeetingMetadata>, String> {
        let path = self.meta_path(session_id)?;
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let meta: MeetingMetadata = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        Ok(Some(meta))
    }

    fn require_meta(&self, session_id: &str) -> Result<MeetingMetadata, String> {
        self.read_meta(session_id)?
            .ok_or_else(|| "riunione non trovata".to_string())
    }

    fn write_meta(&self, session_id: &str, data: &MeetingMetadata) -> Result<(), String> {
        let path = self.meta_path(session_id)?;
        let mut bytes = serde_json::to_vec_pretty(data).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        atomic_write_bytes(&path, &bytes, 0o600).map_err(|e| e.to_string())
    }

    fn read_drafts(&self, session_id: &str) -> Result<Option<ReviewDraftCheckpoint>, String> {
        let path = self.draft_path(session_id)?;
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let cp: ReviewDraftCheckpoint = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        Ok(Some(cp))
    }
}

fn unix_now_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// A speakers rerun may have replaced the segments an edit was made on.
fn require_same_segment(data: &MeetingMetadata, index: usize, key: &str) -> Result<(), String> {
    match data.review_segments.get(index) {
        Some(row) if review_key(index, row) == key => Ok(()),
        _ => Err("gli interventi sono cambiati dopo il ricalcolo".to_string()),
    }
}
