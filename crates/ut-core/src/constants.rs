//! Global domain constants.

pub struct AppMeta;

impl AppMeta {
    pub const NAME: &'static str = "UltraTranscribr";
    pub const VERSION: &'static str = env!("CARGO_PKG_VERSION");
    pub const ID: &'static str = "com.ultratranscribr.app";
    pub const XDG_DIR_NAME: &'static str = "ultratranscribr";
    pub const SETTINGS_FILENAME: &'static str = "settings.json";
    pub const LOG_FILENAME: &'static str = "ultratranscribr.log";
    pub const DICTATION_METRICS_FILENAME: &'static str = "dictation-metrics.jsonl";
    pub const DICTATION_PORTAL_STATE_FILENAME: &'static str = "dictation-portal.json";
}

pub struct ProcessDefaults;

impl ProcessDefaults {
    pub const SAMPLE_RATE: u32 = 16_000;
    pub const CHANNELS: u16 = 1;
    pub const CHUNK_MS: u32 = 3_000;
    pub const DTYPE: &'static str = "float32";
    pub const LANGUAGE: &'static str = "en";
    pub const BEAM_SIZE: u32 = 1;
    pub const VAD_FILTER: bool = true;
    pub const VAD_MIN_SILENCE_MS: u32 = 500;
    pub const BUFFER_WARN_THRESHOLD: u32 = 20;
    pub const HISTORY_RETENTION_DAYS: u32 = 90;
    pub const MEETING_AUDIO_RETENTION_DAYS: u32 = 30;
    pub const BUFFER_MAX_MEMORY_CHUNKS: usize = 120;
    pub const SINK_SEARCH_KEYWORD: &'static str = "";
    pub const LEGACY_FIREFOX_KEYWORD: &'static str = "Firefox";
    pub const RECONNECT_DELAY_S: f64 = 2.0;
    pub const MAX_RECONNECT_ATTEMPTS: usize = 5;
    pub const OVERLAP_DURATION_S: f64 = 2.0;
    pub const SEGMENT_LENGTH_S: f64 = 10.0;
    pub const FILE_SEGMENT_LENGTH_S: f64 = 30.0;
    pub const FILE_OVERLAP_DURATION_S: f64 = 2.0;
    pub const SILENCE_RMS_THRESHOLD: f32 = 0.005;
    pub const TRANSCRIBE_RETRY_DELAY_S: f64 = 2.0;
}

pub struct DictationDefaults;

impl DictationDefaults {
    pub const CAPTURE_CHUNK_MS: u32 = 250;
    pub const STEP_MS: u32 = 750;
    pub const WINDOW_MS: u32 = 25_000;
    pub const WINDOW_HARD_CAP_MS: u32 = 29_000;
    pub const MIN_AUDIO_MS: u32 = 1_000;
    pub const REQUEST_TIMEOUT_S: f64 = 60.0;
    pub const SCHEDULER_AGING_S: f64 = 30.0;
    pub const RELEASE_SETTLE_MS: u64 = 150;
    pub const CLIPBOARD_SETTLE_MS: u64 = 80;
    /// Time left to the target to read the clipboard before its content changes again.
    pub const PASTE_SETTLE_MS: u64 = 300;
    pub const PASTE_TIMEOUT_MS: u64 = 5_000;
    pub const KLIPPER_TIMEOUT_MS: u64 = 500;
    pub const PREFERRED_TRIGGER: &'static str = "LOGO+h";
    pub const SHORTCUT_ID: &'static str = "dictation";
}

pub struct SyclDefaults;

impl SyclDefaults {
    pub const ONEAPI_DEVICE_SELECTOR: &'static str = "level_zero:0";
    pub const PORT: u16 = 8082;
    pub const HOST: &'static str = "127.0.0.1";
    pub const HEALTH_TIMEOUT_S: f64 = 90.0;
    pub const LIVE_REQUEST_TIMEOUT_S: f64 = 180.0;
    pub const FILE_CHUNK_REQUEST_TIMEOUT_S: f64 = 600.0;
    pub const VAD_THRESHOLD: f32 = 0.5;
}

pub struct AsrServerDefaults;

impl AsrServerDefaults {
    /// The CrispASR command-line program, run with `--server`.
    pub const SERVER_BINARY_NAME: &'static str = "crispasr";
}

/// The two Cohere Transcribe 2 models: Nano stays ready for Dictation, the full
/// model transcribes Live, File and Meetings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AsrModel {
    Nano,
    Full,
}

impl AsrModel {
    pub const ALL: [Self; 2] = [Self::Nano, Self::Full];

    /// Stable identifier, recorded in the history of every transcript.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Nano => "cohere-transcribe-2-nano",
            Self::Full => "cohere-transcribe-2",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Nano => "Cohere Transcribe 2 Nano",
            Self::Full => "Cohere Transcribe 2",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.id() == id)
    }
}

pub struct UiConstraints;

impl UiConstraints {
    pub const MIN_WINDOW_WIDTH: u32 = 1200;
    pub const MIN_WINDOW_HEIGHT: u32 = 800;
    pub const WINDOW_WIDTH: u32 = Self::MIN_WINDOW_WIDTH;
    pub const WINDOW_HEIGHT: u32 = Self::MIN_WINDOW_HEIGHT;
}

/// Minimum free RAM required before starting heavy Meeting/Demucs XPU workers (1.2 GiB).
pub const MIN_AVAILABLE_RAM_BYTES: u64 = 1_288_490_188;
