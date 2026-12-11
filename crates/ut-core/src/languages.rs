//! Language table and display label formatters.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanguageOption {
    pub code: &'static str,
    pub label: &'static str,
}

pub const LANGUAGES: &[LanguageOption] = &[
    LanguageOption {
        code: "auto",
        label: "Rilevamento automatico",
    },
    LanguageOption {
        code: "it",
        label: "Italiano",
    },
    LanguageOption {
        code: "en",
        label: "Inglese",
    },
    LanguageOption {
        code: "af",
        label: "Afrikaans",
    },
    LanguageOption {
        code: "ar",
        label: "Arabo",
    },
    LanguageOption {
        code: "az",
        label: "Azərbaycan",
    },
    LanguageOption {
        code: "su",
        label: "Basa sunda",
    },
    LanguageOption {
        code: "bs",
        label: "Bosanski",
    },
    LanguageOption {
        code: "br",
        label: "Brezhoneg",
    },
    LanguageOption {
        code: "ca",
        label: "Català",
    },
    LanguageOption {
        code: "sn",
        label: "Chishona",
    },
    LanguageOption {
        code: "zh",
        label: "Cinese",
    },
    LanguageOption {
        code: "cy",
        label: "Cymraeg",
    },
    LanguageOption {
        code: "da",
        label: "Dansk",
    },
    LanguageOption {
        code: "et",
        label: "Eesti",
    },
    LanguageOption {
        code: "eu",
        label: "Euskara",
    },
    LanguageOption {
        code: "tl",
        label: "Filipino",
    },
    LanguageOption {
        code: "fr",
        label: "Francese",
    },
    LanguageOption {
        code: "fo",
        label: "Føroyskt",
    },
    LanguageOption {
        code: "gl",
        label: "Galego",
    },
    LanguageOption {
        code: "ja",
        label: "Giapponese",
    },
    LanguageOption {
        code: "ha",
        label: "Hausa",
    },
    LanguageOption {
        code: "hr",
        label: "Hrvatski",
    },
    LanguageOption {
        code: "id",
        label: "Indonesia",
    },
    LanguageOption {
        code: "sw",
        label: "Kiswahili",
    },
    LanguageOption {
        code: "ht",
        label: "Kreyòl ayisyen",
    },
    LanguageOption {
        code: "la",
        label: "Latina",
    },
    LanguageOption {
        code: "lv",
        label: "Latviešu",
    },
    LanguageOption {
        code: "lt",
        label: "Lietuvių",
    },
    LanguageOption {
        code: "ln",
        label: "Lingála",
    },
    LanguageOption {
        code: "lb",
        label: "Lëtzebuergesch",
    },
    LanguageOption {
        code: "hu",
        label: "Magyar",
    },
    LanguageOption {
        code: "mg",
        label: "Malagasy",
    },
    LanguageOption {
        code: "mt",
        label: "Malti",
    },
    LanguageOption {
        code: "ms",
        label: "Melayu",
    },
    LanguageOption {
        code: "mi",
        label: "Māori",
    },
    LanguageOption {
        code: "nl",
        label: "Nederlands",
    },
    LanguageOption {
        code: "no",
        label: "Norsk bokmål",
    },
    LanguageOption {
        code: "nn",
        label: "Norsk nynorsk",
    },
    LanguageOption {
        code: "oc",
        label: "Occitan",
    },
    LanguageOption {
        code: "uz",
        label: "O‘zbek",
    },
    LanguageOption {
        code: "pl",
        label: "Polski",
    },
    LanguageOption {
        code: "pt",
        label: "Portoghese",
    },
    LanguageOption {
        code: "ro",
        label: "Română",
    },
    LanguageOption {
        code: "ru",
        label: "Russo",
    },
    LanguageOption {
        code: "sq",
        label: "Shqip",
    },
    LanguageOption {
        code: "sk",
        label: "Slovenčina",
    },
    LanguageOption {
        code: "sl",
        label: "Slovenščina",
    },
    LanguageOption {
        code: "so",
        label: "Soomaali",
    },
    LanguageOption {
        code: "es",
        label: "Spagnolo",
    },
    LanguageOption {
        code: "fi",
        label: "Suomi",
    },
    LanguageOption {
        code: "sv",
        label: "Svenska",
    },
    LanguageOption {
        code: "de",
        label: "Tedesco",
    },
    LanguageOption {
        code: "vi",
        label: "Tiếng việt",
    },
    LanguageOption {
        code: "tk",
        label: "Türkmen dili",
    },
    LanguageOption {
        code: "tr",
        label: "Türkçe",
    },
    LanguageOption {
        code: "jw",
        label: "Giavanese",
    },
    LanguageOption {
        code: "yo",
        label: "Èdè yorùbá",
    },
    LanguageOption {
        code: "is",
        label: "Íslenska",
    },
    LanguageOption {
        code: "cs",
        label: "Čeština",
    },
    LanguageOption {
        code: "haw",
        label: "ʻōlelo hawaiʻi",
    },
    LanguageOption {
        code: "el",
        label: "Ελληνικά",
    },
    LanguageOption {
        code: "ba",
        label: "Башҡорт",
    },
    LanguageOption {
        code: "be",
        label: "Беларуская",
    },
    LanguageOption {
        code: "bg",
        label: "Български",
    },
    LanguageOption {
        code: "mk",
        label: "Македонски",
    },
    LanguageOption {
        code: "mn",
        label: "Монгол",
    },
    LanguageOption {
        code: "sr",
        label: "Српски",
    },
    LanguageOption {
        code: "tt",
        label: "Татар",
    },
    LanguageOption {
        code: "tg",
        label: "Тоҷикӣ",
    },
    LanguageOption {
        code: "uk",
        label: "Українська",
    },
    LanguageOption {
        code: "kk",
        label: "Қазақ тілі",
    },
    LanguageOption {
        code: "hy",
        label: "Հայերեն",
    },
    LanguageOption {
        code: "yi",
        label: "ייִדיש",
    },
    LanguageOption {
        code: "he",
        label: "עברית",
    },
    LanguageOption {
        code: "ur",
        label: "اردو",
    },
    LanguageOption {
        code: "sd",
        label: "سنڌي",
    },
    LanguageOption {
        code: "fa",
        label: "فارسی",
    },
    LanguageOption {
        code: "ps",
        label: "پښتو",
    },
    LanguageOption {
        code: "ne",
        label: "नेपाली",
    },
    LanguageOption {
        code: "mr",
        label: "मराठी",
    },
    LanguageOption {
        code: "sa",
        label: "संस्कृत भाषा",
    },
    LanguageOption {
        code: "hi",
        label: "हिन्दी",
    },
    LanguageOption {
        code: "as",
        label: "অসমীয়া",
    },
    LanguageOption {
        code: "bn",
        label: "বাংলা",
    },
    LanguageOption {
        code: "pa",
        label: "ਪੰਜਾਬੀ",
    },
    LanguageOption {
        code: "gu",
        label: "ગુજરાતી",
    },
    LanguageOption {
        code: "ta",
        label: "தமிழ்",
    },
    LanguageOption {
        code: "te",
        label: "తెలుగు",
    },
    LanguageOption {
        code: "kn",
        label: "ಕನ್ನಡ",
    },
    LanguageOption {
        code: "ml",
        label: "മലയാളം",
    },
    LanguageOption {
        code: "si",
        label: "සිංහල",
    },
    LanguageOption {
        code: "th",
        label: "ไทย",
    },
    LanguageOption {
        code: "lo",
        label: "ລາວ",
    },
    LanguageOption {
        code: "bo",
        label: "བོད་སྐད་",
    },
    LanguageOption {
        code: "my",
        label: "မြန်မာ",
    },
    LanguageOption {
        code: "ka",
        label: "ქართული",
    },
    LanguageOption {
        code: "am",
        label: "አማርኛ",
    },
    LanguageOption {
        code: "km",
        label: "ខ្មែរ",
    },
    LanguageOption {
        code: "yue",
        label: "粵語",
    },
    LanguageOption {
        code: "ko",
        label: "한국어",
    },
];

/// Languages a meeting can be transcribed in: those of Cohere Transcribe 2, chosen explicitly.
pub const MEETING_LANGUAGE_CODES: &[&str] = &[
    "it", "en", "fr", "de", "es", "pt", "el", "nl", "pl", "zh", "ja", "ko", "vi", "ar",
];

/// Choices for Live, File and Dictation: the recognizer's languages plus automatic detection.
/// The full table above still names the languages of older transcripts.
pub fn transcription_languages() -> Vec<LanguageOption> {
    LANGUAGES
        .iter()
        .copied()
        .filter(|l| crate::settings::SUPPORTED_LANGUAGES.contains(&l.code))
        .collect()
}

pub fn meeting_languages() -> Vec<LanguageOption> {
    LANGUAGES
        .iter()
        .copied()
        .filter(|l| MEETING_LANGUAGE_CODES.contains(&l.code))
        .collect()
}

/// Canonical language code accepted by the meeting engine.
pub fn meeting_language(value: &str) -> Result<String, String> {
    let code = value.trim().to_ascii_lowercase();
    let code = code.split('-').next().unwrap_or("").to_string();
    if MEETING_LANGUAGE_CODES.contains(&code.as_str()) {
        Ok(code)
    } else {
        Err(format!(
            "Scegli una lingua supportata per la riunione: {}",
            MEETING_LANGUAGE_CODES.join(", ")
        ))
    }
}

pub fn language_name(code: &str) -> &str {
    for opt in LANGUAGES {
        if opt.code == code {
            return opt.label;
        }
    }
    if code.is_empty() {
        "Rilevamento automatico"
    } else {
        code
    }
}

pub fn model_name(value: &str) -> &str {
    if let Some(model) = crate::constants::AsrModel::from_id(value) {
        return model.label();
    }
    // Transcripts made by the engines used before Cohere Transcribe 2.
    match value {
        "large-v3" => "Large v3",
        "large-v3-turbo" => "Large v3 Turbo",
        "medium" => "Medium",
        "Qwen3-ASR-1.7B" => "Qwen3 ASR",
        "" => "—",
        other => other,
    }
}

pub fn source_name(value: &str) -> &str {
    match value {
        "system" => "Audio di sistema",
        "application" => "Applicazione",
        "microphone" => "Microfono",
        "" => "—",
        other => other,
    }
}

pub fn status_name(value: &str) -> &str {
    match value {
        "" | "idle" => "Idle",
        "starting" => "Avvio",
        "running" => "In esecuzione",
        "completed" => "Completata",
        "stopped" => "Fermata",
        "error" => "Errore",
        "queued" => "In coda",
        "recording" => "Registrazione",
        "transcribing" => "Trascrizione finale",
        "diarizing" => "Diarizzazione",
        "finishing" => "Chiusura registrazione",
        "cancelled" => "Annullata",
        "cancelling" => "Annullamento",
        "interrupted" => "Interrotta",
        "stopping" => "Arresto in corso",
        "isolating" => "Isolamento dell'applicazione",
        "preparing_file" => "Preparazione del file",
        "preparing_models" => "Preparazione dei modelli",
        "draining" => "Completamento buffer",
        "preparing_backend" => "Preparazione backend",
        "isolating_vocals" => "Isolamento voce",
        other => other,
    }
}

pub fn format_timestamp_mmss(seconds: f64) -> String {
    let s = if seconds.is_finite() {
        seconds.max(0.0).floor() as u64
    } else {
        0
    };
    format!("{:02}:{:02}", s / 60, s % 60)
}

pub fn format_duration_hhmmss(seconds: f64) -> String {
    let s = if seconds.is_finite() {
        seconds.max(0.0).floor() as u64
    } else {
        0
    };
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}
