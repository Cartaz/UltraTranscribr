//! Persistent, validated application settings with field-level recovery
//! matching `config/settings.py`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::constants::{ProcessDefaults, SyclDefaults, UiConstraints};

pub const BACKEND_SETTING_KEYS: &[&str] = &[
    "model_size",
    "beam_size",
    "vad_filter",
    "vad_min_silence_ms",
    "server_port",
    "backend_instances",
];

pub const SUPPORTED_LANGUAGES: &[&str] = &[
    "en", "zh", "de", "es", "ru", "ko", "fr", "ja", "pt", "tr", "pl", "ca", "nl", "ar", "sv", "it",
    "id", "hi", "fi", "vi", "he", "uk", "el", "ms", "cs", "ro", "da", "hu", "ta", "no", "th", "ur",
    "hr", "bg", "lt", "la", "mi", "ml", "cy", "sk", "te", "fa", "lv", "bn", "sr", "az", "sl", "kn",
    "et", "mk", "br", "eu", "is", "hy", "ne", "mn", "bs", "kk", "sq", "sw", "gl", "mr", "pa", "si",
    "km", "sn", "yo", "so", "af", "oc", "ka", "be", "tg", "sd", "gu", "am", "yi", "lo", "uz", "fo",
    "ht", "ps", "tk", "nn", "mt", "sa", "lb", "my", "bo", "tl", "mg", "as", "tt", "haw", "ln",
    "ha", "ba", "jw", "su", "yue", "auto",
];

pub const MANAGED_MODEL_CHOICES: &[&str] = &["large-v3", "large-v3-turbo", "medium"];
pub const AUDIO_SOURCE_CHOICES: &[&str] = &["system", "application", "microphone"];
pub const DICTATION_ACTIVATION_CHOICES: &[&str] = &["push_to_talk", "toggle"];
pub const DICTATION_INSERTION_CHOICES: &[&str] = &["live", "final"];

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("{0}")]
pub struct SettingsError(pub String);

pub fn normalize_language(value: &str) -> Result<String, SettingsError> {
    let normalized = value.trim().to_ascii_lowercase();
    if !is_valid_lang_format(&normalized) {
        return Err(SettingsError(
            "Lingua non valida: usa it, en oppure auto (o un codice supportato)".to_string(),
        ));
    }
    let primary = normalized.split('-').next().unwrap_or("");
    if !SUPPORTED_LANGUAGES.contains(&primary) {
        return Err(SettingsError(
            "Lingua non valida: usa it, en oppure auto (o un codice supportato)".to_string(),
        ));
    }
    Ok(primary.to_string())
}

fn is_valid_lang_format(s: &str) -> bool {
    if s == "auto" {
        return true;
    }
    let mut parts = s.split('-');
    let Some(primary) = parts.next() else {
        return false;
    };
    if !(2..=3).contains(&primary.len()) || !primary.bytes().all(|b| b.is_ascii_lowercase()) {
        return false;
    }
    match parts.next() {
        None => true,
        Some(region) => {
            parts.next().is_none()
                && (2..=8).contains(&region.len())
                && region
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub sample_rate: u32,
    pub channels: u16,
    pub chunk_ms: u32,
    pub dtype: String,

    pub model_size: String,
    pub device: String,
    pub language: String,
    pub audio_source: String,
    pub beam_size: u32,
    pub vad_filter: bool,
    pub vad_min_silence_ms: u32,

    pub buffer_warn_threshold: u32,
    pub history_retention_days: u32,
    pub meeting_audio_retention_days: u32,
    pub live_microphone_recording: bool,
    pub sink_name: Option<String>,
    pub sink_search_keyword: String,

    pub server_port: u16,
    pub backend_instances: u32,
    pub preload_model: bool,

    pub dictation_activation_mode: String,
    pub dictation_insertion_mode: String,
    pub window_x: Option<i32>,
    pub window_y: Option<i32>,
    pub window_width: u32,
    pub window_height: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            sample_rate: ProcessDefaults::SAMPLE_RATE,
            channels: ProcessDefaults::CHANNELS,
            chunk_ms: ProcessDefaults::CHUNK_MS,
            dtype: ProcessDefaults::DTYPE.to_string(),
            model_size: ProcessDefaults::MODEL_SIZE.to_string(),
            device: "sycl".to_string(),
            language: ProcessDefaults::LANGUAGE.to_string(),
            audio_source: "system".to_string(),
            beam_size: ProcessDefaults::BEAM_SIZE,
            vad_filter: ProcessDefaults::VAD_FILTER,
            vad_min_silence_ms: ProcessDefaults::VAD_MIN_SILENCE_MS,
            buffer_warn_threshold: ProcessDefaults::BUFFER_WARN_THRESHOLD,
            history_retention_days: ProcessDefaults::HISTORY_RETENTION_DAYS,
            meeting_audio_retention_days: ProcessDefaults::MEETING_AUDIO_RETENTION_DAYS,
            live_microphone_recording: false,
            sink_name: None,
            sink_search_keyword: ProcessDefaults::SINK_SEARCH_KEYWORD.to_string(),
            server_port: SyclDefaults::PORT,
            backend_instances: 1,
            preload_model: false,
            dictation_activation_mode: "push_to_talk".to_string(),
            dictation_insertion_mode: "live".to_string(),
            window_x: None,
            window_y: None,
            window_width: UiConstraints::WINDOW_WIDTH,
            window_height: UiConstraints::WINDOW_HEIGHT,
        }
    }
}

impl Settings {
    pub fn chunk_samples(&self) -> usize {
        ((self.sample_rate as u64) * (self.chunk_ms as u64) / 1000) as usize
    }

    pub fn server_url(&self) -> String {
        format!("http://{}:{}", SyclDefaults::HOST, self.server_port)
    }

    pub fn backend_restart_required(&self, other: &Self) -> bool {
        self.model_size != other.model_size
            || self.beam_size != other.beam_size
            || self.vad_filter != other.vad_filter
            || self.vad_min_silence_ms != other.vad_min_silence_ms
            || self.server_port != other.server_port
            || self.backend_instances != other.backend_instances
    }

    /// Strict validation identical to Python `Settings.__post_init__`.
    pub fn validate(mut self) -> Result<Self, SettingsError> {
        self.language = normalize_language(&self.language)?;
        self.sink_name = self
            .sink_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.sink_search_keyword = self.sink_search_keyword.trim().to_string();

        let mut errors: Vec<String> = Vec::new();
        if self.sample_rate != ProcessDefaults::SAMPLE_RATE {
            errors.push(format!(
                "sample_rate fisso per il motore disponibile: {}",
                ProcessDefaults::SAMPLE_RATE
            ));
        }
        if self.device != "sycl" {
            errors.push("device fisso per il motore disponibile: sycl".to_string());
        }
        if self.dtype != "float32" {
            errors.push("dtype fisso per il motore disponibile: float32".to_string());
        }
        if !(1..=2).contains(&self.channels) {
            errors.push("channels fuori intervallo (1–2)".to_string());
        }
        if !(100..=10_000).contains(&self.chunk_ms) {
            errors.push("chunk_ms fuori intervallo (100–10000)".to_string());
        }
        if !(1..=64).contains(&self.beam_size) {
            errors.push("beam_size fuori intervallo (1–64)".to_string());
        }
        if self.vad_min_silence_ms > 10_000 {
            errors.push("vad_min_silence_ms fuori intervallo (0–10000)".to_string());
        }
        if self.buffer_warn_threshold < 1 {
            errors.push("buffer_warn_threshold fuori intervallo (1–massimo libero)".to_string());
        }
        if self.history_retention_days > 3650 {
            errors.push("history_retention_days fuori intervallo (0–3650)".to_string());
        }
        if self.meeting_audio_retention_days > 3650 {
            errors.push("meeting_audio_retention_days fuori intervallo (0–3650)".to_string());
        }
        if self.server_port == 0 {
            errors.push("server_port fuori intervallo (1–65535)".to_string());
        }
        if !(1..=4).contains(&self.backend_instances) {
            errors.push("backend_instances fuori intervallo (1–4)".to_string());
        }
        if self.window_width < UiConstraints::MIN_WINDOW_WIDTH {
            errors.push(format!(
                "window_width fuori intervallo ({}–massimo libero)",
                UiConstraints::MIN_WINDOW_WIDTH
            ));
        }
        if self.window_height < UiConstraints::MIN_WINDOW_HEIGHT {
            errors.push(format!(
                "window_height fuori intervallo ({}–massimo libero)",
                UiConstraints::MIN_WINDOW_HEIGHT
            ));
        }
        if !MANAGED_MODEL_CHOICES.contains(&self.model_size.as_str()) {
            errors.push(format!("model_size non valido: {}", self.model_size));
        }
        if !AUDIO_SOURCE_CHOICES.contains(&self.audio_source.as_str()) {
            errors.push(format!("audio_source non valido: {}", self.audio_source));
        }
        if !DICTATION_ACTIVATION_CHOICES.contains(&self.dictation_activation_mode.as_str()) {
            errors.push(format!(
                "dictation_activation_mode non valido: {}",
                self.dictation_activation_mode
            ));
        }
        if !DICTATION_INSERTION_CHOICES.contains(&self.dictation_insertion_mode.as_str()) {
            errors.push(format!(
                "dictation_insertion_mode non valido: {}",
                self.dictation_insertion_mode
            ));
        }
        if (self.server_port as u32) + self.backend_instances.saturating_sub(1) > 65_535 {
            errors.push("le porte delle istanze backend superano 65535".to_string());
        }

        if errors.is_empty() {
            Ok(self)
        } else {
            Err(SettingsError(errors.join("; ")))
        }
    }

    /// Loads settings from JSON with legacy migrations and per-field fallback repair,
    /// matching `Settings.load()` in Python.
    pub fn from_json_str(raw: &str) -> Self {
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) else {
            return Self::default();
        };

        let mut s = Self::default();

        if let Some(v) = map.get("channels").and_then(strict_u32)
            && (1..=2).contains(&v)
        {
            s.channels = v as u16;
        }
        if let Some(v) = map.get("chunk_ms").and_then(strict_u32)
            && (100..=10_000).contains(&v)
        {
            s.chunk_ms = v;
        }
        if let Some(v) = map.get("language").and_then(|v| v.as_str())
            && let Ok(lang) = normalize_language(v)
        {
            s.language = lang;
        }
        if let Some(v) = map.get("audio_source").and_then(|v| v.as_str()) {
            if v == "firefox" {
                s.audio_source = "system".to_string();
            } else if AUDIO_SOURCE_CHOICES.contains(&v) {
                s.audio_source = v.to_string();
            }
        }
        if let Some(v) = map.get("model_size").and_then(|v| v.as_str()) {
            // Python Settings.load() migrates any non-large-v3 model to large-v3.
            s.model_size = if v == ProcessDefaults::MODEL_SIZE {
                v.to_string()
            } else {
                ProcessDefaults::MODEL_SIZE.to_string()
            };
        }
        if let Some(v) = map.get("beam_size").and_then(strict_u32)
            && (1..=64).contains(&v)
        {
            s.beam_size = v;
        }
        if let Some(v) = map.get("vad_filter").and_then(|v| v.as_bool()) {
            s.vad_filter = v;
        }
        if let Some(v) = map.get("vad_min_silence_ms").and_then(strict_u32)
            && v <= 10_000
        {
            s.vad_min_silence_ms = v;
        }
        if let Some(v) = map.get("buffer_warn_threshold").and_then(strict_u32)
            && v >= 1
        {
            s.buffer_warn_threshold = v;
        }
        if let Some(v) = map.get("history_retention_days").and_then(strict_u32)
            && v <= 3650
        {
            s.history_retention_days = v;
        }
        if let Some(v) = map.get("meeting_audio_retention_days").and_then(strict_u32)
            && v <= 3650
        {
            s.meeting_audio_retention_days = v;
        }
        if let Some(v) = map
            .get("live_microphone_recording")
            .and_then(|v| v.as_bool())
        {
            s.live_microphone_recording = v;
        }
        if let Some(val) = map.get("sink_name") {
            if val.is_null() {
                s.sink_name = None;
            } else if let Some(txt) = val.as_str() {
                let trimmed = txt.trim();
                s.sink_name = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                };
            }
        }
        if let Some(txt) = map.get("sink_search_keyword").and_then(|v| v.as_str()) {
            let trimmed = txt.trim();
            if trimmed.eq_ignore_ascii_case(ProcessDefaults::LEGACY_FIREFOX_KEYWORD) {
                s.sink_search_keyword.clear();
            } else {
                s.sink_search_keyword = trimmed.to_string();
            }
        }
        if let Some(v) = map.get("server_port").and_then(strict_u32)
            && (1..=65_535).contains(&v)
        {
            s.server_port = v as u16;
        }
        if let Some(v) = map.get("backend_instances").and_then(strict_u32)
            && (1..=4).contains(&v)
        {
            s.backend_instances = v;
        }
        if (s.server_port as u32) + s.backend_instances.saturating_sub(1) > 65_535 {
            s.backend_instances = 1;
        }
        if let Some(v) = map.get("preload_model").and_then(|v| v.as_bool()) {
            s.preload_model = v;
        }
        if let Some(v) = map
            .get("dictation_activation_mode")
            .and_then(|v| v.as_str())
            && DICTATION_ACTIVATION_CHOICES.contains(&v)
        {
            s.dictation_activation_mode = v.to_string();
        }
        if let Some(v) = map.get("dictation_insertion_mode").and_then(|v| v.as_str())
            && DICTATION_INSERTION_CHOICES.contains(&v)
        {
            s.dictation_insertion_mode = v.to_string();
        }
        if let Some(v) = map.get("window_x") {
            s.window_x = strict_i32(v);
        }
        if let Some(v) = map.get("window_y") {
            s.window_y = strict_i32(v);
        }
        if let Some(v) = map.get("window_width").and_then(strict_i32) {
            s.window_width = (v.max(UiConstraints::MIN_WINDOW_WIDTH as i32)) as u32;
        }
        if let Some(v) = map.get("window_height").and_then(strict_i32) {
            s.window_height = (v.max(UiConstraints::MIN_WINDOW_HEIGHT as i32)) as u32;
        }

        s
    }

    pub fn reset_section(&mut self, section: &str) {
        let def = Self::default();
        match section {
            "recognition" => {
                self.model_size = def.model_size;
                self.language = def.language;
                self.audio_source = def.audio_source;
                self.vad_filter = def.vad_filter;
            }
            "history" => {
                self.history_retention_days = def.history_retention_days;
                self.meeting_audio_retention_days = def.meeting_audio_retention_days;
            }
            "dictation" => {
                self.dictation_activation_mode = def.dictation_activation_mode;
                self.dictation_insertion_mode = def.dictation_insertion_mode;
            }
            "tuning" => {
                self.beam_size = def.beam_size;
                self.vad_min_silence_ms = def.vad_min_silence_ms;
                self.buffer_warn_threshold = def.buffer_warn_threshold;
            }
            "audio" => {
                self.chunk_ms = def.chunk_ms;
                self.channels = def.channels;
                self.sink_name = def.sink_name;
                self.sink_search_keyword = def.sink_search_keyword;
            }
            "backend" => {
                self.server_port = def.server_port;
                self.backend_instances = def.backend_instances;
                self.preload_model = def.preload_model;
            }
            _ => {}
        }
    }
}

fn strict_i32(val: &Value) -> Option<i32> {
    if val.is_boolean() {
        return None;
    }
    if let Some(i) = val.as_i64() {
        return i32::try_from(i).ok();
    }
    if let Some(f) = val.as_f64()
        && f.is_finite()
        && f.fract() == 0.0
        && f >= (i32::MIN as f64)
        && f <= (i32::MAX as f64)
    {
        return Some(f as i32);
    }
    None
}

fn strict_u32(val: &Value) -> Option<u32> {
    let i = strict_i32(val)?;
    u32::try_from(i).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_python() {
        let s = Settings::default();
        assert_eq!(s.sample_rate, 16_000);
        assert_eq!(s.channels, 1);
        assert_eq!(s.chunk_ms, 3_000);
        assert_eq!(s.model_size, "large-v3");
        assert_eq!(s.device, "sycl");
        assert_eq!(s.language, "en");
        assert_eq!(s.audio_source, "system");
        assert_eq!(s.chunk_samples(), 48_000);
        assert!(s.validate().is_ok());
    }

    #[test]
    fn rejects_hidden_model_on_validate() {
        let s = Settings {
            model_size: "tiny".to_string(),
            ..Default::default()
        };
        let err = s.validate().unwrap_err();
        assert!(err.0.contains("model_size non valido"));
    }

    #[test]
    fn load_migrates_legacy_model_and_firefox_source_preserving_other_fields() {
        let raw = r#"{
            "model_size": "tiny",
            "audio_source": "firefox",
            "sink_search_keyword": "Firefox",
            "language": "it",
            "beam_size": 7,
            "window_width": 800,
            "window_height": 600,
            "window_x": true
        }"#;
        let loaded = Settings::from_json_str(raw);
        assert_eq!(loaded.model_size, "large-v3");
        assert_eq!(loaded.audio_source, "system");
        assert_eq!(loaded.sink_search_keyword, "");
        assert_eq!(loaded.language, "it");
        assert_eq!(loaded.beam_size, 7);
        assert_eq!(loaded.window_width, 1200);
        assert_eq!(loaded.window_height, 800);
        assert_eq!(loaded.window_x, None);
    }

    #[test]
    fn load_repairs_only_corrupt_fields() {
        let raw = r#"{"language":"it","beam_size":999,"server_port":65535,"backend_instances":3}"#;
        let loaded = Settings::from_json_str(raw);
        assert_eq!(loaded.language, "it");
        assert_eq!(loaded.beam_size, 1);
        assert_eq!(loaded.server_port, 65535);
        assert_eq!(loaded.backend_instances, 1);
    }
}
