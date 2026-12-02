//! Reconcile Whisper/Qwen word timing with Community-1 speaker diarization
//! matching `core/meeting_alignment.py` to the exact invariant.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::transcript_export::{TranscriptSegment, normalize_segments};
use crate::word_timing::{LexicalWord, lexical_words};

const UNCERTAINTY_RATIO: f64 = 0.8;
const POINT_WINDOW_S: f64 = 0.04;
const OVERLAP_EPSILON_S: f64 = 0.03;
const SCORE_SCALE: f64 = 1_000_000_000.0; // 1e9 == _SCORE_PRECISION = 9
const MAX_CONTINUITY_GAP_S: f64 = 0.6;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiarizationTurn {
    pub start: f64,
    pub end: f64,
    pub speaker_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewSegment {
    pub start: f64,
    pub end: f64,
    #[serde(default)]
    pub raw_text: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub speaker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker_override: Option<String>,
    #[serde(default)]
    pub uncertain: bool,
    #[serde(default)]
    pub speaker_candidates: Vec<String>,
    #[serde(default = "default_alignment")]
    pub alignment: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_segment_index: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_word_start: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_word_end: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alignment_warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlap_speakers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_issues: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_recovery: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alignment_recovery_text: Option<String>,
}

fn default_alignment() -> String {
    "segment".to_string()
}

fn round_score(v: f64) -> i64 {
    (v * SCORE_SCALE).round() as i64
}

fn valid_diarization_segments(segments: &[DiarizationTurn]) -> Vec<DiarizationTurn> {
    let mut output: Vec<DiarizationTurn> = Vec::with_capacity(segments.len());
    for item in segments {
        if !item.start.is_finite() || !item.end.is_finite() {
            continue;
        }
        let start = item.start.max(0.0);
        let end = item.end.max(start);
        let speaker_id = item.speaker_id.trim();
        if end <= start || speaker_id.is_empty() {
            continue;
        }
        output.push(DiarizationTurn {
            start,
            end,
            speaker_id: speaker_id.to_string(),
        });
    }
    output.sort_by(|a, b| {
        a.start
            .total_cmp(&b.start)
            .then_with(|| a.end.total_cmp(&b.end))
            .then_with(|| a.speaker_id.cmp(&b.speaker_id))
    });
    output
}

fn assign_interval(
    start: f64,
    end: f64,
    diarization: &[DiarizationTurn],
) -> (Option<String>, bool, Vec<String>) {
    let mut probe_start = start.max(0.0);
    let mut probe_end = end.max(probe_start);
    if probe_end - probe_start < POINT_WINDOW_S {
        let midpoint = (probe_start + probe_end) * 0.5;
        probe_start = (midpoint - POINT_WINDOW_S * 0.5).max(0.0);
        probe_end = midpoint + POINT_WINDOW_S * 0.5;
    }

    let mut overlaps: HashMap<&str, f64> = HashMap::new();
    for turn in diarization {
        let overlap = (probe_end.min(turn.end) - probe_start.max(turn.start)).max(0.0);
        if overlap > 0.0 {
            *overlaps.entry(turn.speaker_id.as_str()).or_insert(0.0) += overlap;
        }
    }

    let mut ranked: Vec<(&str, f64)> = overlaps.into_iter().collect();
    ranked.sort_by(|a, b| {
        round_score(b.1)
            .cmp(&round_score(a.1))
            .then_with(|| a.0.cmp(b.0))
    });

    let candidates: Vec<String> = ranked
        .iter()
        .take(2)
        .map(|(s, _)| (*s).to_string())
        .collect();
    if ranked.is_empty() {
        return (None, true, candidates);
    }

    let best_score = round_score(ranked[0].1) as f64 / SCORE_SCALE;
    let second_score = if ranked.len() > 1 {
        round_score(ranked[1].1) as f64 / SCORE_SCALE
    } else {
        0.0
    };
    let uncertain =
        ranked.len() > 1 && best_score > 0.0 && (second_score / best_score) >= UNCERTAINTY_RATIO;
    let speaker = if uncertain {
        None
    } else {
        Some(ranked[0].0.to_string())
    };
    (speaker, uncertain, candidates)
}

fn continuity_speaker(
    start: f64,
    end: f64,
    exclusive: &[DiarizationTurn],
    regular: &[DiarizationTurn],
) -> Option<String> {
    if end <= start || end - start > MAX_CONTINUITY_GAP_S {
        return None;
    }
    let before = exclusive
        .iter()
        .filter(|t| t.end <= start)
        .max_by(|a, b| a.end.total_cmp(&b.end))?;
    let after = exclusive
        .iter()
        .filter(|t| t.start >= end)
        .min_by(|a, b| a.start.total_cmp(&b.start))?;

    let speaker = &before.speaker_id;
    if speaker != &after.speaker_id {
        return None;
    }
    if after.start - before.end > MAX_CONTINUITY_GAP_S {
        return None;
    }
    let contradicted = exclusive.iter().chain(regular.iter()).any(|turn| {
        turn.speaker_id != *speaker && turn.start < after.start && turn.end > before.end
    });
    if contradicted {
        None
    } else {
        Some(speaker.clone())
    }
}

fn true_overlap_speakers(start: f64, end: f64, regular: &[DiarizationTurn]) -> Vec<String> {
    let relevant: Vec<&DiarizationTurn> = regular
        .iter()
        .filter(|turn| (end.min(turn.end) - start.max(turn.start)) > OVERLAP_EPSILON_S)
        .collect();
    let mut overlapping: BTreeSet<String> = BTreeSet::new();
    for (idx, left) in relevant.iter().enumerate() {
        for right in &relevant[idx + 1..] {
            if left.speaker_id == right.speaker_id {
                continue;
            }
            let overlap = end.min(left.end).min(right.end) - start.max(left.start).max(right.start);
            if overlap > OVERLAP_EPSILON_S {
                overlapping.insert(left.speaker_id.clone());
                overlapping.insert(right.speaker_id.clone());
            }
        }
    }
    overlapping.into_iter().collect()
}

struct AssignedWord {
    word_index: usize,
    word_end: usize,
    word: String,
    start: f64,
    end: f64,
    speaker_id: Option<String>,
    uncertain: bool,
    speaker_candidates: Vec<String>,
    alignment_warnings: Vec<String>,
}

#[derive(PartialEq, Eq)]
enum GroupKey {
    Uncertain(Vec<String>),
    Speaker(Option<String>),
}

fn word_group_key(w: &AssignedWord) -> GroupKey {
    if w.uncertain {
        let mut cands = w.speaker_candidates.clone();
        cands.sort();
        GroupKey::Uncertain(cands)
    } else {
        GroupKey::Speaker(w.speaker_id.clone())
    }
}

fn group_candidates(group: &[AssignedWord]) -> Vec<String> {
    let mut set: BTreeSet<String> = BTreeSet::new();
    let primary = group[0].speaker_id.as_deref().unwrap_or("");
    for w in group {
        for c in &w.speaker_candidates {
            if !c.is_empty() {
                set.insert(c.clone());
            }
        }
    }
    let mut ordered: Vec<String> = set.into_iter().collect();
    if !primary.is_empty()
        && let Some(pos) = ordered.iter().position(|x| x == primary)
    {
        let p = ordered.remove(pos);
        ordered.insert(0, p);
    }
    ordered.truncate(2);
    ordered
}

fn align_word_segment(
    source_index: usize,
    words: &[LexicalWord],
    exclusive: &[DiarizationTurn],
    regular: &[DiarizationTurn],
) -> Vec<ReviewSegment> {
    let mut assigned: Vec<AssignedWord> = Vec::with_capacity(words.len());
    for word in words {
        if word.word.trim().is_empty() {
            continue;
        }
        let start = word.start;
        let end = word.end.max(start);
        let (mut speaker_id, mut uncertain, mut candidates) =
            assign_interval(start, end, exclusive);
        let mut warnings: Vec<String> = Vec::new();
        if candidates.is_empty()
            && let Some(continued) = continuity_speaker(start, end, exclusive, regular)
        {
            candidates = vec![continued.clone()];
            speaker_id = Some(continued);
            uncertain = false;
            warnings.push("diarization_gap_bridged".to_string());
        }
        if speaker_id.is_none() {
            warnings.push(
                if candidates.is_empty() {
                    "no_speaker_coverage"
                } else {
                    "ambiguous_speakers"
                }
                .to_string(),
            );
        }
        assigned.push(AssignedWord {
            word_index: word.source_word_start,
            word_end: word.source_word_end,
            word: word.word.clone(),
            start,
            end,
            speaker_id,
            uncertain,
            speaker_candidates: candidates,
            alignment_warnings: warnings,
        });
    }

    if assigned.is_empty() {
        return Vec::new();
    }

    let mut groups: Vec<Vec<AssignedWord>> = Vec::new();
    let mut current: Vec<AssignedWord> = Vec::new();
    let mut current_key: Option<GroupKey> = None;

    for word in assigned {
        let key = word_group_key(&word);
        if !current.is_empty() && current_key.as_ref() != Some(&key) {
            groups.push(std::mem::take(&mut current));
        }
        current_key = Some(key);
        current.push(word);
    }
    if !current.is_empty() {
        groups.push(current);
    }

    let mut output: Vec<ReviewSegment> = Vec::with_capacity(groups.len());
    for group in groups {
        let raw_text: String = group
            .iter()
            .map(|w| w.word.as_str())
            .collect::<String>()
            .trim()
            .to_string();
        if raw_text.is_empty() {
            continue;
        }
        let start = group[0].start;
        let end = group[group.len() - 1].end.max(start);
        let warnings: Vec<String> = group
            .iter()
            .flat_map(|w| w.alignment_warnings.iter().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let overlap_speakers = true_overlap_speakers(start, end, regular);
        output.push(ReviewSegment {
            start,
            end,
            raw_text: raw_text.clone(),
            text: raw_text,
            speaker_id: group[0].speaker_id.clone(),
            speaker_override: None,
            uncertain: group[0].uncertain,
            speaker_candidates: group_candidates(&group),
            alignment: "word".to_string(),
            source_segment_index: Some(source_index as i64),
            source_word_start: Some(group[0].word_index as i64),
            source_word_end: Some(group[group.len() - 1].word_end as i64),
            alignment_warnings: warnings,
            overlap_speakers,
            quality_issues: None,
            quality_recovery: None,
            alignment_recovery_text: None,
        });
    }
    output
}

fn attach_quality_meta(row: &mut ReviewSegment, segment: &TranscriptSegment) {
    if let Some(qi) = &segment.quality_issues {
        row.quality_issues = Some(qi.clone());
    }
    if let Some(qr) = &segment.quality_recovery {
        row.quality_recovery = Some(qr.clone());
        if qr
            .get("timing_requires_review")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let mut set: BTreeSet<String> = row.alignment_warnings.iter().cloned().collect();
            set.insert("approximate_recovered_timing".to_string());
            row.alignment_warnings = set.into_iter().collect();
        }
    }
}

pub fn align_speakers(
    transcript_segments: &[TranscriptSegment],
    diarization_segments: &[DiarizationTurn],
    speaker_diarization_segments: &[DiarizationTurn],
) -> Vec<ReviewSegment> {
    let transcript = normalize_segments(transcript_segments);
    let exclusive = valid_diarization_segments(diarization_segments);
    let regular = valid_diarization_segments(speaker_diarization_segments);
    let mut output: Vec<ReviewSegment> = Vec::new();

    for (source_index, segment) in transcript.iter().enumerate() {
        let mut warnings = Vec::new();
        if !segment.words.is_empty() {
            let (lex, w) = lexical_words(&segment.text, &segment.words);
            warnings = w;
            let mut aligned = align_word_segment(source_index, &lex, &exclusive, &regular);
            if !aligned.is_empty() {
                for row in &mut aligned {
                    attach_quality_meta(row, segment);
                }
                output.extend(aligned);
                continue;
            }
        }

        let (speaker_id, uncertain, candidates) =
            assign_interval(segment.start, segment.end, &exclusive);
        let overlap_speakers = true_overlap_speakers(segment.start, segment.end, &regular);
        let text = segment.text.trim().to_string();
        let mut row = ReviewSegment {
            start: segment.start,
            end: segment.end,
            raw_text: text.clone(),
            text,
            speaker_id,
            speaker_override: None,
            uncertain,
            speaker_candidates: candidates,
            alignment: "segment".to_string(),
            source_segment_index: Some(source_index as i64),
            source_word_start: None,
            source_word_end: None,
            alignment_warnings: warnings,
            overlap_speakers,
            quality_issues: None,
            quality_recovery: None,
            alignment_recovery_text: None,
        };
        attach_quality_meta(&mut row, segment);
        output.push(row);
    }

    output
}

/// Deterministic 1-to-1 speaker ID stabilization across diarization reruns.
pub fn build_speaker_id_mapping(
    previous_segments: &[DiarizationTurn],
    new_segments: &[DiarizationTurn],
) -> HashMap<String, String> {
    let previous = valid_diarization_segments(previous_segments);
    let current = valid_diarization_segments(new_segments);
    if current.is_empty() {
        return HashMap::new();
    }
    let new_ids: BTreeSet<String> = current.iter().map(|t| t.speaker_id.clone()).collect();
    if previous.is_empty() {
        return new_ids.into_iter().map(|id| (id.clone(), id)).collect();
    }

    let old_ids: HashSet<String> = previous.iter().map(|t| t.speaker_id.clone()).collect();
    let mut scores: HashMap<(&str, &str), f64> = HashMap::new();
    for new in &current {
        for old in &previous {
            let overlap = (new.end.min(old.end) - new.start.max(old.start)).max(0.0);
            if overlap > 0.0 {
                *scores
                    .entry((new.speaker_id.as_str(), old.speaker_id.as_str()))
                    .or_insert(0.0) += overlap;
            }
        }
    }

    let mut ranked: Vec<(f64, &str, &str)> = scores
        .into_iter()
        .filter(|(_, s)| *s > 0.0)
        .map(|((n, o), s)| (s, n, o))
        .collect();
    ranked.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| a.2.cmp(b.2))
            .then_with(|| a.1.cmp(b.1))
    });

    let mut mapping: HashMap<String, String> = HashMap::new();
    let mut used_old: HashSet<String> = HashSet::new();
    for (_score, new_id, old_id) in ranked {
        if mapping.contains_key(new_id) || used_old.contains(old_id) {
            continue;
        }
        mapping.insert(new_id.to_string(), old_id.to_string());
        used_old.insert(old_id.to_string());
    }

    let mut reserved = old_ids;
    let mut next_number = 0usize;
    for new_id in new_ids {
        if mapping.contains_key(&new_id) {
            continue;
        }
        loop {
            let candidate = format!("SPEAKER_{next_number:02}");
            next_number += 1;
            if !reserved.contains(&candidate) {
                reserved.insert(candidate.clone());
                mapping.insert(new_id, candidate);
                break;
            }
        }
    }

    mapping
}

pub fn remap_speaker_ids(
    segments: &[DiarizationTurn],
    mapping: &HashMap<String, String>,
) -> Vec<DiarizationTurn> {
    segments
        .iter()
        .map(|t| {
            let mut row = t.clone();
            if let Some(mapped) = mapping.get(&row.speaker_id) {
                row.speaker_id = mapped.clone();
            }
            row
        })
        .collect()
}

pub fn stabilize_speaker_ids(
    previous_segments: &[DiarizationTurn],
    new_segments: &[DiarizationTurn],
) -> Vec<DiarizationTurn> {
    let mapping = build_speaker_id_mapping(previous_segments, new_segments);
    remap_speaker_ids(new_segments, &mapping)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ReviewIdentity {
    Word(i64, i64, i64, String),
    Segment(i64, i64, i64, String),
}

fn review_identity(item: &ReviewSegment) -> ReviewIdentity {
    let source_index = item.source_segment_index.unwrap_or(-1);
    let raw = item.raw_text.trim().to_string();
    if item.alignment == "word"
        && source_index >= 0
        && let (Some(ws), Some(we)) = (item.source_word_start, item.source_word_end)
        && ws >= 0
        && we > ws
    {
        return ReviewIdentity::Word(source_index, ws, we, raw);
    }
    let start_ms = (item.start * 1000.0).round() as i64;
    let end_ms = (item.end * 1000.0).round() as i64;
    ReviewIdentity::Segment(source_index, start_ms, end_ms, raw)
}

fn review_ranges_overlap(left: &ReviewSegment, right: &ReviewSegment) -> bool {
    if left.alignment == "word" && right.alignment == "word" {
        return left.source_word_start.unwrap_or(-1) < right.source_word_end.unwrap_or(-1)
            && right.source_word_start.unwrap_or(-1) < left.source_word_end.unwrap_or(-1);
    }
    let start = left.start.max(right.start);
    let end = left.end.min(right.end);
    end >= start
}

/// Carries safe manual text/speaker overrides across a diarization rerun,
/// preserving layout with `manual_layout_preserved` when segmentation splits changed.
pub fn preserve_review_edits(
    previous_review: &[ReviewSegment],
    new_review: &[ReviewSegment],
) -> Vec<ReviewSegment> {
    let mut indexed: HashMap<ReviewIdentity, VecDeque<&ReviewSegment>> = HashMap::new();
    for item in previous_review {
        indexed
            .entry(review_identity(item))
            .or_default()
            .push_back(item);
    }

    let mut previous_sources: HashMap<i64, Vec<&ReviewSegment>> = HashMap::new();
    let mut new_sources: HashMap<i64, Vec<&ReviewSegment>> = HashMap::new();
    for item in previous_review {
        if let Some(src) = item.source_segment_index
            && src >= 0
        {
            previous_sources.entry(src).or_default().push(item);
        }
    }
    for item in new_review {
        if let Some(src) = item.source_segment_index
            && src >= 0
        {
            new_sources.entry(src).or_default().push(item);
        }
    }

    let mut protected: HashMap<i64, Vec<ReviewSegment>> = HashMap::new();
    for (source, previous) in &previous_sources {
        let Some(current) = new_sources.get(source) else {
            continue;
        };
        let edited = previous.iter().any(|row| {
            row.text != row.raw_text
                || row
                    .speaker_override
                    .as_deref()
                    .is_some_and(|s| !s.is_empty())
        });
        let prev_ids: Vec<ReviewIdentity> = previous.iter().map(|r| review_identity(r)).collect();
        let cur_ids: Vec<ReviewIdentity> = current.iter().map(|r| review_identity(r)).collect();

        if edited && prev_ids != cur_ids {
            let mut replacement: Vec<ReviewSegment> = Vec::with_capacity(previous.len());
            for old in previous {
                let mut row = (*old).clone();
                let matches: Vec<&&ReviewSegment> = current
                    .iter()
                    .filter(|new| review_ranges_overlap(old, new))
                    .collect();
                let speakers: BTreeSet<String> = matches
                    .iter()
                    .filter_map(|n| n.speaker_id.clone())
                    .filter(|s| !s.is_empty())
                    .collect();
                let certain = !matches.is_empty()
                    && speakers.len() == 1
                    && matches
                        .iter()
                        .all(|n| n.speaker_id.is_some() && !n.uncertain);
                row.speaker_id = if certain {
                    speakers.iter().next().cloned()
                } else {
                    None
                };
                row.uncertain = !certain;
                row.speaker_candidates = speakers.into_iter().collect();
                let mut warns: BTreeSet<String> = row.alignment_warnings.iter().cloned().collect();
                warns.insert("manual_layout_preserved".to_string());
                row.alignment_warnings = warns.into_iter().collect();
                replacement.push(row);
            }
            if let Some(first) = replacement.first_mut() {
                let recovery_text = current
                    .iter()
                    .map(|r| r.raw_text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                first.alignment_recovery_text = Some(recovery_text);
            }
            protected.insert(*source, replacement);
        }
    }

    let mut output: Vec<ReviewSegment> = Vec::with_capacity(new_review.len());
    let mut emitted: HashSet<i64> = HashSet::new();
    for item in new_review {
        if let Some(src) = item.source_segment_index
            && let Some(rows) = protected.get(&src)
        {
            if emitted.insert(src) {
                output.extend(rows.iter().cloned());
            }
            continue;
        }
        let mut row = item.clone();
        if let Some(bucket) = indexed.get_mut(&review_identity(&row))
            && let Some(prev) = bucket.pop_front()
        {
            row.text = prev.text.clone();
            if let Some(override_id) = prev.speaker_override.as_deref().map(str::trim)
                && override_id.starts_with("SPEAKER_")
            {
                row.speaker_override = Some(override_id.to_string());
            }
        }
        output.push(row);
    }

    output
}

pub fn effective_speaker_id(item: &ReviewSegment) -> Option<&str> {
    if let Some(ov) = item.speaker_override.as_deref().map(str::trim)
        && ov.starts_with("SPEAKER_")
    {
        return Some(ov);
    }
    item.speaker_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub fn speaker_label(speaker_id: Option<&str>, names: &HashMap<String, String>) -> String {
    let Some(id) = speaker_id.filter(|s| !s.is_empty()) else {
        return "Speaker ?".to_string();
    };
    if let Some(custom) = names.get(id).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        return custom.to_string();
    }
    if let Some(tail) = id.rsplit('_').next()
        && let Ok(num) = tail.parse::<usize>()
    {
        return format!("Speaker {}", num + 1);
    }
    id.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::word_timing::WordTiming;

    #[test]
    fn word_timestamps_split_at_speaker_handoff() {
        let transcript = vec![TranscriptSegment {
            start: 0.0,
            end: 2.0,
            text: "Come reagisce? No, è tranquilla.".into(),
            words: vec![
                WordTiming {
                    word: " Come".into(),
                    start: 0.05,
                    end: 0.35,
                    probability: None,
                },
                WordTiming {
                    word: " reagisce?".into(),
                    start: 0.35,
                    end: 0.85,
                    probability: None,
                },
                WordTiming {
                    word: " No,".into(),
                    start: 1.05,
                    end: 1.25,
                    probability: None,
                },
                WordTiming {
                    word: " è".into(),
                    start: 1.25,
                    end: 1.38,
                    probability: None,
                },
                WordTiming {
                    word: " tranquilla.".into(),
                    start: 1.38,
                    end: 1.9,
                    probability: None,
                },
            ],
            quality_issues: None,
            quality_recovery: None,
        }];
        let exclusive = vec![
            DiarizationTurn {
                start: 0.0,
                end: 0.95,
                speaker_id: "SPEAKER_00".into(),
            },
            DiarizationTurn {
                start: 0.95,
                end: 2.0,
                speaker_id: "SPEAKER_01".into(),
            },
        ];
        let review = align_speakers(&transcript, &exclusive, &[]);
        assert_eq!(review.len(), 2);
        assert_eq!(review[0].speaker_id.as_deref(), Some("SPEAKER_00"));
        assert_eq!(review[0].raw_text, "Come reagisce?");
        assert_eq!(review[0].source_word_start, Some(0));
        assert_eq!(review[0].source_word_end, Some(2));
        assert_eq!(review[1].speaker_id.as_deref(), Some("SPEAKER_01"));
        assert_eq!(review[1].raw_text, "No, è tranquilla.");
        assert_eq!(review[1].source_word_start, Some(2));
        assert_eq!(review[1].source_word_end, Some(5));
    }

    #[test]
    fn regular_diarization_marks_only_true_overlap() {
        let transcript = vec![TranscriptSegment {
            start: 0.0,
            end: 2.0,
            text: "Frase".into(),
            words: vec![WordTiming {
                word: " Frase".into(),
                start: 0.2,
                end: 1.8,
                probability: None,
            }],
            quality_issues: None,
            quality_recovery: None,
        }];
        let exclusive = vec![DiarizationTurn {
            start: 0.0,
            end: 2.0,
            speaker_id: "SPEAKER_00".into(),
        }];
        let overlapping = vec![
            DiarizationTurn {
                start: 0.0,
                end: 1.2,
                speaker_id: "SPEAKER_00".into(),
            },
            DiarizationTurn {
                start: 0.8,
                end: 2.0,
                speaker_id: "SPEAKER_01".into(),
            },
        ];
        let sequential = vec![
            DiarizationTurn {
                start: 0.0,
                end: 1.0,
                speaker_id: "SPEAKER_00".into(),
            },
            DiarizationTurn {
                start: 1.0,
                end: 2.0,
                speaker_id: "SPEAKER_01".into(),
            },
        ];
        let r1 = align_speakers(&transcript, &exclusive, &overlapping);
        let r2 = align_speakers(&transcript, &exclusive, &sequential);
        assert_eq!(r1[0].overlap_speakers, vec!["SPEAKER_00", "SPEAKER_01"]);
        assert!(r2[0].overlap_speakers.is_empty());
    }

    #[test]
    fn continuity_bridges_small_uncontradicted_gap_only() {
        let transcript = vec![TranscriptSegment {
            start: 0.0,
            end: 2.0,
            text: "uno due tre".into(),
            words: vec![
                WordTiming {
                    word: " uno".into(),
                    start: 0.1,
                    end: 0.4,
                    probability: None,
                },
                WordTiming {
                    word: " due".into(),
                    start: 0.6,
                    end: 0.8,
                    probability: None,
                },
                WordTiming {
                    word: " tre".into(),
                    start: 1.1,
                    end: 1.5,
                    probability: None,
                },
            ],
            quality_issues: None,
            quality_recovery: None,
        }];
        let exclusive = vec![
            DiarizationTurn {
                start: 0.0,
                end: 0.5,
                speaker_id: "SPEAKER_00".into(),
            },
            DiarizationTurn {
                start: 1.0,
                end: 2.0,
                speaker_id: "SPEAKER_00".into(),
            },
        ];
        let bridged = align_speakers(&transcript, &exclusive, &[]);
        assert_eq!(bridged.len(), 1);
        assert_eq!(bridged[0].speaker_id.as_deref(), Some("SPEAKER_00"));
        assert!(
            bridged[0]
                .alignment_warnings
                .contains(&"diarization_gap_bridged".to_string())
        );

        // Competing voice in regular timeline blocks bridging
        let regular = vec![DiarizationTurn {
            start: 0.55,
            end: 0.9,
            speaker_id: "SPEAKER_01".into(),
        }];
        let blocked = align_speakers(&transcript, &exclusive, &regular);
        assert!(blocked.len() > 1);
    }

    #[test]
    fn speaker_id_stabilization_and_edit_preservation() {
        let prev_diar = vec![
            DiarizationTurn {
                start: 0.0,
                end: 5.0,
                speaker_id: "SPEAKER_00".into(),
            },
            DiarizationTurn {
                start: 5.0,
                end: 10.0,
                speaker_id: "SPEAKER_01".into(),
            },
        ];
        let new_diar = vec![
            DiarizationTurn {
                start: 0.0,
                end: 5.0,
                speaker_id: "SPEAKER_01".into(),
            },
            DiarizationTurn {
                start: 5.0,
                end: 10.0,
                speaker_id: "SPEAKER_00".into(),
            },
        ];
        let stabilized = stabilize_speaker_ids(&prev_diar, &new_diar);
        assert_eq!(stabilized[0].speaker_id, "SPEAKER_00");
        assert_eq!(stabilized[1].speaker_id, "SPEAKER_01");

        let previous = vec![ReviewSegment {
            start: 0.0,
            end: 0.9,
            raw_text: "Come reagisce?".into(),
            text: "Come reagisce lei?".into(),
            speaker_id: None,
            speaker_override: Some("SPEAKER_00".into()),
            uncertain: true,
            speaker_candidates: vec!["SPEAKER_00".into()],
            alignment: "word".into(),
            source_segment_index: Some(3),
            source_word_start: Some(0),
            source_word_end: Some(2),
            alignment_warnings: vec![],
            overlap_speakers: vec![],
            quality_issues: None,
            quality_recovery: None,
            alignment_recovery_text: None,
        }];
        let rerun = vec![ReviewSegment {
            start: 0.01,
            end: 0.91,
            raw_text: "Come reagisce?".into(),
            text: "Come reagisce?".into(),
            speaker_id: Some("SPEAKER_01".into()),
            speaker_override: None,
            uncertain: false,
            speaker_candidates: vec!["SPEAKER_01".into()],
            alignment: "word".into(),
            source_segment_index: Some(3),
            source_word_start: Some(0),
            source_word_end: Some(2),
            alignment_warnings: vec![],
            overlap_speakers: vec![],
            quality_issues: None,
            quality_recovery: None,
            alignment_recovery_text: None,
        }];
        let preserved = preserve_review_edits(&previous, &rerun);
        assert_eq!(preserved[0].text, "Come reagisce lei?");
        assert_eq!(preserved[0].speaker_id.as_deref(), Some("SPEAKER_01"));
        assert_eq!(effective_speaker_id(&preserved[0]), Some("SPEAKER_00"));
    }
}
