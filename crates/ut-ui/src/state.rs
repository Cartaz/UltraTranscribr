//! Application UI state and Elm MVU `Message` definitions for `ultratranscribr`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use iced::widget::svg;
use iced::window;
use suite_dbus::tray::{SimpleTrayEvent, SimpleTrayHandle};
use ut_core::dictation_activation::DictationActivation;
use ut_core::models::{TranscriptSession, TranscriptSessionSummary};
use ut_core::review_timeline::ReviewTimeline;
use ut_core::settings::Settings;
use ut_infra::audio::AudioInventory;
use ut_infra::controller::{
    AppController, FileQueueItem, LiveSessionSnapshot, MeetingRuntimeSnapshot, MeetingSourceSpec,
};
use ut_infra::history_store::RecoveryAudioEntry;
use ut_infra::meeting_store::LoadedMeeting;
use ut_infra::portal_dictation::{PortalHub, PortalShortcutEvent};
use ut_infra::whisper::WhisperModelInfo;
use ut_infra::xpu_worker::QwenModelsStatus;

use crate::dictation_overlay::DictationOverlayHandle;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavView {
    Live,
    File,
    Meeting,
    History,
    Settings,
    Logs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewLayoutMode {
    Compact,
    Columns,
    Document,
}

impl fmt::Display for ReviewLayoutMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compact => f.write_str("Lista compatta"),
            Self::Columns => f.write_str("Due colonne"),
            Self::Document => f.write_str("Documento continuo"),
        }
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

#[derive(Debug, Clone)]
#[allow(clippy::enum_variant_names)]
pub enum ConfirmAction {
    DeleteHistorySession(String),
    DeleteMeeting(String),
    DeleteMeetingAudio(String),
    DeleteRecoveryWav(PathBuf),
    DeleteWhisperModel(String),
}

#[derive(Debug, Clone)]
pub enum Message {
    // Window & Lifecycle
    WindowOpened(window::Id),
    WindowCloseRequested(window::Id),
    WindowResized(window::Id, iced::Size),
    SignalShutdown,
    TrayEvent(SimpleTrayEvent),
    ForceQuit,
    Tick,

    // Navigation & Feedback
    SelectView(NavView),
    DismissToast,
    CopyText(String),
    AskConfirm(String, ConfirmAction),
    ConfirmAccept,
    ConfirmCancel,

    // Live page
    RefreshSources,
    SourcesLoaded(AudioInventory),
    LiveSetSource(String),
    LiveSelectInput(ChoiceItem),
    LiveSelectLanguage(ChoiceItem),
    LiveResetLanguage,
    LiveToggleRecord(bool),
    LiveStart,
    LiveStopSession(String, bool),
    LiveRemoveSession(String),
    LiveStopAll(bool),

    // File page
    FileBrowse,
    FilePathsPicked(Vec<PathBuf>),
    FileSelectLanguage(ChoiceItem),
    FileResetLanguage,
    FileToggleSong(bool),
    FileToggleIsolate(bool),
    FileStartQueue,
    FileCancelQueue,
    FileClearFinished,
    FileClearText,

    // Meeting page & ReviewEditor
    MeetingSetFromFile(bool),
    MeetingAddSource,
    MeetingRemoveSource(usize),
    MeetingEditSourceKind(usize, ChoiceItem),
    MeetingEditSourceInput(usize, ChoiceItem),
    MeetingBrowseFiles,
    MeetingFilesPicked(Vec<PathBuf>),
    MeetingRemoveDraftFile(usize),
    MeetingSelectLanguage(ChoiceItem),
    MeetingResetLanguage,
    MeetingEditSpeakers(String),
    MeetingStart,
    MeetingFinish,
    MeetingCancel,
    MeetingPrepareQwen,
    MeetingSelect(String),
    MeetingSetReviewMode(ReviewLayoutMode),
    MeetingToggleFollow,
    MeetingSelectSegment(usize),
    MeetingEditSegmentText(usize, String),
    MeetingSetSegmentSpeaker(usize, ChoiceItem),
    MeetingEditSpeakerName(String, String),
    MeetingCommitSpeakerName(String),
    MeetingSaveDraftsNow,
    MeetingUndo,
    MeetingRedo,
    MeetingToggleRawTranscript,
    MeetingExport(String),
    MeetingExportPathPicked(String, String, Option<PathBuf>),
    MeetingRerunSpeakersChanged(String),
    MeetingRerunDiarization,
    AudioTogglePlay,
    AudioSeekSeconds(f64),

    // History page
    HistoryRefresh,
    HistorySearchChanged(String),
    HistorySelect(String),
    HistoryEditName(String),
    HistoryCommitRename,
    HistorySetProfile(ChoiceItem),
    HistoryGenerateProfile,
    HistoryExport(String),
    HistoryExportPathPicked(String, String, String, Option<PathBuf>),
    HistoryRecoverWav(PathBuf),

    // Settings page
    SettingsSetAdvanced(bool),
    SettingsResetSection(&'static str),
    SettingsEditLanguage(ChoiceItem),
    SettingsEditAudioSource(ChoiceItem),
    SettingsToggleVad(bool),
    SettingsEditHistoryRetention(String),
    SettingsEditMeetingAudioRetention(String),
    SettingsEditDictationActivation(ChoiceItem),
    SettingsEditDictationInsertion(ChoiceItem),
    SettingsEditBeamSize(String),
    SettingsEditVadSilence(String),
    SettingsEditBufferWarn(String),
    SettingsEditChunkMs(String),
    SettingsEditChannels(ChoiceItem),
    SettingsEditSinkName(String),
    SettingsEditSinkKeyword(String),
    SettingsEditServerPort(String),
    SettingsEditBackendInstances(String),
    SettingsTogglePreload(bool),
    SettingsSave,
    SettingsRefreshModels,
    SettingsDownloadModel(String),
    SettingsModelFinished(String, Result<(), String>),

    // Logs & Diagnostics
    LogsRefresh,
    LogsToggleAutoScroll(bool),
    LogsRunDiagnostics,
    DiagnosticsDone(String),

    // Dictation Wayland Portal
    PortalReady(Result<Arc<PortalHub>, String>),
    PortalShortcut(PortalShortcutEvent),

    // Capture-UI verification mode
    CaptureStep(usize),
    CaptureSaved(usize, iced::window::Screenshot),

    // Async result feedback
    AsyncFeedback(Result<String, String>),
}

#[derive(Debug, Clone)]
pub struct CaptureConfig {
    pub output_dir: PathBuf,
    pub populated: bool,
    pub width: u32,
    pub height: u32,
}

pub struct AppState {
    pub controller: Arc<AppController>,
    pub main_window: Option<window::Id>,
    pub view: NavView,
    pub brand_svg: svg::Handle,
    pub tray_handle: Option<SimpleTrayHandle>,
    pub portal_hub: Option<Arc<PortalHub>>,
    pub dictation_activation: DictationActivation,
    pub dictation_overlay: Option<DictationOverlayHandle>,

    // Toast & Confirmation
    pub toast: Option<String>,
    pub confirm_modal: Option<(String, ConfirmAction)>,

    // Audio inventory
    pub inventory: AudioInventory,

    // Live state
    pub live_source: String,
    pub live_selected_input: String,
    pub live_language: String,
    pub live_record_audio: bool,
    pub live_sessions: Vec<LiveSessionSnapshot>,

    // File state
    pub file_selected_paths: Vec<PathBuf>,
    pub file_language: String,
    pub file_song_mode: bool,
    pub file_isolate_vocals: bool,
    pub file_status: String,
    pub file_progress: u32,
    pub file_queue: Vec<FileQueueItem>,
    pub file_text: String,
    pub file_session_id: Option<String>,

    // Meeting state
    pub meeting_from_file: bool,
    pub meeting_sources: Vec<MeetingSourceSpec>,
    pub meeting_draft_files: Vec<PathBuf>,
    pub meeting_language: String,
    pub meeting_num_speakers_text: String,
    pub meeting_runtime: MeetingRuntimeSnapshot,
    pub qwen_status: QwenModelsStatus,
    pub meetings_list: Vec<TranscriptSessionSummary>,
    pub selected_meeting: Option<LoadedMeeting>,
    pub review_mode: ReviewLayoutMode,
    pub review_following: bool,
    pub review_selected_index: usize,
    pub review_draft_edits: BTreeMap<usize, String>,
    pub review_speaker_name_drafts: BTreeMap<String, String>,
    pub review_raw_expanded: bool,
    pub review_rerun_speakers_text: String,
    pub review_draft_status: String,
    pub review_timeline: ReviewTimeline,
    pub review_active_indices: Vec<usize>,
    pub review_audio_available: bool,
    pub audio_playing: bool,
    pub audio_position_s: f64,
    pub audio_duration_s: f64,
    pub review_scroll_id: iced::widget::scrollable::Id,

    // History state
    pub history_query: String,
    pub history_list: Vec<TranscriptSessionSummary>,
    pub selected_history: Option<TranscriptSession>,
    pub history_name_input: String,
    pub history_profile: String,
    pub recovery_wavs: Vec<RecoveryAudioEntry>,

    // Settings draft state
    pub settings_advanced: bool,
    pub settings_draft: Settings,
    pub settings_dirty: bool,
    pub whisper_models: Vec<WhisperModelInfo>,
    pub model_busy: Option<String>,
    pub model_progress: u32,
    pub s_history_retention: String,
    pub s_meeting_retention: String,
    pub s_beam_size: String,
    pub s_vad_silence: String,
    pub s_buffer_warn: String,
    pub s_chunk_ms: String,
    pub s_sink_name: String,
    pub s_sink_keyword: String,
    pub s_server_port: String,
    pub s_backend_instances: String,

    // Logs state
    pub log_text: String,
    pub log_auto_scroll: bool,
    pub diagnostics_text: String,

    // Capture automation
    pub capture: Option<CaptureConfig>,
}

impl AppState {
    pub fn sync_settings_inputs(&mut self) {
        let s = &self.settings_draft;
        self.s_history_retention = s.history_retention_days.to_string();
        self.s_meeting_retention = s.meeting_audio_retention_days.to_string();
        self.s_beam_size = s.beam_size.to_string();
        self.s_vad_silence = s.vad_min_silence_ms.to_string();
        self.s_buffer_warn = s.buffer_warn_threshold.to_string();
        self.s_chunk_ms = s.chunk_ms.to_string();
        self.s_sink_name = s.sink_name.clone().unwrap_or_default();
        self.s_sink_keyword = s.sink_search_keyword.clone();
        self.s_server_port = s.server_port.to_string();
        self.s_backend_instances = s.backend_instances.to_string();
    }

    pub fn refresh_archive_lists(&mut self) {
        self.history_list = self.controller.list_history(&self.history_query, 100);
        self.meetings_list = self.controller.list_meetings(100);
        self.recovery_wavs = self.controller.list_recovery_wavs();
    }

    pub fn open_meeting(&mut self, id: &str) {
        self.selected_meeting = self.controller.get_meeting(id);
        self.review_draft_edits.clear();
        self.review_speaker_name_drafts.clear();
        self.review_selected_index = 0;
        self.review_raw_expanded = false;
        self.review_draft_status = "Tutte le modifiche salvate".to_string();

        if let Some(ref loaded) = self.selected_meeting {
            self.review_rerun_speakers_text = loaded.metadata.num_speakers.to_string();
            for (&idx, txt) in &loaded.review_drafts {
                self.review_draft_edits.insert(idx, txt.clone());
            }
            for (k, v) in &loaded.metadata.speaker_names {
                self.review_speaker_name_drafts.insert(k.clone(), v.clone());
            }
            self.review_timeline = ReviewTimeline::from_intervals(
                loaded
                    .metadata
                    .review_segments
                    .iter()
                    .map(|s| (s.start, s.end)),
            );
            let pb = self.controller.meetings.playback_path(id);
            self.review_audio_available = pb.is_some();
            self.controller.player.load(pb);
            self.audio_playing = false;
            self.audio_position_s = 0.0;
            self.audio_duration_s = self.controller.player.duration_seconds();
        } else {
            self.review_audio_available = false;
            self.controller.player.load(None);
        }
    }
}
