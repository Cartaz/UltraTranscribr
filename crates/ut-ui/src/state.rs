//! Application state and messages.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::widget;
use iced::{Size, Task, window};
use suite_dbus::tray::{SimpleTrayEvent, SimpleTrayHandle};
use ut_core::languages::meeting_language;
use ut_core::models::{RecordingInfo, TranscriptSession, TranscriptSessionSummary, session_title};
use ut_core::settings::Settings;
use ut_infra::asr_models::AsrModelInfo;
use ut_infra::audio::AudioInventory;
use ut_infra::controller::{
    AppController, DictationEvent, FileSnapshot, LiveSessionSnapshot, MeetingBatchJob,
    MeetingRuntimeSnapshot, MeetingSourceSpec, ModelOperation,
};
use ut_infra::history_store::RecoveryAudioEntry;
use ut_infra::meeting_store::LoadedMeeting;
use ut_infra::portal_dictation::{InjectorEvent, PortalHub, PortalShortcutEvent};
use ut_infra::xpu_worker::MeetingModelsStatus;

#[cfg(feature = "capture")]
use crate::capture::{Capture, CaptureMsg};
use crate::dictation::DictationUi;
use crate::review::{ReviewMsg, ReviewState};

/// Meetings need an explicit language: shown when the default is not one of them.
const MEETING_FALLBACK_LANGUAGE: &str = "it";
pub const MAX_MEETING_SOURCES: usize = 8;
pub const HISTORY_LIMIT: usize = 500;
const TOAST_VISIBLE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    pub text: String,
    /// Errors have no expiry.
    pub expires: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavView {
    Live,
    File,
    Meeting,
    History,
    Settings,
    Logs,
}

impl NavView {
    pub const ALL: [Self; 6] = [
        Self::Live,
        Self::File,
        Self::Meeting,
        Self::History,
        Self::Settings,
        Self::Logs,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewLayoutMode {
    Compact,
    Columns,
    Document,
}

impl fmt::Display for ReviewLayoutMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Compact => "Lista compatta",
            Self::Columns => "Due colonne",
            Self::Document => "Documento continuo",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceItem {
    pub value: String,
    pub label: String,
}

impl ChoiceItem {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
        }
    }
}

impl fmt::Display for ChoiceItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label)
    }
}

/// Which recording the player buttons act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerTarget {
    Meeting,
    History,
}

#[derive(Debug, Clone)]
pub enum PlayerMsg {
    Toggle,
    Seek(f64),
    Volume(f32),
    Mute,
    Speed(ChoiceItem),
}

#[derive(Debug, Clone)]
pub enum ConfirmAction {
    DeleteSession(String),
    DeleteMeetingAudio(String),
    DeleteRecording(String),
    DeleteRecovery(PathBuf),
    DeleteAsrModel(String),
    Quit,
}

#[derive(Debug, Clone)]
pub struct MeetingDraft {
    pub path: PathBuf,
    pub language: String,
    pub speakers: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingText {
    HistoryRetention,
    MeetingRetention,
    BeamSize,
    VadSilence,
    BufferWarn,
    ChunkMs,
    SinkName,
    SinkKeyword,
    ServerPort,
    BackendInstances,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingChoice {
    Language,
    AudioSource,
    DictationActivation,
    DictationInsertion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingToggle {
    Vad,
    PreloadNano,
}

#[derive(Debug, Clone)]
pub enum SettingsMsg {
    SetAdvanced(bool),
    ResetSection(&'static str),
    Text(SettingText, String),
    Choice(SettingChoice, ChoiceItem),
    Toggle(SettingToggle, bool),
    Save,
    Saved(Result<Box<(Settings, Settings)>, String>),
    RefreshModels,
    DownloadModel(String),
    CancelDownload,
}

#[derive(Debug, Clone)]
pub enum Message {
    // Window & lifecycle
    WindowOpened(window::Id),
    WindowCloseRequested(window::Id),
    WindowResized(Size),
    Tray(SimpleTrayEvent),
    Quit,
    Terminate,
    ShutdownDone,
    Tick,

    // Navigation & feedback
    SelectView(NavView),
    DismissToast,
    Copy(String),
    AskConfirm(String, ConfirmAction),
    ConfirmAccept,
    Escape,

    // Audio sources
    RefreshSources,
    SourcesLoaded(AudioInventory),

    // Live
    LiveSetSource(&'static str),
    LiveSelectInput(ChoiceItem),
    LiveSelectLanguage(ChoiceItem),
    LiveResetLanguage,
    LiveToggleRecord(bool),
    LiveStart,
    LiveStop(String, bool),
    LiveStopAll(bool),
    LiveRemove(String),
    LiveEditTitle(String, String),
    LiveCommitTitle(String),

    // File
    FileBrowse,
    FilePicked(Vec<PathBuf>),
    FileSelectLanguage(ChoiceItem),
    FileResetLanguage,
    FileToggleSong(bool),
    FileToggleIsolate(bool),
    FileEnqueue,
    FileCancel,
    FileRemove(String),
    FileClearFinished,
    FileClearText,

    // Meeting
    MeetingSetFromFile(bool),
    MeetingAddSource,
    MeetingRemoveSource(usize),
    MeetingSourceKind(usize, ChoiceItem),
    MeetingSourceInput(usize, ChoiceItem),
    MeetingBrowse,
    MeetingPicked(Vec<PathBuf>),
    MeetingDraftLanguage(usize, ChoiceItem),
    MeetingDraftSpeakers(usize, String),
    MeetingRemoveDraft(usize),
    MeetingSelectLanguage(ChoiceItem),
    MeetingResetLanguage,
    MeetingEditSpeakers(String),
    MeetingStart,
    MeetingStarted(Result<(), String>),
    MeetingFinish,
    MeetingCancel,
    MeetingModelsPrepare,
    MeetingModelsCancel,
    BatchCancelJob(String),
    BatchCancel,
    BatchClear,
    MeetingSelect(String),
    /// Load sequence, meeting id, and the meeting read off the UI thread with its doubtful flag.
    MeetingLoaded(
        u64,
        String,
        Result<(Option<Arc<LoadedMeeting>>, bool), String>,
    ),
    Review(ReviewMsg),
    Player(PlayerTarget, PlayerMsg),

    // History
    ArchiveRefresh,
    HistorySearch(String),
    HistorySelect(String),
    HistoryEditName(String),
    HistoryRename,
    HistorySetProfile(ChoiceItem),
    HistoryGenerate,
    HistoryToggleQuality,
    HistoryExport(&'static str),
    HistoryExportPicked(String, String, &'static str, Option<PathBuf>),
    HistoryRecover(PathBuf),

    Settings(SettingsMsg),

    // Logs & diagnostics
    LogsRefresh,
    LogsAutoScroll(bool),
    LogsRunDiagnostics,
    DiagnosticsDone(String),

    // Dictation
    PortalReady(Result<Arc<PortalHub>, String>),
    ShortcutsReady(Result<(), String>),
    Shortcut(PortalShortcutEvent),
    Dictation(DictationEvent),
    Injector(InjectorEvent),
    OverlayExpired(u64),
    /// The verified recording of the meeting just opened.
    MeetingAudio(String, Option<PathBuf>),

    #[cfg(feature = "capture")]
    Capture(CaptureMsg),
}

/// Selected session of the History page with what is stored beside it.
pub struct HistorySelection {
    pub session: TranscriptSession,
    pub recording: Option<RecordingInfo>,
    pub quality: String,
    pub quality_expanded: bool,
    pub name_input: String,
    pub profile: String,
}

impl HistorySelection {
    pub fn text(&self) -> &str {
        if self.profile == "raw" {
            &self.session.text
        } else {
            self.session
                .derived_outputs
                .get(&self.profile)
                .map(String::as_str)
                .unwrap_or_default()
        }
    }
}

#[derive(Default)]
pub struct SettingInputs {
    values: HashMap<u8, String>,
}

impl SettingInputs {
    pub fn get(&self, field: SettingText) -> &str {
        self.values
            .get(&(field as u8))
            .map(String::as_str)
            .unwrap_or_default()
    }

    pub fn set(&mut self, field: SettingText, value: String) {
        self.values.insert(field as u8, value);
    }

    pub fn load(&mut self, s: &Settings) {
        use SettingText as T;
        for (field, value) in [
            (T::HistoryRetention, s.history_retention_days.to_string()),
            (
                T::MeetingRetention,
                s.meeting_audio_retention_days.to_string(),
            ),
            (T::BeamSize, s.beam_size.to_string()),
            (T::VadSilence, s.vad_min_silence_ms.to_string()),
            (T::BufferWarn, s.buffer_warn_threshold.to_string()),
            (T::ChunkMs, s.chunk_ms.to_string()),
            (T::SinkName, s.sink_name.clone().unwrap_or_default()),
            (T::SinkKeyword, s.sink_search_keyword.clone()),
            (T::ServerPort, s.server_port.to_string()),
            (T::BackendInstances, s.backend_instances.to_string()),
        ] {
            self.set(field, value);
        }
    }

    /// Copies what was typed into the settings; a number that cannot be read is an error.
    pub fn apply(&self, s: &mut Settings) -> Result<(), String> {
        use SettingText as T;
        s.history_retention_days =
            parse_number(self.get(T::HistoryRetention), "Conserva per giorni")?;
        s.meeting_audio_retention_days =
            parse_number(self.get(T::MeetingRetention), "Audio riunioni")?;
        s.beam_size = parse_number(self.get(T::BeamSize), "Beam size")?;
        s.vad_min_silence_ms = parse_number(self.get(T::VadSilence), "Silenzio VAD")?;
        s.buffer_warn_threshold = parse_number(self.get(T::BufferWarn), "Soglia buffer")?;
        s.chunk_ms = parse_number(self.get(T::ChunkMs), "Chunk")?;
        s.server_port = parse_number(self.get(T::ServerPort), "Porta server")?;
        s.backend_instances = parse_number(self.get(T::BackendInstances), "Istanze backend")?;
        let sink = self.get(T::SinkName).trim();
        s.sink_name = (!sink.is_empty()).then(|| sink.to_string());
        s.sink_search_keyword = self.get(T::SinkKeyword).trim().to_string();
        Ok(())
    }
}

fn parse_number<T: std::str::FromStr>(raw: &str, label: &str) -> Result<T, String> {
    raw.trim()
        .parse()
        .map_err(|_| format!("{label}: inserisci un numero intero valido."))
}

pub fn parse_speakers(raw: &str) -> Result<u32, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(0);
    }
    parse_number::<u32>(raw, "Interlocutori").and_then(ut_infra::controller::validate_speakers)
}

/// The meeting being read off the UI thread. A newer choice, deletion or synchronous open voids
/// it; the review generation tells whether the screen changed while it was read.
#[derive(Debug, Default)]
pub struct MeetingLoad {
    seq: u64,
    pending: Option<PendingLoad>,
}

#[derive(Debug)]
struct PendingLoad {
    id: String,
    generation: u64,
    refresh: bool,
}

/// What a finished read needs to know about the screen it started from.
#[derive(Debug, PartialEq, Eq)]
pub struct LoadStart {
    pub generation: u64,
    /// The meeting changed on disk (it finished processing): the copy on screen is stale.
    pub refresh: bool,
}

impl MeetingLoad {
    pub fn start(&mut self, id: &str, generation: u64, refresh: bool) -> u64 {
        // A newer read of the same meeting keeps the reason of the one it replaces.
        let refresh = refresh
            || self
                .pending
                .as_ref()
                .is_some_and(|p| p.id == id && p.refresh);
        self.seq = self.seq.wrapping_add(1);
        self.pending = Some(PendingLoad {
            id: id.to_string(),
            generation,
            refresh,
        });
        self.seq
    }

    pub fn cancel(&mut self) {
        self.seq = self.seq.wrapping_add(1);
        self.pending = None;
    }

    /// Voids the read of `id` only; a read of another meeting is a choice still to honour.
    pub fn cancel_for(&mut self, id: &str) {
        if self.pending_id() == Some(id) {
            self.cancel();
        }
    }

    pub fn pending_id(&self) -> Option<&str> {
        self.pending.as_ref().map(|p| p.id.as_str())
    }

    /// How the load started, unless the load was voided.
    pub fn finish(&mut self, seq: u64) -> Option<LoadStart> {
        if seq != self.seq {
            return None;
        }
        self.pending.take().map(|p| LoadStart {
            generation: p.generation,
            refresh: p.refresh,
        })
    }
}

pub struct AppState {
    pub controller: Arc<AppController>,
    pub main_window: Option<window::Id>,
    pub window_size: Size,
    pub resized_at: Option<Instant>,
    pub view: NavView,
    pub tray: Option<SimpleTrayHandle>,
    pub closing: bool,
    pub dictation: DictationUi,

    pub toast: Option<Toast>,
    pub confirm: Option<(String, ConfirmAction)>,

    pub inventory: AudioInventory,

    pub live_source: &'static str,
    pub live_input: String,
    pub live_language: String,
    pub live_record: bool,
    pub live_sessions: Vec<LiveSessionSnapshot>,
    pub live_titles: HashMap<String, String>,

    pub file_paths: Vec<PathBuf>,
    pub file_language: String,
    pub file_song: bool,
    pub file_isolate: bool,
    pub file: FileSnapshot,

    pub meeting_from_file: bool,
    pub meeting_sources: Vec<MeetingSourceSpec>,
    pub meeting_drafts: Vec<MeetingDraft>,
    pub meeting_language: String,
    pub meeting_speakers: String,
    pub meeting_starting: bool,
    pub meeting_runtime: MeetingRuntimeSnapshot,
    pub meeting_queue: Vec<MeetingBatchJob>,
    pub meetings: Vec<TranscriptSessionSummary>,
    pub meeting_models: MeetingModelsStatus,
    pub review: ReviewState,
    pub meeting_audio: Option<PathBuf>,
    pub meeting_load: MeetingLoad,
    pub meeting_scroll: widget::Id,

    pub history_query: String,
    pub history: Vec<TranscriptSessionSummary>,
    pub history_selected: Option<HistorySelection>,
    pub recovery: Vec<RecoveryAudioEntry>,

    pub settings_advanced: bool,
    pub settings_draft: Settings,
    pub settings_inputs: SettingInputs,
    pub settings_dirty: bool,
    pub settings_saving: bool,
    pub asr_models: Vec<AsrModelInfo>,
    pub model_operation: Option<ModelOperation>,

    pub log_text: String,
    pub log_auto_scroll: bool,
    pub diagnostics: String,

    #[cfg(feature = "capture")]
    pub capture: Option<Capture>,
}

/// Meeting language matching a general one.
pub fn meeting_language_or_default(language: &str) -> String {
    meeting_language(language).unwrap_or_else(|_| MEETING_FALLBACK_LANGUAGE.to_string())
}

pub fn source_key(source: &str) -> &'static str {
    match source {
        "application" => "application",
        "microphone" => "microphone",
        _ => "system",
    }
}

impl AppState {
    pub fn is_capturing_ui(&self) -> bool {
        #[cfg(feature = "capture")]
        return self.capture.is_some();
        #[cfg(not(feature = "capture"))]
        false
    }

    /// Shows a message until it is closed.
    pub fn notify(&mut self, message: impl Into<String>) {
        self.toast = Some(Toast {
            text: message.into(),
            expires: None,
        });
    }

    /// Confirms what the user just did: nothing is lost if the message goes unread.
    pub fn notify_done(&mut self, message: impl Into<String>) {
        self.toast = Some(Toast {
            text: message.into(),
            expires: Some(Instant::now() + TOAST_VISIBLE),
        });
    }

    pub fn expire_toast(&mut self, now: Instant) {
        self.toast
            .take_if(|toast| toast.expires.is_some_and(|at| now >= at));
    }

    pub fn report(&mut self, result: Result<(), String>) {
        if let Err(e) = result {
            self.notify(e);
        }
    }

    pub fn refresh_archive(&mut self) {
        self.history = self
            .controller
            .list_history(&self.history_query, HISTORY_LIMIT);
        self.meetings = self.controller.list_meetings(HISTORY_LIMIT);
        self.recovery = self.controller.list_recovery_wavs();
    }

    /// The inputs of a source kind; an application has no automatic choice.
    pub fn source_inputs(&self, source: &str) -> Vec<ChoiceItem> {
        if source == "application" {
            return self
                .inventory
                .streams
                .iter()
                .map(|s| ChoiceItem::new(s.id.to_string(), s.display_name()))
                .collect();
        }
        let devices = if source == "system" {
            &self.inventory.monitors
        } else {
            &self.inventory.microphones
        };
        std::iter::once(ChoiceItem::new("", "Rilevamento automatico"))
            .chain(
                devices
                    .iter()
                    .map(|d| ChoiceItem::new(d.name.clone(), d.description.clone())),
            )
            .collect()
    }

    /// `wanted` if it still exists, else the first available input.
    pub fn valid_input(&self, source: &str, wanted: &str) -> String {
        let inputs = self.source_inputs(source);
        inputs
            .iter()
            .find(|c| c.value == wanted)
            .or_else(|| inputs.first())
            .map(|c| c.value.clone())
            .unwrap_or_default()
    }

    /// Drops selected inputs that are gone, so that what is shown is what starts.
    pub fn revalidate_inputs(&mut self) {
        self.live_input = self.valid_input(self.live_source, &self.live_input);
        for index in 0..self.meeting_sources.len() {
            let spec = &self.meeting_sources[index];
            let input = self.valid_input(&spec.source, &spec.selected_input);
            self.meeting_sources[index].selected_input = input;
        }
    }

    /// Width of the segment list in the review, from the layout of the Meeting page.
    pub fn review_pane_width(&self) -> f32 {
        const PAGE: f32 = 2.0 * 18.0 + 210.0 + 24.0 + 14.0;
        const GAP: f32 = 16.0;
        const CARD: f32 = 2.0 * 14.0;
        const SCROLLBAR: f32 = 16.0;
        let cards = self.window_size.width - PAGE - GAP;
        let list = cards * 13.0 / 20.0 - CARD - SCROLLBAR;
        match self.review.mode {
            ReviewLayoutMode::Columns => list - 210.0 - 10.0,
            _ => list,
        }
        // Rounding in the layout must never make a line wrap that was measured as one.
        .max(200.0)
            - 4.0
    }

    pub fn sync_review_rows(&mut self) -> Task<Message> {
        let width = self.review_pane_width();
        self.review.set_pane_width(width);
        self.review.prepare_rows()
    }

    pub fn select_history(&mut self, id: &str, profile: &str) {
        let Some(session) = self.controller.get_history_session(id) else {
            self.history_selected = None;
            return;
        };
        self.history_selected = Some(HistorySelection {
            recording: self.controller.live_recording_info(id),
            quality: describe_quality(&self.controller.history.read_quality_issues(id)),
            quality_expanded: false,
            name_input: session_title(&session),
            profile: profile.to_string(),
            session,
        });
    }

    pub fn player_path(&self, target: PlayerTarget) -> Option<PathBuf> {
        match target {
            PlayerTarget::Meeting => self.meeting_audio.clone(),
            PlayerTarget::History => self
                .history_selected
                .as_ref()
                .and_then(|s| s.recording.as_ref())
                .map(|r| PathBuf::from(&r.path)),
        }
    }

    /// True when the player holds this target's recording.
    pub fn player_owns(&self, target: PlayerTarget) -> bool {
        let source = self.controller.player.source();
        source.is_some() && source == self.player_path(target)
    }
}

/// One line for each passage that deserves a check.
pub fn describe_quality(issues: &[serde_json::Value]) -> String {
    let seconds = |issue: &serde_json::Value, key: &str| {
        issue
            .get(key)
            .and_then(serde_json::Value::as_f64)
            .map(|v| v.max(0.0) as u64)
    };
    issues
        .iter()
        .map(|issue| {
            let start = seconds(issue, "start").unwrap_or(0);
            let end = seconds(issue, "end").unwrap_or(start).max(start);
            let label = match issue.get("reason").and_then(serde_json::Value::as_str) {
                Some("overlap_boundary_recovered") => "Parole recuperate; tempi approssimativi",
                Some("repetition_loop") => "Ripetizione sospetta",
                Some("uncovered_audio") => "Audio senza testo riconosciuto",
                Some("word_text_mismatch") => "Tempi delle parole incompleti",
                Some("segment_text_mismatch") => "Testo e tempi non coincidono",
                _ => "Qualità da verificare",
            };
            let status = if is_recovered(issue) {
                "Recuperato automaticamente; verifica ascoltando"
            } else {
                "Da riascoltare"
            };
            format!(
                "{:02}:{:02}–{:02}:{:02} · {label} · {status}",
                start / 60,
                start % 60,
                end / 60,
                end % 60
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn is_recovered(issue: &serde_json::Value) -> bool {
    issue
        .get("recovered")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_numbers_are_reported_instead_of_ignored() {
        let mut inputs = SettingInputs::default();
        let mut settings = Settings::default();
        inputs.load(&settings);
        inputs.set(SettingText::BeamSize, "cinque".to_string());
        let error = inputs.apply(&mut settings).unwrap_err();
        assert!(error.starts_with("Beam size"), "{error}");
        inputs.set(SettingText::BeamSize, " 5 ".to_string());
        inputs.set(SettingText::SinkName, "  ".to_string());
        inputs.apply(&mut settings).unwrap();
        assert_eq!(settings.beam_size, 5);
        assert_eq!(settings.sink_name, None);
    }

    #[test]
    fn a_newer_choice_voids_a_meeting_still_being_read() {
        let mut load = MeetingLoad::default();
        let first = load.start("a", 7, false);
        let second = load.start("b", 7, false);
        assert_eq!(load.pending_id(), Some("b"));
        assert_eq!(load.finish(first), None, "the older read is dropped");
        assert_eq!(
            load.finish(second),
            Some(LoadStart {
                generation: 7,
                refresh: false
            })
        );
        assert_eq!(load.pending_id(), None);
        let third = load.start("c", 8, false);
        load.cancel();
        assert_eq!(load.finish(third), None);
    }

    #[test]
    fn a_read_of_another_meeting_survives_a_reload_and_keeps_its_reason() {
        let mut load = MeetingLoad::default();
        let chosen = load.start("b", 1, false);
        load.cancel_for("a");
        assert_eq!(load.pending_id(), Some("b"), "the choice of b still stands");
        load.cancel_for("b");
        assert_eq!(load.finish(chosen), None);
        load.start("a", 2, true);
        let again = load.start("a", 3, false);
        assert_eq!(
            load.finish(again),
            Some(LoadStart {
                generation: 3,
                refresh: true
            }),
            "re-reading a finished meeting must still replace the stale screen"
        );
    }

    #[test]
    fn speakers_are_validated_not_clamped() {
        assert_eq!(parse_speakers(""), Ok(0));
        assert_eq!(parse_speakers(" 3 "), Ok(3));
        assert!(parse_speakers("tre").is_err());
        assert!(parse_speakers("21").is_err());
    }

    #[test]
    fn quality_lines_tell_what_to_check() {
        let text = describe_quality(&[
            serde_json::json!({"reason": "uncovered_audio", "start": 61.0, "end": 65.4}),
            serde_json::json!({"reason": "repetition_loop", "recovered": true}),
        ]);
        assert_eq!(
            text,
            "01:01–01:05 · Audio senza testo riconosciuto · Da riascoltare\n\
             00:00–00:00 · Ripetizione sospetta · Recuperato automaticamente; verifica ascoltando"
        );
    }
}
