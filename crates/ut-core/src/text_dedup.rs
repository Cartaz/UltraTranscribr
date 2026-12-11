//! Conservative transcript text deduplication matching `core/text_dedup.py`.

const PUNCT: &[char] = &[
    '.', ',', ';', ':', '!', '?', '-', '\'', '"', '(', ')', '[', ']', '{', '}',
];

const KNOWN_HALLUCINATIONS: &[&[&str]] = &[
    &["grazie", "a", "tutti"],
    &["grazie", "mille"],
    &["ciao", "ciao"],
    &["arrivederci"],
    &["thank", "you", "for", "watching"],
    &["thanks", "for", "watching"],
    &["subscribe", "to", "my", "channel"],
    &["please", "subscribe"],
    &["like", "and", "subscribe"],
    &["thanks", "for", "listening"],
    &["see", "you", "next", "time"],
    &["merci", "beaucoup"],
    &["au", "revoir"],
    &["gracias", "a", "todos"],
    &["muchas", "gracias"],
    &["vielen", "dank"],
    &["auf", "wiedersehen"],
    &["muito", "obrigado"],
];

fn norm_words<'a>(words: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    words
        .into_iter()
        .filter_map(|w| {
            let trimmed = w.trim_matches(PUNCT).to_lowercase();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        })
        .collect()
}

/// Removes known hallucination phrases only when repeated >= 2 times consecutively.
pub fn strip_hallucinations(text: &str) -> String {
    if text.trim().is_empty() {
        return text.to_string();
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    let norm = norm_words(words.iter().copied());
    for pattern in KNOWN_HALLUCINATIONS {
        let n = pattern.len();
        if n == 0 || norm.len() < 2 * n {
            continue;
        }
        if norm.len().is_multiple_of(n)
            && norm.len() / n >= 2
            && norm.chunks_exact(n).all(|chunk| {
                chunk
                    .iter()
                    .zip(pattern.iter())
                    .all(|(a, b)| a.as_str() == *b)
            })
        {
            return String::new();
        }
        let mut repeats = 0usize;
        let mut pos = norm.len();
        while pos >= n
            && norm[pos - n..pos]
                .iter()
                .zip(pattern.iter())
                .all(|(a, b)| a.as_str() == *b)
        {
            repeats += 1;
            pos -= n;
        }
        if repeats >= 2 && pos > 0 {
            let prefix = words[..pos.min(words.len())].join(" ");
            return prefix
                .trim_end_matches(|c: char| PUNCT.contains(&c) || c == ' ')
                .to_string();
        }
    }
    text.to_string()
}

/// Removes consecutive phrase loops; preserves refrains when `preserve_repetitions == true`.
pub fn deduplicate_text(text: &str, preserve_repetitions: bool) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if preserve_repetitions {
        return trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    }

    let cleaned = strip_hallucinations(trimmed);
    if cleaned.is_empty() {
        return String::new();
    }
    let mut result: Vec<String> = cleaned.split_whitespace().map(str::to_string).collect();
    if result.len() < 6 {
        return cleaned;
    }

    for _ in 0..3 {
        let mut changed = false;
        let max_len = (result.len() / 2).min(20);
        for phrase_len in (4..=max_len).rev() {
            let mut i = 0;
            while i + 2 * phrase_len <= result.len() {
                let a = norm_words(result[i..i + phrase_len].iter().map(String::as_str));
                let b = norm_words(
                    result[i + phrase_len..i + 2 * phrase_len]
                        .iter()
                        .map(String::as_str),
                );
                if !a.is_empty() && a == b {
                    result.drain(i + phrase_len..i + 2 * phrase_len);
                    changed = true;
                } else {
                    i += 1;
                }
            }
        }
        if !changed {
            break;
        }
    }
    result.join(" ")
}

/// Removes a prefix of `current` that matches the tail of `previous` (2..=max_words).
pub fn remove_chunk_overlap(previous: &str, current: &str, max_words: usize) -> String {
    if previous.trim().is_empty() || current.trim().is_empty() {
        return current.trim().to_string();
    }
    let prev: Vec<&str> = previous.split_whitespace().collect();
    let cur: Vec<&str> = current.split_whitespace().collect();
    let max_check = max_words.min(prev.len()).min(cur.len());
    for n in (2..=max_check).rev() {
        let tail = norm_words(prev[prev.len() - n..].iter().copied());
        let head = norm_words(cur[..n].iter().copied());
        if tail == head {
            return cur[n..].join(" ").trim().to_string();
        }
    }
    current.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_polite_phrase_is_preserved() {
        assert_eq!(strip_hallucinations("Grazie mille."), "Grazie mille.");
        assert_eq!(
            deduplicate_text("Thank you for watching.", false),
            "Thank you for watching."
        );
    }

    #[test]
    fn repeated_hallucination_is_stripped() {
        assert_eq!(strip_hallucinations("Grazie a tutti. Grazie a tutti."), "");
        assert_eq!(
            strip_hallucinations("Parlato reale. Grazie mille. Grazie mille."),
            "Parlato reale"
        );
    }

    #[test]
    fn consecutive_phrase_loop_is_collapsed_unless_music_mode() {
        let input = "questa frase si ripete questa frase si ripete ancora";
        assert_eq!(
            deduplicate_text(input, false),
            "questa frase si ripete ancora"
        );
        assert_eq!(deduplicate_text(input, true), input);
    }

    #[test]
    fn removes_chunk_overlap_only_for_two_or_more_words() {
        assert_eq!(
            remove_chunk_overlap("ciao mondo come va", "come va oggi bene", 40),
            "oggi bene"
        );
        assert_eq!(
            remove_chunk_overlap("ciao mondo", "mondo nuovo", 40),
            "mondo nuovo"
        );
    }
}
