//! Canonical domain models for TranscriptHistory, MeetingStore, ReviewDrafts,
//! Undo/Redo, and UI snapshots — 100% JSON schema compatible with Python.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use jiff::{Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::meeting_alignment::{
    DiarizationTurn, ReviewSegment, effective_speaker_id, speaker_label,
};
use crate::transcript_export::{TranscriptSegment, render_export};

pub const MAX_SESSION_NAME_LEN: usize = 120;
pub const UNDO_STACK_LIMIT: usize = 500;
pub const UNDO_MERGE_WINDOW_S: f64 = 10.0;

pub fn clean_session_name(name: &str) -> Result<String, String> {
    let cleaned = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().count() > MAX_SESSION_NAME_LEN {
        return Err("Il nome della sessione non può superare 120 caratteri".to_string());
    }
    Ok(cleaned)
}

pub fn validate_session_id(session_id: &str) -> Result<&str, String> {
    if session_id.is_empty()
        || !session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("session id non valido".to_string());
    }
    Ok(session_id)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptSession {
    pub id: String,
    pub kind: String,
    pub started_at: String,
    pub updated_at: String,
    pub status: String,
    pub model: String,
    pub language: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub source_path: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub ended_at: Option<String>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub segments: Vec<TranscriptSegment>,
    #[serde(default)]
    pub derived_outputs: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptSessionSummary {
    pub id: String,
    pub kind: String,
    pub started_at: String,
    pub updated_at: String,
    pub status: String,
    pub model: String,
    pub language: String,
    pub source: String,
    pub source_path: String,
    pub name: String,
    pub ended_at: Option<String>,
    pub display_name: String,
    pub text_preview: String,
    pub text_length: usize,
    pub segment_count: usize,
    pub derived_profiles: Vec<String>,
}

pub fn session_title(session: &TranscriptSession) -> String {
    if !session.name.is_empty() {
        return session.name.clone();
    }
    let source = if session.kind == "file" || session.source == "file" {
        Path::new(&session.source_path)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or("File")
            .to_string()
    } else if session.source == "application"
        && !session.source_path.is_empty()
        && !session.source_path.contains("alsa_")
        && !session.source_path.contains("pci-")
        && !session.source_path.contains('/')
    {
        session.source_path.clone()
    } else {
        match session.source.as_str() {
            "microphone" => "Microfono",
            "system" => "Audio di sistema",
            "application" => "Applicazione",
            "file" => "File",
            "meeting" => "Riunione",
            _ => "Trascrizione",
        }
        .to_string()
    };

    let date = parse_timestamp(&session.started_at)
        .map(|ts| {
            let local = ts.to_zoned(TimeZone::system());
            local.strftime("%d/%m/%Y %H:%M").to_string()
        })
        .unwrap_or_else(|| "Data non disponibile".to_string());
    format!("{source} · {date}")
}

pub fn parse_timestamp(value: &str) -> Option<Timestamp> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(ts) = trimmed.parse::<Timestamp>() {
        return Some(ts);
    }
    // Accept naive ISO-8601 assuming UTC
    let with_z = format!("{trimmed}Z");
    with_z.parse::<Timestamp>().ok()
}

impl TranscriptSession {
    pub fn summary(&self) -> TranscriptSessionSummary {
        let compact = self.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let preview: String = compact.chars().take(220).collect();
        TranscriptSessionSummary {
            id: self.id.clone(),
            kind: self.kind.clone(),
            started_at: self.started_at.clone(),
            updated_at: self.updated_at.clone(),
            status: self.status.clone(),
            model: self.model.clone(),
            language: self.language.clone(),
            source: self.source.clone(),
            source_path: self.source_path.clone(),
            name: self.name.clone(),
            ended_at: self.ended_at.clone(),
            display_name: session_title(self),
            text_preview: preview,
            text_length: self.text.chars().count(),
            segment_count: self.segments.len(),
            derived_profiles: self.derived_outputs.keys().cloned().collect(),
        }
    }

    pub fn matches_terms(&self, terms: &[String]) -> bool {
        if terms.is_empty() {
            return true;
        }
        let title = session_title(self);
        let haystack = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            self.text,
            self.name,
            title,
            self.source_path,
            self.source,
            self.model,
            self.language,
            self.kind,
            self.status
        )
        .to_lowercase();
        terms.iter().all(|term| haystack.contains(term.as_str()))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordingInfo {
    pub path: String,
    pub duration_s: f64,
    pub size_bytes: u64,
    #[serde(default = "default_sample_rate")]
    pub sample_rate: u32,
    #[serde(default = "default_channels")]
    pub channels: u16,
    #[serde(default = "default_flac")]
    pub format: String,
}

fn default_sample_rate() -> u32 {
    16_000
}
fn default_channels() -> u16 {
    1
}
fn default_flac() -> String {
    "flac".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OriginalRecordingInfo {
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewChange {
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
    pub field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub before: Value,
    pub after: Value,
    #[serde(default)]
    pub at: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MeetingMetadata {
    pub id: String,
    #[serde(default)]
    pub recording: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_recording: Option<Value>,
    #[serde(default = "default_acquisition")]
    pub acquisition: Value,
    #[serde(default)]
    pub processing_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processing_pipeline: Option<Value>,
    #[serde(default)]
    pub num_speakers: u32,
    #[serde(default)]
    pub diarization_segments: Vec<DiarizationTurn>,
    #[serde(default)]
    pub speaker_diarization_segments: Vec<DiarizationTurn>,
    #[serde(default)]
    pub speaker_names: HashMap<String, String>,
    #[serde(default)]
    pub review_segments: Vec<ReviewSegment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_undo: Vec<Vec<ReviewChange>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_redo: Vec<Vec<ReviewChange>>,
    #[serde(default)]
    pub review_revision: u64,
}

fn default_acquisition() -> Value {
    serde_json::json!({ "mode": "realtime", "sources": [] })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDraftEdit {
    pub text: String,
    pub base_text: String,
    pub review_key: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ReviewDraftCheckpoint {
    pub owner: String,
    pub revision: i64,
    #[serde(default)]
    pub edits: BTreeMap<String, ReviewDraftEdit>,
    #[serde(default)]
    pub conflicts: Vec<Value>,
}

/// Computes the exact SHA-256 review anchor key matching `MeetingStore._review_key` in Python:
/// `json.dumps([index, source_segment_index, source_word_start, source_word_end, start, end, raw_text], ensure_ascii=False)`.
pub fn review_key(index: usize, row: &ReviewSegment) -> String {
    let raw = if row.raw_text.is_empty() {
        &row.text
    } else {
        &row.raw_text
    };
    let arr = serde_json::json!([
        index,
        row.source_segment_index,
        row.source_word_start,
        row.source_word_end,
        row.start,
        row.end,
        raw
    ]);
    // Python `json.dumps` uses `, ` and `: ` separators by default.
    let serialized = python_json_array(&arr);
    let digest = Sha256::digest(serialized.as_bytes());
    hex_lower(&digest)
}

fn python_json_array(arr: &Value) -> String {
    match arr {
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(python_json_value).collect();
            format!("[{}]", inner.join(", "))
        }
        other => python_json_value(other),
    }
}

fn python_json_value(val: &Value) -> String {
    match val {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else if let Some(f) = n.as_f64() {
                if f.fract() == 0.0 && f.abs() < 1e16 {
                    format!("{f:.1}")
                } else {
                    n.to_string()
                }
            } else {
                n.to_string()
            }
        }
        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string()),
        _ => serde_json::to_string(val).unwrap_or_default(),
    }
}

pub fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn render_meeting_text(
    review_segments: &[ReviewSegment],
    speaker_names: &HashMap<String, String>,
) -> String {
    let mut blocks: Vec<(Option<String>, Vec<String>)> = Vec::new();
    for item in review_segments {
        let text = item.text.trim();
        if text.is_empty() {
            continue;
        }
        let spk = effective_speaker_id(item).map(str::to_string);
        if let Some(ref s) = spk
            && let Some(last) = blocks.last_mut()
            && last.0.as_deref() == Some(s.as_str())
        {
            last.1.push(text.to_string());
            continue;
        }
        blocks.push((spk, vec![text.to_string()]));
    }
    blocks
        .into_iter()
        .map(|(spk, parts)| {
            format!(
                "{}: {}",
                speaker_label(spk.as_deref(), speaker_names),
                parts.join(" ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn render_meeting_export(
    review_segments: &[ReviewSegment],
    speaker_names: &HashMap<String, String>,
    format_name: &str,
) -> Result<String, String> {
    let fmt = format_name.trim().to_ascii_lowercase();
    let fmt = fmt.trim_start_matches('.');
    match fmt {
        "txt" => {
            let rendered = render_meeting_text(review_segments, speaker_names);
            Ok(format!("{}\n", rendered.trim_end()))
        }
        "srt" => {
            let segments: Vec<TranscriptSegment> = review_segments
                .iter()
                .filter_map(|item| {
                    let text = item.text.trim();
                    if text.is_empty() {
                        return None;
                    }
                    let label = speaker_label(effective_speaker_id(item), speaker_names);
                    Some(TranscriptSegment {
                        start: item.start,
                        end: item.end,
                        text: format!("{label}: {text}"),
                        words: Vec::new(),
                        quality_issues: None,
                        quality_recovery: None,
                    })
                })
                .collect();
            render_export("", &segments, "srt")
        }
        _ => Err("formato riunione non supportato".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_key_matches_python_sha256() {
        let row = ReviewSegment {
            start: 0.0,
            end: 1.8,
            raw_text: "Ciao mondo".into(),
            text: "Ciao mondo".into(),
            speaker_id: Some("SPEAKER_00".into()),
            speaker_override: None,
            uncertain: false,
            speaker_candidates: vec![],
            alignment: "segment".into(),
            source_segment_index: None,
            source_word_start: None,
            source_word_end: None,
            alignment_warnings: vec![],
            overlap_speakers: vec![],
            quality_issues: None,
            quality_recovery: None,
            alignment_recovery_text: None,
        };
        let key = review_key(0, &row);
        // Python: hashlib.sha256(json.dumps([0, None, None, None, 0.0, 1.8, "Ciao mondo"], ensure_ascii=False).encode()).hexdigest()
        let expected = hex_lower(&Sha256::digest(
            b"[0, null, null, null, 0.0, 1.8, \"Ciao mondo\"]",
        ));
        assert_eq!(key, expected);
    }

    #[test]
    fn render_meeting_merges_consecutive_same_speaker() {
        let segs = vec![
            ReviewSegment {
                start: 0.0,
                end: 1.0,
                raw_text: "Ciao".into(),
                text: "Ciao".into(),
                speaker_id: Some("SPEAKER_00".into()),
                speaker_override: None,
                uncertain: false,
                speaker_candidates: vec![],
                alignment: "word".into(),
                source_segment_index: Some(0),
                source_word_start: Some(0),
                source_word_end: Some(1),
                alignment_warnings: vec![],
                overlap_speakers: vec![],
                quality_issues: None,
                quality_recovery: None,
                alignment_recovery_text: None,
            },
            ReviewSegment {
                start: 1.0,
                end: 2.0,
                raw_text: "come stai?".into(),
                text: "come stai?".into(),
                speaker_id: Some("SPEAKER_00".into()),
                speaker_override: None,
                uncertain: false,
                speaker_candidates: vec![],
                alignment: "word".into(),
                source_segment_index: Some(0),
                source_word_start: Some(1),
                source_word_end: Some(3),
                alignment_warnings: vec![],
                overlap_speakers: vec![],
                quality_issues: None,
                quality_recovery: None,
                alignment_recovery_text: None,
            },
            ReviewSegment {
                start: 2.0,
                end: 3.0,
                raw_text: "Bene!".into(),
                text: "Bene!".into(),
                speaker_id: Some("SPEAKER_01".into()),
                speaker_override: None,
                uncertain: false,
                speaker_candidates: vec![],
                alignment: "word".into(),
                source_segment_index: Some(1),
                source_word_start: Some(0),
                source_word_end: Some(1),
                alignment_warnings: vec![],
                overlap_speakers: vec![],
                quality_issues: None,
                quality_recovery: None,
                alignment_recovery_text: None,
            },
        ];
        let mut names = HashMap::new();
        names.insert("SPEAKER_00".to_string(), "Francesco".to_string());
        let txt = render_meeting_text(&segs, &names);
        assert_eq!(txt, "Francesco: Ciao come stai?\n\nSpeaker 2: Bene!");
    }
}
