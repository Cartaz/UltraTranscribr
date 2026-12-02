//! Deterministic transcript post-processing profiles matching `core/transcript_postprocess.py`.

pub const PROFILES: &[(&str, &str)] = &[
    ("clean", "Pulizia spazi"),
    ("paragraphs", "Paragrafi leggibili"),
];

pub fn process_text(text: &str, profile: &str) -> Result<String, String> {
    let key = profile.trim().to_ascii_lowercase();
    if !PROFILES.iter().any(|(id, _)| *id == key) {
        return Err(format!("profilo post-processing non supportato: {profile}"));
    }
    let raw = text.trim();
    if raw.is_empty() {
        return Ok(String::new());
    }
    let cleaned = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if key == "clean" {
        return Ok(cleaned);
    }

    // Split on `(?<=[.!?…])\s+`
    let mut sentences: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut chars = cleaned.chars().peekable();
    while let Some(ch) = chars.next() {
        current.push(ch);
        if matches!(ch, '.' | '!' | '?' | '…') && chars.peek().is_some_and(|c| c.is_whitespace())
        {
            // Consume whitespace after sentence boundary
            while chars.peek().is_some_and(|c| c.is_whitespace()) {
                chars.next();
            }
            let s = current.trim().to_string();
            if !s.is_empty() {
                sentences.push(s);
            }
            current.clear();
        }
    }
    let tail = current.trim().to_string();
    if !tail.is_empty() {
        sentences.push(tail);
    }
    if sentences.is_empty() {
        return Ok(cleaned);
    }
    let paragraphs: Vec<String> = sentences.chunks(3).map(|chunk| chunk.join(" ")).collect();
    Ok(paragraphs.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_and_paragraphs_match_python() {
        assert_eq!(
            process_text("  ciao   mondo \n ok ", "clean").unwrap(),
            "ciao mondo ok"
        );
        let text = "Uno. Due! Tre? Quattro… Cinque.";
        assert_eq!(
            process_text(text, "paragraphs").unwrap(),
            "Uno. Due! Tre?\n\nQuattro… Cinque."
        );
        assert!(process_text("ciao", "unknown").is_err());
    }
}
