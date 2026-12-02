//! Thread-safe, crash-resistant TranscriptHistoryStore with in-memory search index
//! and 100% JSON schema compatibility with Python `core/transcript_history.py`.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use jiff::{SignedDuration, Timestamp};
use serde_json::Value;
use suite_platform::atomic_write_bytes;
use ut_core::models::{
    TranscriptSession, TranscriptSessionSummary, clean_session_name, parse_timestamp,
    session_title, validate_session_id,
};
use ut_core::transcript_export::{TranscriptSegment, normalize_segments, render_export};
use uuid::Uuid;

#[derive(Debug, Clone)]
struct IndexedEntry {
    mtime_ns: u128,
    size: u64,
    summary: TranscriptSessionSummary,
    haystack_lower: String,
}

#[derive(Debug, Clone)]
pub struct RecoveryAudioEntry {
    pub path: PathBuf,
    pub name: String,
    pub display_name: String,
    pub size_bytes: u64,
}

pub struct TranscriptHistoryStore {
    root: PathBuf,
    index: RwLock<HashMap<String, IndexedEntry>>,
}

impl TranscriptHistoryStore {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            index: RwLock::new(HashMap::new()),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn create_session(
        &self,
        kind: &str,
        model: &str,
        language: &str,
        source: &str,
        source_path: &str,
        status: &str,
    ) -> Result<String, String> {
        if !matches!(kind, "live" | "file" | "meeting") {
            return Err(format!("kind non valido: {kind}"));
        }
        let now_ts = Timestamp::now();
        let now = now_ts.strftime("%Y-%m-%dT%H:%M:%S+00:00").to_string();
        let stamp = now_ts.strftime("%Y%m%dT%H%M%SZ").to_string();
        let suffix = &Uuid::new_v4().simple().to_string()[..10];
        let session_id = format!("{stamp}-{suffix}");

        let session = TranscriptSession {
            id: session_id.clone(),
            kind: kind.to_string(),
            started_at: now.clone(),
            updated_at: now,
            status: status.to_string(),
            model: model.to_string(),
            language: language.to_string(),
            source: source.to_string(),
            source_path: source_path.to_string(),
            name: String::new(),
            ended_at: None,
            text: String::new(),
            segments: Vec::new(),
            derived_outputs: BTreeMap::new(),
        };
        self.write_session(&session)?;
        Ok(session_id)
    }

    pub fn append_text(&self, session_id: &str, text: &str) -> Result<(), String> {
        let addition = text.trim();
        if addition.is_empty() {
            return Ok(());
        }
        let mut session = self.read_session_required(session_id)?;
        if session.text.trim().is_empty() {
            session.text = addition.to_string();
        } else {
            session.text = format!("{} {addition}", session.text.trim_end());
        }
        session.updated_at = utc_now_iso();
        self.write_session(&session)
    }

    pub fn append_segments(
        &self,
        session_id: &str,
        segments: &[TranscriptSegment],
    ) -> Result<(), String> {
        let additions = normalize_segments(segments);
        if additions.is_empty() {
            return Ok(());
        }
        let mut session = self.read_session_required(session_id)?;
        session.segments.extend(additions);
        session.segments = normalize_segments(&session.segments);
        session.updated_at = utc_now_iso();
        self.write_session(&session)
    }

    pub fn save_derived_output(
        &self,
        session_id: &str,
        profile: &str,
        text: &str,
    ) -> Result<(), String> {
        let key = profile.trim().to_ascii_lowercase();
        if key.is_empty() {
            return Err("profilo post-processing non valido".to_string());
        }
        let mut session = self.read_session_required(session_id)?;
        session.derived_outputs.insert(key, text.to_string());
        session.updated_at = utc_now_iso();
        self.write_session(&session)
    }

    pub fn set_name(&self, session_id: &str, name: &str) -> Result<String, String> {
        let cleaned = clean_session_name(name)?;
        let mut session = self.read_session_required(session_id)?;
        session.name = cleaned.clone();
        session.updated_at = utc_now_iso();
        self.write_session(&session)?;
        Ok(cleaned)
    }

    pub fn set_status(&self, session_id: &str, status: &str, terminal: bool) -> Result<(), String> {
        let mut session = self.read_session_required(session_id)?;
        let now = utc_now_iso();
        session.status = status.to_string();
        session.updated_at = now.clone();
        if terminal {
            session.ended_at = Some(now);
        }
        self.write_session(&session)
    }

    pub fn get_session(&self, session_id: &str) -> Option<TranscriptSession> {
        self.read_session(session_id).ok().flatten()
    }

    pub fn read_quality_issues(&self, session_id: &str) -> Vec<Value> {
        let Ok(path) = self.quality_path(session_id) else {
            return Vec::new();
        };
        let Ok(raw) = fs::read_to_string(path) else {
            return Vec::new();
        };
        serde_json::from_str::<Vec<Value>>(&raw).unwrap_or_default()
    }

    pub fn append_quality_issues(&self, session_id: &str, issues: &[Value]) -> Result<(), String> {
        if issues.is_empty() {
            return Ok(());
        }
        let mut existing = self.read_quality_issues(session_id);
        existing.extend(issues.iter().cloned());
        let path = self.quality_path(session_id)?;
        let bytes = serde_json::to_vec_pretty(&existing).map_err(|e| e.to_string())?;
        atomic_write_bytes(&path, &bytes, 0o600).map_err(|e| e.to_string())
    }

    pub fn list_recent(&self, limit: usize) -> Vec<TranscriptSessionSummary> {
        self.search("", limit)
    }

    /// Fast indexed case-insensitive AND search over raw transcript and metadata.
    pub fn search(&self, query: &str, limit: usize) -> Vec<TranscriptSessionSummary> {
        let wanted = limit.clamp(1, 500);
        let terms: Vec<String> = query.split_whitespace().map(|t| t.to_lowercase()).collect();

        self.refresh_index();

        let guard = match self.index.read() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };

        let mut rows: Vec<&IndexedEntry> = guard
            .values()
            .filter(|entry| {
                terms
                    .iter()
                    .all(|term| entry.haystack_lower.contains(term.as_str()))
            })
            .collect();

        rows.sort_by_key(|a| std::cmp::Reverse(a.mtime_ns));
        rows.into_iter()
            .take(wanted)
            .map(|e| e.summary.clone())
            .collect()
    }

    pub fn delete_session(&self, session_id: &str) -> Result<bool, String> {
        let path = self.session_path(session_id)?;
        if !path.exists() {
            return Ok(false);
        }
        fs::remove_file(&path).map_err(|e| e.to_string())?;
        if let Ok(qpath) = self.quality_path(session_id) {
            let _ = fs::remove_file(qpath);
        }
        if let Ok(mut guard) = self.index.write() {
            guard.remove(session_id);
        }
        Ok(true)
    }

    pub fn export_session(
        &self,
        session_id: &str,
        target_path: &Path,
        format_name: &str,
        profile: &str,
    ) -> Result<PathBuf, String> {
        let fmt = format_name
            .trim()
            .to_ascii_lowercase()
            .trim_start_matches('.')
            .to_string();
        if !matches!(fmt.as_str(), "txt" | "srt") {
            return Err(format!("formato export non supportato: {format_name}"));
        }
        let session = self.read_session_required(session_id)?;
        let profile_key = profile.trim().to_ascii_lowercase();
        let selected_text = if profile_key.is_empty() || profile_key == "raw" {
            session.text.as_str()
        } else {
            session
                .derived_outputs
                .get(&profile_key)
                .map(String::as_str)
                .ok_or_else(|| format!("profilo non generato: {profile_key}"))?
        };
        let content = render_export(selected_text, &session.segments, &fmt)?;
        let mut target = target_path.to_path_buf();
        let has_ext = target
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case(&fmt));
        if !has_ext {
            target.set_extension(&fmt);
        }
        if let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
            && !parent.is_dir()
        {
            return Err(format!(
                "directory di destinazione non trovata: {}",
                parent.display()
            ));
        }
        atomic_write_bytes(&target, content.as_bytes(), 0o644).map_err(|e| e.to_string())?;
        Ok(target)
    }

    pub fn prune_older_than(&self, retention_days: u32) -> usize {
        if retention_days == 0 {
            return 0;
        }
        let cutoff = Timestamp::now() - SignedDuration::from_hours((retention_days as i64) * 24);
        let Ok(entries) = fs::read_dir(&self.root) else {
            return 0;
        };
        let mut deleted = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if !is_session_json(&path) {
                continue;
            }
            let Ok(session) = read_session_path(&path) else {
                continue;
            };
            let ts = session
                .ended_at
                .as_deref()
                .and_then(parse_timestamp)
                .or_else(|| parse_timestamp(&session.updated_at))
                .or_else(|| parse_timestamp(&session.started_at));
            if let Some(ts) = ts
                && ts < cutoff
                && fs::remove_file(&path).is_ok()
            {
                if let Ok(qpath) = self.quality_path(&session.id) {
                    let _ = fs::remove_file(qpath);
                }
                if let Ok(mut guard) = self.index.write() {
                    guard.remove(&session.id);
                }
                deleted += 1;
            }
        }
        deleted
    }

    pub fn migrate_legacy_session_names(&self, legacy_path: &Path) -> usize {
        if !legacy_path.is_file() {
            return 0;
        }
        let Ok(raw) = fs::read_to_string(legacy_path) else {
            return 0;
        };
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) else {
            return 0;
        };
        let mut migrated = 0usize;
        for (raw_id, raw_name) in map {
            let sid = raw_id.trim();
            if sid.is_empty() {
                continue;
            }
            let Some(name_str) = raw_name.as_str() else {
                continue;
            };
            let Ok(cleaned) = clean_session_name(name_str) else {
                continue;
            };
            if cleaned.is_empty() {
                continue;
            }
            if let Ok(Some(mut session)) = self.read_session(sid)
                && session.name.is_empty()
            {
                session.name = cleaned;
                session.updated_at = utc_now_iso();
                if self.write_session(&session).is_ok() {
                    migrated += 1;
                }
            }
        }
        let _ = fs::remove_file(legacy_path);
        migrated
    }

    pub fn list_recovery_wavs(cache_dir: &Path) -> Vec<RecoveryAudioEntry> {
        let Ok(entries) = fs::read_dir(cache_dir) else {
            return Vec::new();
        };
        let mut items = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with("recovery-") && name.ends_with(".wav") && path.is_file() {
                let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
                items.push(RecoveryAudioEntry {
                    display_name: format!("{name} ({:.1} KiB)", size_bytes as f64 / 1024.0),
                    name: name.to_string(),
                    path,
                    size_bytes,
                });
            }
        }
        items.sort_by(|a, b| b.name.cmp(&a.name));
        items
    }

    fn refresh_index(&self) {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return;
        };
        let mut disk_meta: HashMap<String, (PathBuf, u128, u64)> = HashMap::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !is_session_json(&path) {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            disk_meta.insert(stem.to_string(), (path, mtime_ns, meta.len()));
        }

        let mut to_parse: Vec<(String, PathBuf, u128, u64)> = Vec::new();
        {
            let Ok(guard) = self.index.read() else {
                return;
            };
            for (id, (path, mtime_ns, size)) in &disk_meta {
                match guard.get(id) {
                    Some(existing) if existing.mtime_ns == *mtime_ns && existing.size == *size => {}
                    _ => to_parse.push((id.clone(), path.clone(), *mtime_ns, *size)),
                }
            }
        }

        let mut parsed: Vec<(String, IndexedEntry)> = Vec::with_capacity(to_parse.len());
        for (id, path, mtime_ns, size) in to_parse {
            if let Ok(session) = read_session_path(&path) {
                parsed.push((id, build_indexed_entry(&session, mtime_ns, size)));
            }
        }

        if let Ok(mut guard) = self.index.write() {
            guard.retain(|k, _| disk_meta.contains_key(k));
            for (id, entry) in parsed {
                guard.insert(id, entry);
            }
        }
    }

    fn session_path(&self, session_id: &str) -> Result<PathBuf, String> {
        let safe = validate_session_id(session_id)?;
        Ok(self.root.join(format!("{safe}.json")))
    }

    fn quality_path(&self, session_id: &str) -> Result<PathBuf, String> {
        let safe = validate_session_id(session_id)?;
        Ok(self.root.join(format!("{safe}.quality.json")))
    }

    fn read_session(&self, session_id: &str) -> Result<Option<TranscriptSession>, String> {
        let path = self.session_path(session_id)?;
        if !path.is_file() {
            return Ok(None);
        }
        read_session_path(&path).map(Some)
    }

    fn read_session_required(&self, session_id: &str) -> Result<TranscriptSession, String> {
        self.read_session(session_id)?
            .ok_or_else(|| "sessione non trovata".to_string())
    }

    fn write_session(&self, session: &TranscriptSession) -> Result<(), String> {
        let path = self.session_path(&session.id)?;
        let mut bytes = serde_json::to_vec_pretty(session).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        atomic_write_bytes(&path, &bytes, 0o600).map_err(|e| e.to_string())?;
        let (mtime_ns, size) = fs::metadata(&path)
            .map(|m| {
                let mt = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
                    .unwrap_or_else(|| {
                        SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_nanos())
                            .unwrap_or(0)
                    });
                (mt, m.len())
            })
            .unwrap_or((0, bytes.len() as u64));
        if let Ok(mut guard) = self.index.write() {
            guard.insert(
                session.id.clone(),
                build_indexed_entry(session, mtime_ns, size),
            );
        }
        Ok(())
    }
}

fn is_session_json(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.ends_with(".json") && !name.ends_with(".quality.json") && path.is_file()
}

fn read_session_path(path: &Path) -> Result<TranscriptSession, String> {
    let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
    serde_json::from_str::<TranscriptSession>(&raw).map_err(|e| e.to_string())
}

fn build_indexed_entry(session: &TranscriptSession, mtime_ns: u128, size: u64) -> IndexedEntry {
    let title = session_title(session);
    let haystack_lower = format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        session.text,
        session.name,
        title,
        session.source_path,
        session.source,
        session.model,
        session.language,
        session.kind,
        session.status
    )
    .to_lowercase();
    IndexedEntry {
        mtime_ns,
        size,
        summary: session.summary(),
        haystack_lower,
    }
}

pub fn utc_now_iso() -> String {
    Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%S+00:00")
        .to_string()
}
