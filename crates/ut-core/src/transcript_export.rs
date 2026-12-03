//! Timestamp-preserving transcript segment normalization and TXT/SRT export
//! matching `core/transcript_export.py`.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::word_timing::{WordTiming, lexical_words};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptSegment {
    pub start: f64,
    pub end: f64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<WordTiming>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_issues: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_recovery: Option<Value>,
}

pub fn format_srt_timestamp(seconds: f64) -> String {
    let total_ms = if seconds.is_finite() {
        (seconds * 1000.0).round().max(0.0) as u64
    } else {
        0
    };
    let hours = total_ms / 3_600_000;
    let rem = total_ms % 3_600_000;
    let minutes = rem / 60_000;
    let rem = rem % 60_000;
    let secs = rem / 1000;
    let millis = rem % 1000;
    format!("{hours:02}:{minutes:02}:{secs:02},{millis:03}")
}

pub fn normalize_words(
    words: &[WordTiming],
    segment_start: f64,
    segment_end: f64,
) -> Vec<WordTiming> {
    let mut result: Vec<WordTiming> = Vec::with_capacity(words.len());
    for raw in words {
        if raw.word.trim().is_empty() {
            continue;
        }
        if !raw.start.is_finite() || !raw.end.is_finite() {
            continue;
        }
        let start = raw.start.max(segment_start);
        let end = raw.end.max(start).min(segment_end);
        if start > segment_end || end < segment_start {
            continue;
        }
        result.push(WordTiming {
            word: raw.word.clone(),
            start,
            end: end.max(start),
            probability: raw.probability.filter(|p| p.is_finite()),
        });
    }
    // Stable sort by start only: equal timestamps carry lexical order.
    result.sort_by(|a, b| a.start.total_cmp(&b.start));
    result
}

pub fn normalize_segments(segments: &[TranscriptSegment]) -> Vec<TranscriptSegment> {
    let mut result: Vec<TranscriptSegment> = Vec::with_capacity(segments.len());
    let mut seen: HashSet<(i64, i64, String)> = HashSet::new();

    for raw in segments {
        let text = raw.text.trim();
        if text.is_empty() {
            continue;
        }
        if !raw.start.is_finite() || !raw.end.is_finite() {
            continue;
        }
        let start = raw.start.max(0.0);
        let end = raw.end.max(start);
        let key = (
            (start * 1000.0).round() as i64,
            (end * 1000.0).round() as i64,
            text.to_string(),
        );
        if end > start && seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        let words = normalize_words(&raw.words, start, end);
        result.push(TranscriptSegment {
            start,
            end,
            text: text.to_string(),
            words,
            quality_issues: raw.quality_issues.clone(),
            quality_recovery: raw.quality_recovery.clone(),
        });
    }
    result.sort_by(|a, b| a.start.total_cmp(&b.start));
    result
}

const CUTOFF_EPSILON_S: f64 = 0.001;

/// Globalizes chunk-local timestamps and trims overlap prefix strictly at whole-word
/// boundaries (never splitting inside a BPE subword), matching
/// `FileTranscriberThread._normalize_chunk_segments`.
pub fn normalize_chunk_segments(
    raw_segments: &[TranscriptSegment],
    chunk_offset_s: f64,
    committed_before_s: f64,
) -> Vec<TranscriptSegment> {
    let mut out: Vec<TranscriptSegment> = Vec::new();
    for raw in raw_segments {
        let text = raw.text.trim();
        if text.is_empty() || !raw.start.is_finite() || !raw.end.is_finite() {
            continue;
        }
        let mut start = (raw.start.max(0.0) + chunk_offset_s).max(0.0);
        let end = (raw.end.max(raw.start) + chunk_offset_s).max(start);
        if end <= committed_before_s + CUTOFF_EPSILON_S && committed_before_s > 0.0 {
            continue;
        }
        let mut final_text = text.to_string();
        let mut final_words: Vec<WordTiming> = Vec::new();

        if !raw.words.is_empty() {
            let shifted: Vec<WordTiming> = raw
                .words
                .iter()
                .map(|w| WordTiming {
                    word: w.word.clone(),
                    start: (w.start + chunk_offset_s).max(0.0),
                    end: (w.end.max(w.start) + chunk_offset_s).max(0.0),
                    probability: w.probability,
                })
                .collect();

            if committed_before_s > 0.0 && start < committed_before_s {
                let (lex, _warnings) = lexical_words(text, &shifted);
                if !lex.is_empty() {
                    let kept: Vec<_> = lex
                        .into_iter()
                        .filter(|w| w.end > committed_before_s + CUTOFF_EPSILON_S)
                        .collect();
                    if kept.is_empty() {
                        continue;
                    }
                    final_text = kept
                        .iter()
                        .map(|w| w.word.as_str())
                        .collect::<String>()
                        .trim()
                        .to_string();
                    start = start.max(committed_before_s);
                    final_words = kept
                        .into_iter()
                        .map(|w| WordTiming {
                            word: w.word,
                            start: w.start.max(start),
                            end: w.end.max(w.start.max(start)),
                            probability: w.probability,
                        })
                        .collect();
                } else {
                    start = start.max(committed_before_s);
                    final_words = shifted
                        .into_iter()
                        .filter(|w| w.end > committed_before_s + CUTOFF_EPSILON_S)
                        .collect();
                }
            } else {
                final_words = shifted;
            }
        } else if committed_before_s > 0.0 && start < committed_before_s {
            start = committed_before_s;
        }

        if final_text.is_empty() {
            continue;
        }
        out.push(TranscriptSegment {
            start,
            end: end.max(start),
            text: final_text,
            words: final_words,
            quality_issues: raw
                .quality_issues
                .as_ref()
                .map(|issues| shift_issues(issues, chunk_offset_s)),
            quality_recovery: raw.quality_recovery.clone(),
        });
    }
    normalize_segments(&out)
}

fn shift_issues(issues: &Value, offset_s: f64) -> Value {
    let mut shifted = issues.clone();
    for issue in shifted.as_array_mut().into_iter().flatten() {
        for key in ["start", "end"] {
            if let Some(value) = issue.get_mut(key)
                && let Some(seconds) = value.as_f64()
            {
                *value = Value::from(seconds + offset_s);
            }
        }
    }
    shifted
}

pub fn render_srt(segments: &[TranscriptSegment]) -> String {
    let normalized = normalize_segments(segments);
    if normalized.is_empty() {
        return String::new();
    }
    let blocks: Vec<String> = normalized
        .iter()
        .enumerate()
        .map(|(i, seg)| {
            format!(
                "{}\n{} --> {}\n{}",
                i + 1,
                format_srt_timestamp(seg.start),
                format_srt_timestamp(seg.end),
                seg.text
            )
        })
        .collect();
    format!("{}\n", blocks.join("\n\n"))
}

pub fn render_export(
    text: &str,
    segments: &[TranscriptSegment],
    format_name: &str,
) -> Result<String, String> {
    let fmt = format_name.trim().to_ascii_lowercase();
    let fmt = fmt.trim_start_matches('.');
    match fmt {
        "txt" => {
            if text.is_empty() {
                Ok(String::new())
            } else if text.ends_with('\n') {
                Ok(text.to_string())
            } else {
                Ok(format!("{text}\n"))
            }
        }
        "srt" => {
            let normalized = normalize_segments(segments);
            if normalized.is_empty() {
                return Err("La sessione non contiene segmenti temporizzati".to_string());
            }
            Ok(render_srt(&normalized))
        }
        _ => Err(format!("formato export non supportato: {format_name}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_is_trimmed_at_whole_word_boundary_not_inside_subword() {
        let raw = vec![TranscriptSegment {
            start: 0.0,
            end: 2.0,
            text: "una parola".into(),
            words: vec![
                WordTiming {
                    word: " una".into(),
                    start: 0.0,
                    end: 0.5,
                    probability: None,
                },
                WordTiming {
                    word: " par".into(),
                    start: 0.5,
                    end: 1.0,
                    probability: None,
                },
                WordTiming {
                    word: "ola".into(),
                    start: 1.0,
                    end: 2.0,
                    probability: None,
                },
            ],
            quality_issues: None,
            quality_recovery: None,
        }];
        let segs = normalize_chunk_segments(&raw, 10.0, 11.0);
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].text, "parola");
        assert_eq!(segs[0].words[0].word.trim(), "parola");
    }

    #[test]
    fn renders_srt_and_txt() {
        let segs = vec![TranscriptSegment {
            start: 1.25,
            end: 3.5,
            text: "Ciao mondo".into(),
            words: vec![],
            quality_issues: None,
            quality_recovery: None,
        }];
        let srt = render_export("Ciao mondo", &segs, "srt").unwrap();
        assert_eq!(srt, "1\n00:00:01,250 --> 00:00:03,500\nCiao mondo\n");
        let txt = render_export("Ciao mondo", &segs, "txt").unwrap();
        assert_eq!(txt, "Ciao mondo\n");
    }
}
