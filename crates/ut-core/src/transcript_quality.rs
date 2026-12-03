//! Bounded, non-destructive transcript quality audit matching `core/transcript_quality.py`.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::word_timing::segment_interval_json;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QualityIssue {
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_start: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_end: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeats: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovered: Option<bool>,
}

impl QualityIssue {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({ "reason": self.reason }))
    }
}

fn extract_words_with_apostrophe(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let chars: Vec<char> = lower.chars().collect();
    let mut words = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_alphanumeric() || chars[i] == '_' {
            let start = i;
            i += 1;
            while i < chars.len() {
                if chars[i].is_alphanumeric() || chars[i] == '_' {
                    i += 1;
                } else if (chars[i] == '\'' || chars[i] == '’')
                    && i + 1 < chars.len()
                    && (chars[i + 1].is_alphanumeric() || chars[i + 1] == '_')
                {
                    i += 2;
                } else {
                    break;
                }
            }
            words.push(chars[start..i].iter().collect());
        } else {
            i += 1;
        }
    }
    words
}

fn extract_alnum_words(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut words = Vec::new();
    let mut current = String::new();
    for ch in lower.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            current.push(ch);
        } else if !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn compact_no_ws(text: &str) -> String {
    text.split_whitespace().collect()
}

/// Evaluates `segment_text_mismatch`, `repetition_loop`, `word_text_mismatch`,
/// and `uncovered_audio` (>= 2.0 s at RMS > 0.005 on 16 kHz PCM16 LE).
pub fn quality_issues(text: &str, raw_segments: &[Value], pcm16: &[u8]) -> Vec<QualityIssue> {
    let segments: Vec<&Value> = raw_segments.iter().filter(|s| s.is_object()).collect();
    let mut words = extract_words_with_apostrophe(text);
    if words.is_empty() {
        let joined: String = segments
            .iter()
            .filter_map(|s| s.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(" ");
        words = extract_alnum_words(&joined);
    }

    let mut issues: Vec<QualityIssue> = Vec::new();
    let intervals: Vec<(f64, f64)> = segments
        .iter()
        .filter_map(|s| segment_interval_json(s))
        .collect();

    if !segments.is_empty() {
        let seg_compact: String = segments
            .iter()
            .map(|s| compact_no_ws(s.get("text").and_then(Value::as_str).unwrap_or("")))
            .collect();
        if compact_no_ws(text) != seg_compact {
            issues.push(QualityIssue {
                reason: "segment_text_mismatch".to_string(),
                start: None,
                end: None,
                word_start: None,
                word_end: None,
                repeats: None,
                recovered: None,
            });
        }
    }

    let max_size = (words.len() / 3).min(8);
    'outer: for size in 1..=max_size {
        if words.len() < size * 3 {
            continue;
        }
        for start in 0..=(words.len() - size * 3) {
            let phrase = &words[start..start + size];
            let mut end = start + size;
            while end + size <= words.len() && &words[end..end + size] == phrase {
                end += size;
            }
            let repeats = (end - start) / size;
            if (size == 1 && repeats >= 8) || (size > 1 && repeats >= 3 && end - start >= 12) {
                issues.push(QualityIssue {
                    reason: "repetition_loop".to_string(),
                    start: None,
                    end: None,
                    word_start: Some(start),
                    word_end: Some(end),
                    repeats: Some(repeats),
                    recovered: None,
                });
                break 'outer;
            }
        }
    }

    for segment in &segments {
        if let Some(pieces) = segment.get("words").and_then(Value::as_array)
            && !pieces.is_empty()
        {
            let words_compact: String = pieces
                .iter()
                .filter_map(Value::as_object)
                .map(|w| compact_no_ws(w.get("word").and_then(Value::as_str).unwrap_or("")))
                .collect();
            let seg_text = compact_no_ws(segment.get("text").and_then(Value::as_str).unwrap_or(""));
            if words_compact != seg_text {
                let (s, e) = segment_interval_json(segment).unwrap_or((0.0, 0.0));
                issues.push(QualityIssue {
                    reason: "word_text_mismatch".to_string(),
                    start: Some(s),
                    end: Some(e),
                    word_start: None,
                    word_end: None,
                    repeats: None,
                    recovered: None,
                });
                break;
            }
        }
    }

    if pcm16.len() >= 2 {
        let total_samples = pcm16.len() / 2;
        let frame_size = 8000usize; // 0.5 s at 16 kHz
        let total_duration = total_samples as f64 / 16_000.0;
        let mut active_run: Option<f64> = None;

        let mut index = 0usize;
        while index < total_samples {
            let count = frame_size.min(total_samples - index);
            let start = index as f64 / 16_000.0;
            let end = (index + count) as f64 / 16_000.0;

            let mut sum_sq = 0.0f64;
            for k in 0..count {
                let byte_pos = (index + k) * 2;
                let sample =
                    i16::from_le_bytes([pcm16[byte_pos], pcm16[byte_pos + 1]]) as f64 / 32768.0;
                sum_sq += sample * sample;
            }
            let rms = (sum_sq / count as f64).sqrt();
            let active = count > 0 && rms > 0.005;
            let mid = (start + end) * 0.5;
            let covered = intervals.iter().any(|&(lo, hi)| lo <= mid && mid < hi);
            let uncovered = active && !covered && (!segments.is_empty() || text.trim().is_empty());

            if uncovered && active_run.is_none() {
                active_run = Some(start);
            }
            if let Some(run_start) = active_run
                && (!uncovered || (end - total_duration).abs() < 1e-9)
            {
                let until = if !uncovered { start } else { end };
                if until - run_start >= 2.0 {
                    issues.push(QualityIssue {
                        reason: "uncovered_audio".to_string(),
                        start: Some(run_start),
                        end: Some(until),
                        word_start: None,
                        word_end: None,
                        repeats: None,
                        recovered: None,
                    });
                }
                active_run = None;
            }
            index += frame_size;
        }
    }

    issues
}

/// Decides whether the short-window recovery pass replaces the original chunk: it must be complete,
/// have strictly fewer issues and not lose more than half a second of covered speech.
pub fn should_accept_recovery(
    original: &[QualityIssue],
    recovered: &[QualityIssue],
    recovered_text: &str,
    recovery_complete: bool,
) -> bool {
    let uncovered = |issues: &[QualityIssue]| -> f64 {
        issues
            .iter()
            .filter(|i| i.reason == "uncovered_audio")
            .map(|i| i.end.unwrap_or(0.0) - i.start.unwrap_or(0.0))
            .sum()
    };
    recovery_complete
        && !recovered_text.trim().is_empty()
        && recovered.len() < original.len()
        && uncovered(recovered) <= uncovered(original) + 0.5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_repetitions_and_silence_are_clean() {
        let text = "no no no no no, va bene";
        let segs = vec![json!({"start": 0.0, "end": 1.0, "text": text})];
        let silence = vec![0u8; 32_000];
        assert!(quality_issues(text, &segs, &silence).is_empty());
        assert!(quality_issues("", &[], &silence).is_empty());
    }

    #[test]
    fn detects_single_token_and_phrase_loops() {
        let single = "di ".repeat(122);
        let segs1 = vec![json!({"start": 0.0, "end": 1.0, "text": single})];
        assert!(
            quality_issues(&single, &segs1, &[])
                .iter()
                .any(|i| i.reason == "repetition_loop")
        );

        let phrase = "una frase in loop ".repeat(4);
        let segs2 = vec![json!({"start": 0.0, "end": 1.0, "text": phrase})];
        assert!(
            quality_issues(&phrase, &segs2, &[])
                .iter()
                .any(|i| i.reason == "repetition_loop")
        );
    }

    #[test]
    fn detects_energetic_uncovered_audio_and_understands_t0_offsets() {
        let mut pcm = Vec::with_capacity(48_000 * 2);
        for _ in 0..48_000 {
            pcm.extend_from_slice(&1200i16.to_le_bytes());
        }
        let issues = quality_issues("", &[], &pcm);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].reason, "uncovered_audio");
        assert_eq!(issues[0].start, Some(0.0));
        assert_eq!(issues[0].end, Some(3.0));

        let t0_segs = vec![json!({"text": "parlato", "t0": 0, "t1": 300})];
        assert!(quality_issues("parlato", &t0_segs, &pcm).is_empty());
        let off_segs = vec![json!({"text": "parlato", "offsets": {"from": 0, "to": 3000}})];
        assert!(quality_issues("parlato", &off_segs, &pcm).is_empty());
    }

    #[test]
    fn tolerates_malformed_records() {
        let segs = vec![Value::Null, json!({"text": "ciao", "words": [null]})];
        let issues = quality_issues("ciao", &segs, &[]);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].reason, "word_text_mismatch");
    }
}
