//! Token-to-lexical-word timing reconciliation matching `core/word_timing.py`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WordTiming {
    pub word: String,
    pub start: f64,
    pub end: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probability: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LexicalWord {
    pub word: String,
    pub start: f64,
    pub end: f64,
    pub source_word_start: usize,
    pub source_word_end: usize,
    pub probability: Option<f64>,
}

/// Decodes timing formats produced by the transcription server and older adapters:
/// `start`/`end` (seconds), `t0`/`t1` (centiseconds), or `offsets.from`/`offsets.to` (ms).
pub fn segment_interval_json(raw: &Value) -> Option<(f64, f64)> {
    let obj = raw.as_object()?;
    let (start, end) = if obj.contains_key("start") || obj.contains_key("end") {
        let s = json_as_f64(obj.get("start")).unwrap_or(0.0);
        let e = obj
            .get("end")
            .and_then(|v| json_as_f64(Some(v)))
            .unwrap_or(s);
        (s, e)
    } else if obj.contains_key("t0") || obj.contains_key("t1") {
        let s = json_as_f64(obj.get("t0")).unwrap_or(0.0) * 0.01;
        let e = obj
            .get("t1")
            .and_then(|v| json_as_f64(Some(v)))
            .map(|v| v * 0.01)
            .unwrap_or(s);
        (s, e)
    } else {
        let offsets = obj.get("offsets").and_then(Value::as_object)?;
        let s = json_as_f64(offsets.get("from")).unwrap_or(0.0) / 1000.0;
        let e = offsets
            .get("to")
            .and_then(|v| json_as_f64(Some(v)))
            .map(|v| v / 1000.0)
            .unwrap_or(s);
        (s, e)
    };
    if !start.is_finite() || !end.is_finite() {
        return None;
    }
    let s = start.max(0.0);
    let e = end.max(s).max(0.0);
    Some((s, e))
}

fn json_as_f64(val: Option<&Value>) -> Option<f64> {
    let v = val?;
    if let Some(f) = v.as_f64() {
        Some(f)
    } else if let Some(s) = v.as_str() {
        s.parse::<f64>().ok()
    } else {
        None
    }
}

/// Reassembles BPE subword tokens into whole lexical words preserving original whitespace
/// and source token span indices. Returns `(words, warnings)` matching `core/word_timing.py`.
pub fn lexical_words(text: &str, pieces: &[WordTiming]) -> (Vec<LexicalWord>, Vec<String>) {
    struct Span {
        lo: usize,
        hi: usize,
        start: f64,
        end: f64,
        index: usize,
        probability: Option<f64>,
    }

    let mut spans: Vec<Span> = Vec::with_capacity(pieces.len());
    let mut compact = String::new();

    for (index, piece) in pieces.iter().enumerate() {
        let chars: String = piece.word.split_whitespace().collect();
        if chars.is_empty() {
            continue;
        }
        if !piece.start.is_finite() || !piece.end.is_finite() || piece.end < piece.start {
            return (Vec::new(), vec!["invalid_word_timing".to_string()]);
        }
        let char_len = chars.chars().count();
        let lo = compact.chars().count();
        compact.push_str(&chars);
        spans.push(Span {
            lo,
            hi: lo + char_len,
            start: piece.start,
            end: piece.end,
            index,
            probability: piece.probability.filter(|p| p.is_finite()),
        });
    }

    let expected_compact: String = text.split_whitespace().collect();
    if compact != expected_compact {
        return (Vec::new(), vec!["word_text_mismatch".to_string()]);
    }
    if spans.is_empty() {
        return (Vec::new(), vec!["missing_word_timing".to_string()]);
    }

    let mut output: Vec<LexicalWord> = Vec::new();
    let mut cursor_chars = 0usize;
    let mut previous_byte_end = 0usize;

    let mut idx = 0usize;
    let bytes = text.as_bytes();
    while idx < bytes.len() {
        // Skip whitespace
        while idx < bytes.len() {
            let ch = text[idx..].chars().next().unwrap();
            if ch.is_whitespace() {
                idx += ch.len_utf8();
            } else {
                break;
            }
        }
        if idx >= bytes.len() {
            break;
        }
        let word_start = idx;
        while idx < bytes.len() {
            let ch = text[idx..].chars().next().unwrap();
            if !ch.is_whitespace() {
                idx += ch.len_utf8();
            } else {
                break;
            }
        }
        let word_end = idx;
        let word_char_len = text[word_start..word_end].chars().count();
        let next_cursor = cursor_chars + word_char_len;

        let parts: Vec<&Span> = spans
            .iter()
            .filter(|p| p.lo < next_cursor && p.hi > cursor_chars)
            .collect();

        if parts.is_empty() || parts[0].lo < cursor_chars || parts[parts.len() - 1].hi > next_cursor
        {
            return (Vec::new(), vec!["coarse_word_timing".to_string()]);
        }

        let start = parts.iter().map(|p| p.start).fold(f64::INFINITY, f64::min);
        let end = parts
            .iter()
            .map(|p| p.end)
            .fold(f64::NEG_INFINITY, f64::max);
        let probability =
            parts
                .iter()
                .filter_map(|p| p.probability)
                .fold(None, |acc: Option<f64>, p| {
                    Some(match acc {
                        Some(prev) => prev.min(p),
                        None => p,
                    })
                });

        output.push(LexicalWord {
            word: text[previous_byte_end..word_end].to_string(),
            start,
            end,
            source_word_start: parts[0].index,
            source_word_end: parts[parts.len() - 1].index + 1,
            probability,
        });

        previous_byte_end = word_end;
        cursor_chars = next_cursor;
    }

    if output.iter().any(|w| w.end <= w.start) {
        return (Vec::new(), vec!["degenerate_word_timing".to_string()]);
    }
    if output.windows(2).any(|w| w[1].start < w[0].start) {
        return (Vec::new(), vec!["nonmonotonic_word_timing".to_string()]);
    }

    (output, Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reassembles_bpe_subwords_into_whole_lexical_word() {
        let pieces = vec![
            WordTiming {
                word: " una".into(),
                start: 0.0,
                end: 0.5,
                probability: Some(0.9),
            },
            WordTiming {
                word: " par".into(),
                start: 0.5,
                end: 1.0,
                probability: Some(0.8),
            },
            WordTiming {
                word: "ola".into(),
                start: 1.0,
                end: 1.5,
                probability: Some(0.7),
            },
        ];
        let (words, warnings) = lexical_words("una parola", &pieces);
        assert!(warnings.is_empty());
        assert_eq!(words.len(), 2);
        assert_eq!(words[0].word, "una");
        assert_eq!(words[0].source_word_start, 0);
        assert_eq!(words[0].source_word_end, 1);
        assert_eq!(words[1].word, " parola");
        assert_eq!(words[1].start, 0.5);
        assert_eq!(words[1].end, 1.5);
        assert_eq!(words[1].source_word_start, 1);
        assert_eq!(words[1].source_word_end, 3);
        assert_eq!(words[1].probability, Some(0.7));
    }

    #[test]
    fn rejects_coarse_word_spanning_two_words() {
        let pieces = vec![WordTiming {
            word: "unaparola".into(),
            start: 0.0,
            end: 1.0,
            probability: None,
        }];
        let (words, warnings) = lexical_words("una parola", &pieces);
        assert!(words.is_empty());
        assert_eq!(warnings, vec!["coarse_word_timing"]);
    }
}
