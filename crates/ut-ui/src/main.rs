//! `ultratranscribr` — Native Rust desktop application for UltraTranscribr (Wayland KDE / Intel Arc SYCL).
//!
//! Built on `iced::daemon` (`tiny-skia` software renderer), `suite-ui`, `suite-dbus`, `suite-platform`,
//! `ut-core`, and `ut-infra`.

mod dictation_overlay;
mod state;
mod views;
mod widgets;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iced::keyboard;
use iced::widget::{scrollable, svg};
use iced::window;
use iced::{Element, Size, Subscription, Task, Theme};
use suite_dbus::tray::{SimpleTrayConfig, SimpleTrayEvent, spawn_simple_tray};
use suite_ui::theme::app_theme;
use tokio::sync::mpsc;
use ut_core::constants::{AppMeta, ProcessDefaults};
use ut_core::dictation_activation::{ActivationMode, DictationActivation};
use ut_core::meeting_alignment::ReviewSegment;
use ut_core::models::{ReviewDraftEdit, review_key, session_title};
use ut_core::settings::Settings;
use ut_core::text_dedup::deduplicate_text;
use ut_core::transcript_export::render_export;
use ut_infra::audio::PulseCaptureHandle;
use ut_infra::controller::{AppController, LiveSessionSnapshot, MeetingSourceSpec};
use ut_infra::paths::AppPaths;
use ut_infra::portal_dictation::{PortalHub, PortalShortcutEvent};
use ut_infra::whisper::encode_pcm16_to_wav;

use crate::dictation_overlay::DictationOverlayHandle;
use crate::state::{AppState, CaptureConfig, ConfirmAction, Message, NavView, ReviewLayoutMode};
use crate::widgets::{APP_ICON_SVG, BRAND_WAVEFORM_SVG};

const CAPTURE_PAGES: &[&str] = &[
    "live",
    "file",
    "meeting",
    "history",
    "settings",
    "logs",
    "settings-advanced",
    "meeting-review",
];

struct CliArgs {
    capture: Option<CaptureConfig>,
    start_in_tray: bool,
}

fn parse_cli() -> CliArgs {
    let mut args = std::env::args().skip(1);
    let mut capture_dir: Option<PathBuf> = None;
    let mut populated = false;
    let mut width = 1200u32;
    let mut height = 800u32;
    let mut start_in_tray = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--capture-ui" => {
                if let Some(p) = args.next() {
                    capture_dir = Some(PathBuf::from(p));
                }
            }
            "--populated" => populated = true,
            "--width" => {
                if let Some(v) = args.next()
                    && let Ok(n) = v.parse::<u32>()
                {
                    width = n.max(800);
                }
            }
            "--height" => {
                if let Some(v) = args.next()
                    && let Ok(n) = v.parse::<u32>()
                {
                    height = n.max(600);
                }
            }
            "--start-in-tray" => start_in_tray = true,
            _ => {}
        }
    }

    CliArgs {
        capture: capture_dir.map(|output_dir| CaptureConfig {
            output_dir,
            populated,
            width,
            height,
        }),
        start_in_tray,
    }
}

fn detect_project_root() -> PathBuf {
    if let Ok(env_root) = std::env::var("ULTRATRANSCRIBR_ROOT") {
        let p = PathBuf::from(env_root);
        if p.is_dir() {
            return p;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().skip(1) {
            if anc.join("core/qwen_worker.py").exists() {
                return anc.to_path_buf();
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir()
        && cwd.join("core/qwen_worker.py").exists()
    {
        return cwd;
    }
    PathBuf::from("/home/francesco/Sviluppo/UltraTranscribr")
}

/// Active dictation capture session (lives only while Meta+H dictation is recording).
struct ActiveDictationCapture {
    capture: PulseCaptureHandle,
    samples: Arc<Mutex<Vec<f32>>>,
}

struct RuntimeChannels {
    tray_rx: Mutex<Option<mpsc::UnboundedReceiver<SimpleTrayEvent>>>,
    portal_rx: Mutex<Option<mpsc::UnboundedReceiver<PortalShortcutEvent>>>,
    dictation_capture: Mutex<Option<ActiveDictationCapture>>,
    review_undo: Mutex<Vec<BTreeMap<usize, String>>>,
    review_redo: Mutex<Vec<BTreeMap<usize, String>>>,
    _isolated_tempdir: Mutex<Option<tempfile::TempDir>>,
}

static RUNTIME_EXT: std::sync::OnceLock<RuntimeChannels> = std::sync::OnceLock::new();

fn runtime_ext() -> &'static RuntimeChannels {
    RUNTIME_EXT.get_or_init(|| RuntimeChannels {
        tray_rx: Mutex::new(None),
        portal_rx: Mutex::new(None),
        dictation_capture: Mutex::new(None),
        review_undo: Mutex::new(Vec::new()),
        review_redo: Mutex::new(Vec::new()),
        _isolated_tempdir: Mutex::new(None),
    })
}

fn main() -> iced::Result {
    // §2.3 Strict thread & allocator arena budget BEFORE any threads are spawned.
    // SAFETY: Single-threaded startup in main() before Tokio/iced initialize any worker threads.
    unsafe {
        if std::env::var_os("TOKIO_WORKER_THREADS").is_none() {
            std::env::set_var("TOKIO_WORKER_THREADS", "2");
        }
        if std::env::var_os("RAYON_NUM_THREADS").is_none() {
            std::env::set_var("RAYON_NUM_THREADS", "2");
        }
        if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
            std::env::set_var("MALLOC_ARENA_MAX", "2");
        }
    }

    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    let cli = parse_cli();

    iced::daemon(title, update, view)
        .theme(theme)
        .subscription(subscription)
        .run_with(move || boot(cli))
}

fn title(_state: &AppState, _window: window::Id) -> String {
    format!("{} — v{}", AppMeta::NAME, AppMeta::VERSION)
}

fn theme(_state: &AppState, _window: window::Id) -> Theme {
    app_theme()
}

fn window_settings(width: f32, height: f32) -> window::Settings {
    window::Settings {
        size: Size::new(width.max(1200.0), height.max(800.0)),
        min_size: Some(Size::new(1200.0, 800.0)),
        exit_on_close_request: false,
        platform_specific: window::settings::PlatformSpecific {
            application_id: AppMeta::ID.to_string(),
            ..window::settings::PlatformSpecific::default()
        },
        ..window::Settings::default()
    }
}

fn boot(cli: CliArgs) -> (AppState, Task<Message>) {
    let project_root = detect_project_root();

    let paths = if cli.capture.is_some() {
        let tmp = tempfile::tempdir().expect("isolated capture tempdir");
        let root = tmp.path().to_path_buf();
        if let Ok(mut g) = runtime_ext()._isolated_tempdir.lock() {
            *g = Some(tmp);
        }
        AppPaths::from_roots(root.join("config"), root.join("data"), root.join("cache"))
    } else {
        AppPaths::from_env()
    };

    let controller = AppController::new(paths, project_root);
    let settings = controller.settings();
    let inventory = controller.query_audio_inventory();
    let whisper_models = controller.list_whisper_models();
    let qwen_status = controller.qwen_status();

    let mut fixture_history_id: Option<String> = None;
    let mut fixture_meeting_id: Option<String> = None;

    if let Some(ref cap) = cli.capture
        && cap.populated
    {
        // Populate exact same fixture as `tools/capture_ui.py --populated`
        if let Ok(hid) = controller.history.create_session(
            "file",
            "large-v3",
            "it",
            "file",
            "intervista.wav",
            "completed",
        ) {
            let _ = controller.history.set_name(&hid, "Intervista di prova");
            let _ = controller.history.append_text(
                &hid,
                "Una trascrizione di prova. Il testo originale resta disponibile nella cronologia.\nVerifica delle correzioni e dell’esportazione locale.",
            );
            let _ = controller.history.save_derived_output(
                &hid,
                "clean",
                "Una trascrizione di prova corretta.",
            );
            fixture_history_id = Some(hid);
        }

        if let Ok(mid) =
            controller
                .meetings
                .create("large-v3", "it", "file", "riunione.wav", "file", 2)
        {
            let _ = controller.history.set_name(&mid, "Riunione di prova");
            let _ = controller.history.append_text(
                &mid,
                "Testo originale della riunione. Verifica dei due interlocutori e delle correzioni.",
            );
            let review_segs: Vec<ReviewSegment> = (0..150)
                .map(|i| {
                    let txt = format!(
                        "Segmento {}: verifica della trascrizione e della revisione.",
                        i + 1
                    );
                    ReviewSegment {
                        start: i as f64 * 2.0,
                        end: i as f64 * 2.0 + 1.8,
                        raw_text: txt.clone(),
                        text: txt,
                        speaker_id: Some(format!("SPEAKER_{:02}", i % 2)),
                        speaker_override: None,
                        uncertain: false,
                        speaker_candidates: Vec::new(),
                        alignment: "segment".to_string(),
                        source_segment_index: Some(i as i64),
                        source_word_start: None,
                        source_word_end: None,
                        alignment_warnings: Vec::new(),
                        overlap_speakers: Vec::new(),
                        quality_issues: None,
                        quality_recovery: None,
                        alignment_recovery_text: None,
                    }
                })
                .collect();
            let _ =
                controller
                    .meetings
                    .set_diarization(&mid, Vec::new(), review_segs, None, Some(2));
            let _ = controller
                .meetings
                .set_speaker_name(&mid, "SPEAKER_00", "Francesco");
            let _ = controller
                .meetings
                .set_speaker_name(&mid, "SPEAKER_01", "Maria");
            let _ = controller.meetings.set_status(&mid, "completed", true);
            fixture_meeting_id = Some(mid);
        }

        for i in 0..2 {
            controller.push_fixture_live_session(LiveSessionSnapshot {
                id: format!("fixture-{i}"),
                source: if i == 0 {
                    "microphone".to_string()
                } else {
                    "system".to_string()
                },
                source_path: if i == 0 {
                    "Microfono prova".to_string()
                } else {
                    "Uscita predefinita".to_string()
                },
                model: "large-v3".to_string(),
                language: "it".to_string(),
                status: "completed".to_string(),
                terminal: true,
                text: "Testo della sessione di prova.".to_string(),
                buffer_level: 0,
                queue_wait_ms: 12,
                queue_peak_ms: 24,
                record_audio: false,
            });
        }
    }

    // Spawn native StatusNotifierItem system tray (skipped during `--capture-ui`)
    let tray_handle = if cli.capture.is_none() {
        let (tray_tx, tray_rx) = mpsc::unbounded_channel();
        if let Ok(mut g) = runtime_ext().tray_rx.lock() {
            *g = Some(tray_rx);
        }
        spawn_simple_tray(
            SimpleTrayConfig {
                id: AppMeta::ID.to_string(),
                title: AppMeta::NAME.to_string(),
                tooltip: format!("{} v{}", AppMeta::NAME, AppMeta::VERSION),
                show_label: "Mostra UltraTranscribr".to_string(),
                cancel_label: Some("Ferma attività in corso".to_string()),
                quit_label: "Esci".to_string(),
                icon_svg: Some(APP_ICON_SVG.to_vec()),
            },
            tray_tx,
        )
    } else {
        None
    };

    let (portal_tx, portal_rx) = mpsc::unbounded_channel();
    if let Ok(mut g) = runtime_ext().portal_rx.lock() {
        *g = Some(portal_rx);
    }

    let brand_svg = svg::Handle::from_memory(BRAND_WAVEFORM_SVG.to_vec());
    let dictation_activation = DictationActivation::new(
        ActivationMode::parse(&settings.dictation_activation_mode)
            .unwrap_or(ActivationMode::PushToTalk),
    );
    let live_source = settings.audio_source.clone();
    let default_lang = settings.language.clone();

    let mut state = AppState {
        controller: Arc::clone(&controller),
        main_window: None,
        view: NavView::Live,
        brand_svg,
        tray_handle,
        portal_hub: None,
        dictation_activation,
        dictation_overlay: None,
        toast: None,
        confirm_modal: None,
        inventory,
        live_source,
        live_selected_input: String::new(),
        live_language: default_lang.clone(),
        live_record_audio: false,
        live_sessions: controller.live_sessions_snapshot(),
        file_selected_paths: Vec::new(),
        file_language: default_lang.clone(),
        file_song_mode: false,
        file_isolate_vocals: false,
        file_status: "idle".to_string(),
        file_progress: 0,
        file_queue: Vec::new(),
        file_text: String::new(),
        file_session_id: None,
        meeting_from_file: false,
        meeting_sources: vec![MeetingSourceSpec {
            source: "system".to_string(),
            selected_input: String::new(),
        }],
        meeting_draft_files: Vec::new(),
        meeting_language: default_lang,
        meeting_num_speakers_text: "0".to_string(),
        meeting_runtime: controller.meeting_runtime_snapshot(),
        qwen_status,
        meetings_list: Vec::new(),
        selected_meeting: None,
        review_mode: ReviewLayoutMode::Compact,
        review_following: true,
        review_selected_index: 0,
        review_draft_edits: BTreeMap::new(),
        review_speaker_name_drafts: BTreeMap::new(),
        review_raw_expanded: false,
        review_rerun_speakers_text: "0".to_string(),
        review_draft_status: "Tutte le modifiche salvate".to_string(),
        review_timeline: ut_core::review_timeline::ReviewTimeline::default(),
        review_active_indices: Vec::new(),
        review_audio_available: false,
        audio_playing: false,
        audio_position_s: 0.0,
        audio_duration_s: 0.0,
        review_scroll_id: scrollable::Id::unique(),
        history_query: String::new(),
        history_list: Vec::new(),
        selected_history: None,
        history_name_input: String::new(),
        history_profile: "raw".to_string(),
        recovery_wavs: Vec::new(),
        settings_advanced: false,
        settings_draft: settings.clone(),
        settings_dirty: false,
        whisper_models,
        model_busy: None,
        model_progress: 0,
        s_history_retention: String::new(),
        s_meeting_retention: String::new(),
        s_beam_size: String::new(),
        s_vad_silence: String::new(),
        s_buffer_warn: String::new(),
        s_chunk_ms: String::new(),
        s_sink_name: String::new(),
        s_sink_keyword: String::new(),
        s_server_port: String::new(),
        s_backend_instances: String::new(),
        log_text: controller.log_buffer.format_all(),
        log_auto_scroll: true,
        diagnostics_text: String::new(),
        capture: cli.capture.clone(),
    };
    state.sync_settings_inputs();
    state.refresh_archive_lists();

    if let Some(hid) = fixture_history_id {
        if let Some(sess) = state.controller.get_history_session(&hid) {
            state.history_name_input = session_title(&sess);
            state.selected_history = Some(sess);
        }
    } else if let Some(first) = state.history_list.first().cloned()
        && let Some(sess) = state.controller.get_history_session(&first.id)
    {
        state.history_name_input = session_title(&sess);
        state.selected_history = Some(sess);
    }

    if let Some(mid) = fixture_meeting_id {
        state.open_meeting(&mid);
    }

    let mut tasks = Vec::new();

    if !cli.start_in_tray {
        let (w, h) = if let Some(ref cap) = cli.capture {
            (cap.width as f32, cap.height as f32)
        } else {
            (
                settings.window_width.max(1200) as f32,
                settings.window_height.max(800) as f32,
            )
        };
        let (win_id, open_task) = window::open(window_settings(w, h));
        state.main_window = Some(win_id);
        tasks.push(open_task.map(Message::WindowOpened));
    }

    // Background XDG Portal GlobalShortcuts + RemoteDesktop connection (skipped in capture mode)
    if cli.capture.is_none() {
        let initial_token = controller.portal_state_store.restore_token();
        tasks.push(Task::perform(
            async move {
                let hub = PortalHub::connect(initial_token, portal_tx).await?;
                if let Err(e) = hub.start_global_shortcuts().await {
                    tracing::info!("GlobalShortcuts non attivo: {e}");
                }
                Ok(hub)
            },
            Message::PortalReady,
        ));
    }

    (state, Task::batch(tasks))
}

fn view(state: &AppState, _window: window::Id) -> Element<'_, Message> {
    views::view_shell(state)
}

fn subscription(state: &AppState) -> Subscription<Message> {
    let win_close = window::close_requests().map(Message::WindowCloseRequested);
    let win_resize = window::resize_events().map(|(id, sz)| Message::WindowResized(id, sz));

    let tick_ms = if state.main_window.is_some() || state.controller.is_busy() {
        250
    } else {
        1500
    };
    let tick = iced::time::every(Duration::from_millis(tick_ms)).map(|_| Message::Tick);

    let keys = keyboard::on_key_press(|key, modifiers| {
        if modifiers.control() {
            if let keyboard::Key::Character(ref c) = key {
                match c.as_str() {
                    "1" => return Some(Message::SelectView(NavView::Live)),
                    "2" => return Some(Message::SelectView(NavView::File)),
                    "3" => return Some(Message::SelectView(NavView::Meeting)),
                    "4" => return Some(Message::SelectView(NavView::History)),
                    "5" => return Some(Message::SelectView(NavView::Settings)),
                    "6" => return Some(Message::SelectView(NavView::Logs)),
                    "q" | "Q" => return Some(Message::ForceQuit),
                    "z" | "Z" => {
                        if modifiers.shift() {
                            return Some(Message::MeetingRedo);
                        }
                        return Some(Message::MeetingUndo);
                    }
                    "y" | "Y" => return Some(Message::MeetingRedo),
                    _ => {}
                }
            }
        } else if key == keyboard::Key::Named(keyboard::key::Named::Escape) {
            return Some(Message::ConfirmCancel);
        }
        None
    });

    let sig_sub = Subscription::run(signal_stream);
    let tray_sub = Subscription::run(tray_stream);
    let portal_sub = Subscription::run(portal_stream);

    Subscription::batch([
        win_close, win_resize, tick, keys, sig_sub, tray_sub, portal_sub,
    ])
}

fn signal_stream() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(4, |mut output| async move {
        use iced::futures::SinkExt;
        use tokio::signal::unix::{SignalKind, signal};

        let Ok(mut sigterm) = signal(SignalKind::terminate()) else {
            return;
        };
        let Ok(mut sigint) = signal(SignalKind::interrupt()) else {
            return;
        };

        let mut received_once = false;
        loop {
            tokio::select! {
                _ = sigterm.recv() => {},
                _ = sigint.recv() => {},
            }
            if received_once {
                std::process::exit(130);
            }
            received_once = true;
            let _ = output.send(Message::SignalShutdown).await;
        }
    })
}

fn tray_stream() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(16, |mut output| async move {
        use iced::futures::SinkExt;
        let rx = runtime_ext().tray_rx.lock().ok().and_then(|mut g| g.take());
        let Some(mut rx) = rx else {
            std::future::pending::<()>().await;
            return;
        };
        while let Some(ev) = rx.recv().await {
            let _ = output.send(Message::TrayEvent(ev)).await;
        }
    })
}

fn portal_stream() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(16, |mut output| async move {
        use iced::futures::SinkExt;
        let rx = runtime_ext()
            .portal_rx
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        let Some(mut rx) = rx else {
            std::future::pending::<()>().await;
            return;
        };
        while let Some(ev) = rx.recv().await {
            let _ = output.send(Message::PortalShortcut(ev)).await;
        }
    })
}

fn update(state: &mut AppState, message: Message) -> Task<Message> {
    match message {
        Message::WindowOpened(id) => {
            state.main_window = Some(id);
            if state.capture.is_some() {
                return Task::perform(
                    async {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    },
                    |_| Message::CaptureStep(0),
                );
            }
            Task::none()
        }

        Message::WindowCloseRequested(id) => {
            if state.tray_handle.is_some() && state.capture.is_none() {
                state.main_window = None;
                return window::close(id);
            }
            shutdown_and_exit(state)
        }

        Message::WindowResized(_id, sz) => {
            if state.capture.is_none() {
                let mut cur = state.controller.settings();
                cur.window_width = (sz.width.round() as u32).max(1200);
                cur.window_height = (sz.height.round() as u32).max(800);
                let _ = state.controller.settings_store.save(&cur);
            }
            Task::none()
        }

        Message::SignalShutdown | Message::ForceQuit => shutdown_and_exit(state),

        Message::TrayEvent(ev) => match ev {
            SimpleTrayEvent::ShowWindow => {
                if let Some(id) = state.main_window {
                    window::gain_focus(id)
                } else {
                    let s = state.controller.settings();
                    let w = s.window_width.max(1200) as f32;
                    let h = s.window_height.max(800) as f32;
                    let (id, open_task) = window::open(window_settings(w, h));
                    state.main_window = Some(id);
                    open_task.map(Message::WindowOpened)
                }
            }
            SimpleTrayEvent::CancelOperation => {
                state.controller.stop_all_live(false);
                state.controller.cancel_file_batch();
                state.controller.cancel_meeting();
                state.toast = Some("Attività in corso interrotte.".to_string());
                Task::none()
            }
            SimpleTrayEvent::Quit => shutdown_and_exit(state),
        },

        Message::Tick => {
            state.live_sessions = state.controller.live_sessions_snapshot();
            let (fst, fprog, fq, ftxt, fsid) = state.controller.file_queue_snapshot();
            state.file_status = fst;
            state.file_progress = fprog;
            state.file_queue = fq;
            state.file_text = ftxt;
            state.file_session_id = fsid;

            let prev_m_status = state.meeting_runtime.status.clone();
            state.meeting_runtime = state.controller.meeting_runtime_snapshot();
            if prev_m_status != state.meeting_runtime.status
                && state.meeting_runtime.status == "completed"
            {
                state.refresh_archive_lists();
                let mid = state.meeting_runtime.id.clone();
                if !mid.is_empty() {
                    state.open_meeting(&mid);
                }
            }

            if state.review_audio_available {
                state.audio_playing = state.controller.player.is_playing();
                state.audio_position_s = state.controller.player.position_seconds();
                state.audio_duration_s = state.controller.player.duration_seconds();
                state.review_active_indices = state.review_timeline.at(state.audio_position_s);
            }

            if state.view == NavView::Logs {
                state.log_text = state.controller.log_buffer.format_all();
            }
            Task::none()
        }

        Message::SelectView(v) => {
            state.view = v;
            if matches!(v, NavView::History | NavView::Meeting) {
                state.refresh_archive_lists();
            } else if v == NavView::Logs {
                state.log_text = state.controller.log_buffer.format_all();
            }
            Task::none()
        }

        Message::DismissToast => {
            state.toast = None;
            Task::none()
        }

        Message::CopyText(txt) => {
            state.toast = Some("Copiato negli appunti.".to_string());
            iced::clipboard::write(txt)
        }

        Message::AskConfirm(prompt, action) => {
            state.confirm_modal = Some((prompt, action));
            Task::none()
        }

        Message::ConfirmCancel => {
            state.confirm_modal = None;
            state.toast = None;
            Task::none()
        }

        Message::ConfirmAccept => {
            let Some((_, action)) = state.confirm_modal.take() else {
                return Task::none();
            };
            match action {
                ConfirmAction::DeleteHistorySession(id) => {
                    if let Err(e) = state.controller.history.delete_session(&id) {
                        state.toast = Some(format!("Errore eliminazione: {e}"));
                    } else {
                        if state.selected_history.as_ref().map(|s| s.id.as_str())
                            == Some(id.as_str())
                        {
                            state.selected_history = None;
                            state.history_name_input.clear();
                        }
                        state.refresh_archive_lists();
                        state.toast = Some("Trascrizione eliminata.".to_string());
                    }
                }
                ConfirmAction::DeleteMeeting(id) => {
                    let _ = state.controller.meetings.delete_meeting(&id);
                    if state
                        .selected_meeting
                        .as_ref()
                        .map(|m| m.session.id.as_str())
                        == Some(id.as_str())
                    {
                        state.selected_meeting = None;
                        state.review_audio_available = false;
                        state.controller.player.load(None);
                    }
                    state.refresh_archive_lists();
                    state.toast = Some("Riunione eliminata.".to_string());
                }
                ConfirmAction::DeleteMeetingAudio(id) => {
                    let _ = state.controller.meetings.delete_audio(&id);
                    state.open_meeting(&id);
                    state.toast = Some("Audio della riunione eliminato.".to_string());
                }
                ConfirmAction::DeleteRecoveryWav(path) => {
                    let _ = std::fs::remove_file(&path);
                    state.refresh_archive_lists();
                    state.toast = Some("Audio di recovery eliminato.".to_string());
                }
                ConfirmAction::DeleteWhisperModel(model) => {
                    match state.controller.whisper_models.delete_model(&model) {
                        Ok(_) => {
                            state.whisper_models = state.controller.list_whisper_models();
                            state.toast = Some("Modello eliminato dal disco.".to_string());
                        }
                        Err(e) => state.toast = Some(format!("Errore eliminazione modello: {e}")),
                    }
                }
            }
            Task::none()
        }

        // ---- Live Page ----
        Message::RefreshSources => {
            let ctrl = Arc::clone(&state.controller);
            Task::perform(
                async move {
                    tokio::task::spawn_blocking(move || ctrl.query_audio_inventory())
                        .await
                        .unwrap_or_default()
                },
                Message::SourcesLoaded,
            )
        }

        Message::SourcesLoaded(inv) => {
            state.inventory = inv;
            Task::none()
        }

        Message::LiveSetSource(src) => {
            state.live_source = src;
            state.live_selected_input.clear();
            Task::none()
        }

        Message::LiveSelectInput(choice) => {
            state.live_selected_input = choice.value;
            Task::none()
        }

        Message::LiveSelectLanguage(choice) => {
            state.live_language = choice.value;
            Task::none()
        }

        Message::LiveResetLanguage => {
            state.live_language = state.controller.settings().language;
            Task::none()
        }

        Message::LiveToggleRecord(v) => {
            state.live_record_audio = v;
            Task::none()
        }

        Message::LiveStart => {
            let ctrl = Arc::clone(&state.controller);
            let src = state.live_source.clone();
            let input = state.live_selected_input.clone();
            let lang = state.live_language.clone();
            let rec = state.live_record_audio;
            Task::perform(
                async move {
                    ctrl.start_live_session(src, input, lang, rec)
                        .await
                        .map(|_| "Sessione Live avviata.".to_string())
                },
                Message::AsyncFeedback,
            )
        }

        Message::LiveStopSession(id, drain) => {
            state.controller.stop_live_session(&id, drain);
            state.live_sessions = state.controller.live_sessions_snapshot();
            Task::none()
        }

        Message::LiveRemoveSession(id) => {
            state.controller.remove_live_session(&id);
            state.live_sessions = state.controller.live_sessions_snapshot();
            Task::none()
        }

        Message::LiveStopAll(drain) => {
            state.controller.stop_all_live(drain);
            state.live_sessions = state.controller.live_sessions_snapshot();
            Task::none()
        }

        // ---- File Page ----
        Message::FileBrowse => Task::perform(
            async {
                suite_dbus::open_files_dialog(
                    "Seleziona file audio o video",
                    None,
                    &[(
                        "Audio e Video",
                        &[
                            "wav", "mp3", "flac", "m4a", "ogg", "opus", "aac", "mp4", "mkv",
                            "webm", "mov",
                        ],
                    )],
                )
                .await
            },
            Message::FilePathsPicked,
        ),

        Message::FilePathsPicked(paths) => {
            if !paths.is_empty() {
                state.file_selected_paths = paths;
            }
            Task::none()
        }

        Message::FileSelectLanguage(choice) => {
            state.file_language = choice.value;
            Task::none()
        }

        Message::FileResetLanguage => {
            state.file_language = state.controller.settings().language;
            Task::none()
        }

        Message::FileToggleSong(v) => {
            state.file_song_mode = v;
            if !v {
                state.file_isolate_vocals = false;
            }
            Task::none()
        }

        Message::FileToggleIsolate(v) => {
            state.file_isolate_vocals = v;
            Task::none()
        }

        Message::FileStartQueue => {
            match state.controller.start_file_batch(
                state.file_selected_paths.clone(),
                state.file_language.clone(),
                state.file_song_mode,
                state.file_isolate_vocals,
            ) {
                Ok(()) => state.toast = Some("Coda file avviata.".to_string()),
                Err(e) => state.toast = Some(e),
            }
            Task::none()
        }

        Message::FileCancelQueue => {
            state.controller.cancel_file_batch();
            state.toast = Some("Annullamento coda file richiesto.".to_string());
            Task::none()
        }

        Message::FileClearFinished => {
            state.controller.clear_finished_file_queue();
            Task::none()
        }

        Message::FileClearText => {
            state.controller.clear_file_text();
            state.file_text.clear();
            Task::none()
        }

        // ---- Meeting Page & ReviewEditor ----
        Message::MeetingSetFromFile(v) => {
            state.meeting_from_file = v;
            Task::none()
        }

        Message::MeetingAddSource => {
            if state.meeting_sources.len() < 8 {
                state.meeting_sources.push(MeetingSourceSpec {
                    source: "microphone".to_string(),
                    selected_input: String::new(),
                });
            }
            Task::none()
        }

        Message::MeetingRemoveSource(idx) => {
            if state.meeting_sources.len() > 1 && idx < state.meeting_sources.len() {
                state.meeting_sources.remove(idx);
            }
            Task::none()
        }

        Message::MeetingEditSourceKind(idx, choice) => {
            if let Some(slot) = state.meeting_sources.get_mut(idx) {
                slot.source = choice.value;
                slot.selected_input.clear();
            }
            Task::none()
        }

        Message::MeetingEditSourceInput(idx, choice) => {
            if let Some(slot) = state.meeting_sources.get_mut(idx) {
                slot.selected_input = choice.value;
            }
            Task::none()
        }

        Message::MeetingBrowseFiles => Task::perform(
            async {
                suite_dbus::open_files_dialog(
                    "Seleziona file riunione",
                    None,
                    &[(
                        "Audio e Video",
                        &[
                            "wav", "mp3", "flac", "m4a", "ogg", "opus", "mp4", "mkv", "webm",
                        ],
                    )],
                )
                .await
            },
            Message::MeetingFilesPicked,
        ),

        Message::MeetingFilesPicked(paths) => {
            if !paths.is_empty() {
                state.meeting_draft_files.extend(paths);
            }
            Task::none()
        }

        Message::MeetingRemoveDraftFile(idx) => {
            if idx < state.meeting_draft_files.len() {
                state.meeting_draft_files.remove(idx);
            }
            Task::none()
        }

        Message::MeetingSelectLanguage(choice) => {
            state.meeting_language = choice.value;
            Task::none()
        }

        Message::MeetingResetLanguage => {
            state.meeting_language = state.controller.settings().language;
            Task::none()
        }

        Message::MeetingEditSpeakers(v) => {
            state.meeting_num_speakers_text = v;
            Task::none()
        }

        Message::MeetingStart => {
            let num_spk = state
                .meeting_num_speakers_text
                .trim()
                .parse::<u32>()
                .unwrap_or(0)
                .min(20);
            let res = if state.meeting_from_file {
                if let Some(first) = state.meeting_draft_files.first().cloned() {
                    state.controller.start_meeting_from_file(
                        first,
                        state.meeting_language.clone(),
                        num_spk,
                    )
                } else {
                    Err("Seleziona almeno un file per la riunione.".to_string())
                }
            } else {
                state.controller.start_meeting_realtime(
                    state.meeting_sources.clone(),
                    state.meeting_language.clone(),
                    num_spk,
                )
            };
            match res {
                Ok(_) => state.toast = Some("Riunione avviata.".to_string()),
                Err(e) => state.toast = Some(e),
            }
            Task::none()
        }

        Message::MeetingFinish => {
            if let Err(e) = state.controller.finish_meeting_realtime() {
                state.toast = Some(e);
            } else {
                state.toast = Some("Avvio pipeline trascrizione e diarizzazione...".to_string());
            }
            Task::none()
        }

        Message::MeetingCancel => {
            state.controller.cancel_meeting();
            state.toast = Some("Riunione annullata.".to_string());
            Task::none()
        }

        Message::MeetingPrepareQwen => {
            state.qwen_status = state.controller.qwen_status();
            state.toast = Some(if state.qwen_status.ready {
                "Modelli Qwen e Community-1 già pronti.".to_string()
            } else if !state.qwen_status.error.is_empty() {
                state.qwen_status.error.clone()
            } else {
                format!(
                    "Modelli Qwen/Community-1 non ancora scaricati (~{:.1} GB). Avvia ./install.sh.",
                    state.qwen_status.download_gb
                )
            });
            Task::none()
        }

        Message::MeetingSelect(id) => {
            state.open_meeting(&id);
            if let Ok(mut u) = runtime_ext().review_undo.lock() {
                u.clear();
            }
            if let Ok(mut r) = runtime_ext().review_redo.lock() {
                r.clear();
            }
            state.view = NavView::Meeting;
            Task::none()
        }

        Message::MeetingSetReviewMode(mode) => {
            state.review_mode = mode;
            Task::none()
        }

        Message::MeetingToggleFollow => {
            state.review_following = !state.review_following;
            Task::none()
        }

        Message::MeetingSelectSegment(idx) => {
            state.review_selected_index = idx;
            Task::none()
        }

        Message::MeetingEditSegmentText(idx, text) => {
            if let Ok(mut u) = runtime_ext().review_undo.lock() {
                u.push(state.review_draft_edits.clone());
                if u.len() > 64 {
                    u.remove(0);
                }
            }
            if let Ok(mut r) = runtime_ext().review_redo.lock() {
                r.clear();
            }
            state.review_draft_edits.insert(idx, text);
            state.review_draft_status = "Modifiche locali non salvate".to_string();
            Task::none()
        }

        Message::MeetingSetSegmentSpeaker(idx, choice) => {
            if let Some(ref mut loaded) = state.selected_meeting
                && idx < loaded.metadata.review_segments.len()
            {
                let sid = loaded.session.id.clone();
                match state.controller.meetings.set_review_speaker_override(
                    &sid,
                    idx,
                    &choice.value,
                ) {
                    Ok(()) => {
                        loaded.metadata.review_segments[idx].speaker_override =
                            (!choice.value.is_empty()).then_some(choice.value);
                        state.review_draft_status = "Interlocutore aggiornato".to_string();
                    }
                    Err(e) => state.toast = Some(e),
                }
            }
            Task::none()
        }

        Message::MeetingEditSpeakerName(spk_id, name) => {
            state.review_speaker_name_drafts.insert(spk_id, name);
            Task::none()
        }

        Message::MeetingCommitSpeakerName(spk_id) => {
            if let Some(ref mut loaded) = state.selected_meeting {
                let name = state
                    .review_speaker_name_drafts
                    .get(&spk_id)
                    .cloned()
                    .unwrap_or_default();
                let sid = loaded.session.id.clone();
                if let Err(e) = state
                    .controller
                    .meetings
                    .set_speaker_name(&sid, &spk_id, &name)
                {
                    state.toast = Some(e);
                } else {
                    loaded.metadata.speaker_names.insert(spk_id, name);
                    state.toast = Some("Nome interlocutore salvato.".to_string());
                }
            }
            Task::none()
        }

        Message::MeetingSaveDraftsNow => {
            if let Some(ref mut loaded) = state.selected_meeting {
                let sid = loaded.session.id.clone();
                let mut draft_map = BTreeMap::new();
                for (&idx, txt) in &state.review_draft_edits {
                    if let Some(seg) = loaded.metadata.review_segments.get(idx) {
                        draft_map.insert(
                            idx,
                            ReviewDraftEdit {
                                text: txt.clone(),
                                base_text: seg.text.clone(),
                                review_key: review_key(idx, seg),
                            },
                        );
                    }
                }
                let _ = state.controller.save_meeting_drafts(
                    &sid,
                    &draft_map,
                    "ui",
                    loaded.metadata.review_revision as i64,
                );
                match state
                    .controller
                    .meetings
                    .edit_review_segments(&sid, &state.review_draft_edits)
                {
                    Ok(()) => {
                        state.open_meeting(&sid);
                        state.review_draft_status = "Tutte le modifiche salvate".to_string();
                        state.toast = Some("Revisione salvata.".to_string());
                    }
                    Err(e) => state.toast = Some(e),
                }
            }
            Task::none()
        }

        Message::MeetingUndo => {
            if let Ok(mut u) = runtime_ext().review_undo.lock()
                && let Some(prev) = u.pop()
            {
                if let Ok(mut r) = runtime_ext().review_redo.lock() {
                    r.push(state.review_draft_edits.clone());
                }
                state.review_draft_edits = prev;
                state.review_draft_status = "Modifica annullata (Undo)".to_string();
            }
            Task::none()
        }

        Message::MeetingRedo => {
            if let Ok(mut r) = runtime_ext().review_redo.lock()
                && let Some(next) = r.pop()
            {
                if let Ok(mut u) = runtime_ext().review_undo.lock() {
                    u.push(state.review_draft_edits.clone());
                }
                state.review_draft_edits = next;
                state.review_draft_status = "Modifica ripristinata (Redo)".to_string();
            }
            Task::none()
        }

        Message::MeetingToggleRawTranscript => {
            state.review_raw_expanded = !state.review_raw_expanded;
            Task::none()
        }

        Message::MeetingExport(fmt) => {
            let Some(ref loaded) = state.selected_meeting else {
                return Task::none();
            };
            let sid = loaded.session.id.clone();
            let default_name = format!("riunione-{sid}.{fmt}");
            let fmt_c = fmt.clone();
            Task::perform(
                async move {
                    let path = suite_dbus::save_file_dialog(
                        "Esporta riunione",
                        &default_name,
                        &fmt_c.to_uppercase(),
                        &[fmt_c.as_str()],
                    )
                    .await;
                    (sid, fmt_c, path)
                },
                |(sid, fmt, path)| Message::MeetingExportPathPicked(sid, fmt, path),
            )
        }

        Message::MeetingExportPathPicked(sid, fmt, Some(path)) => {
            match state.controller.meetings.export(&sid, &path, &fmt) {
                Ok(out) => state.toast = Some(format!("Esportato in {}", out.display())),
                Err(e) => state.toast = Some(format!("Errore export: {e}")),
            }
            Task::none()
        }
        Message::MeetingExportPathPicked(_, _, None) => Task::none(),

        Message::MeetingRerunSpeakersChanged(v) => {
            state.review_rerun_speakers_text = v;
            Task::none()
        }

        Message::MeetingRerunDiarization => {
            if let Some(ref loaded) = state.selected_meeting {
                let n = state
                    .review_rerun_speakers_text
                    .trim()
                    .parse::<u32>()
                    .unwrap_or(0)
                    .min(20);
                match state
                    .controller
                    .rerun_meeting_diarization(loaded.session.id.clone(), n)
                {
                    Ok(()) => state.toast = Some("Diarizzazione riavviata.".to_string()),
                    Err(e) => state.toast = Some(e),
                }
            }
            Task::none()
        }

        Message::AudioTogglePlay => {
            if state.controller.player.is_playing() {
                state.controller.player.pause();
            } else {
                state.controller.player.play();
            }
            state.audio_playing = state.controller.player.is_playing();
            Task::none()
        }

        Message::AudioSeekSeconds(sec) => {
            state.controller.player.seek_seconds(sec);
            state.audio_position_s = sec;
            Task::none()
        }

        // ---- History Page ----
        Message::HistoryRefresh => {
            state.refresh_archive_lists();
            Task::none()
        }

        Message::HistorySearchChanged(q) => {
            state.history_query = q;
            state.history_list = state.controller.list_history(&state.history_query, 100);
            Task::none()
        }

        Message::HistorySelect(id) => {
            state.selected_history = state.controller.get_history_session(&id);
            state.history_profile = "raw".to_string();
            if let Some(ref s) = state.selected_history {
                state.history_name_input = session_title(s);
            }
            Task::none()
        }

        Message::HistoryEditName(name) => {
            state.history_name_input = name;
            Task::none()
        }

        Message::HistoryCommitRename => {
            if let Some(ref s) = state.selected_history {
                let id = s.id.clone();
                let new_name = state.history_name_input.trim().to_string();
                match state.controller.history.set_name(&id, &new_name) {
                    Ok(_) => {
                        state.selected_history = state.controller.get_history_session(&id);
                        state.refresh_archive_lists();
                        state.toast = Some("Sessione rinominata.".to_string());
                    }
                    Err(e) => state.toast = Some(format!("Errore rinomina: {e}")),
                }
            }
            Task::none()
        }

        Message::HistorySetProfile(choice) => {
            state.history_profile = choice.value;
            Task::none()
        }

        Message::HistoryGenerateProfile => {
            if let Some(ref s) = state.selected_history {
                let id = s.id.clone();
                match state
                    .controller
                    .generate_postprocess(&id, &state.history_profile)
                {
                    Ok(_) => {
                        state.selected_history = state.controller.get_history_session(&id);
                        state.toast = Some("Profilo generato.".to_string());
                    }
                    Err(e) => state.toast = Some(format!("Errore post-elaborazione: {e}")),
                }
            }
            Task::none()
        }

        Message::HistoryExport(fmt) => {
            let Some(ref s) = state.selected_history else {
                return Task::none();
            };
            let id = s.id.clone();
            let prof = state.history_profile.clone();
            let default_name = format!("trascrizione-{id}.{fmt}");
            let fmt_c = fmt.clone();
            Task::perform(
                async move {
                    let path = suite_dbus::save_file_dialog(
                        "Esporta trascrizione",
                        &default_name,
                        &fmt_c.to_uppercase(),
                        &[fmt_c.as_str()],
                    )
                    .await;
                    (id, prof, fmt_c, path)
                },
                |(id, prof, fmt, path)| Message::HistoryExportPathPicked(id, prof, fmt, path),
            )
        }

        Message::HistoryExportPathPicked(id, prof, fmt, Some(path)) => {
            if let Some(sess) = state.controller.get_history_session(&id) {
                let text_to_save = if prof == "raw" {
                    sess.text.clone()
                } else {
                    sess.derived_outputs
                        .get(&prof)
                        .cloned()
                        .unwrap_or_else(|| sess.text.clone())
                };
                match render_export(&text_to_save, &sess.segments, &fmt)
                    .and_then(|c| std::fs::write(&path, c).map_err(|e| e.to_string()))
                {
                    Ok(()) => state.toast = Some(format!("Esportato in {}", path.display())),
                    Err(e) => state.toast = Some(format!("Errore export: {e}")),
                }
            }
            Task::none()
        }
        Message::HistoryExportPathPicked(_, _, _, None) => Task::none(),

        Message::HistoryRecoverWav(path) => {
            let lang = state.controller.settings().language;
            match state
                .controller
                .start_file_batch(vec![path], lang, false, false)
            {
                Ok(()) => {
                    state.view = NavView::File;
                    state.toast = Some("Recovery WAV accodato per la trascrizione.".to_string());
                }
                Err(e) => state.toast = Some(e),
            }
            Task::none()
        }

        // ---- Settings Page ----
        Message::SettingsSetAdvanced(v) => {
            state.settings_advanced = v;
            Task::none()
        }

        Message::SettingsResetSection(section) => {
            let def = Settings::default();
            let s = &mut state.settings_draft;
            match section {
                "recognition" => {
                    s.model_size = def.model_size;
                    s.language = def.language;
                    s.audio_source = def.audio_source;
                    s.vad_filter = def.vad_filter;
                }
                "history" => {
                    s.history_retention_days = def.history_retention_days;
                    s.meeting_audio_retention_days = def.meeting_audio_retention_days;
                }
                "dictation" => {
                    s.dictation_activation_mode = def.dictation_activation_mode;
                    s.dictation_insertion_mode = def.dictation_insertion_mode;
                }
                "tuning" => {
                    s.beam_size = def.beam_size;
                    s.vad_min_silence_ms = def.vad_min_silence_ms;
                    s.buffer_warn_threshold = def.buffer_warn_threshold;
                }
                "audio" => {
                    s.chunk_ms = def.chunk_ms;
                    s.channels = def.channels;
                    s.sink_name = def.sink_name;
                    s.sink_search_keyword = def.sink_search_keyword;
                }
                "backend" => {
                    s.server_port = def.server_port;
                    s.backend_instances = def.backend_instances;
                    s.preload_model = def.preload_model;
                }
                _ => {}
            }
            state.sync_settings_inputs();
            state.settings_dirty = true;
            Task::none()
        }

        Message::SettingsEditLanguage(c) => {
            state.settings_draft.language = c.value;
            state.settings_dirty = true;
            Task::none()
        }
        Message::SettingsEditAudioSource(c) => {
            state.settings_draft.audio_source = c.value;
            state.settings_dirty = true;
            Task::none()
        }
        Message::SettingsToggleVad(v) => {
            state.settings_draft.vad_filter = v;
            state.settings_dirty = true;
            Task::none()
        }
        Message::SettingsEditHistoryRetention(v) => {
            state.s_history_retention = v.clone();
            if let Ok(n) = v.trim().parse::<u32>() {
                state.settings_draft.history_retention_days = n;
            }
            state.settings_dirty = true;
            Task::none()
        }
        Message::SettingsEditMeetingAudioRetention(v) => {
            state.s_meeting_retention = v.clone();
            if let Ok(n) = v.trim().parse::<u32>() {
                state.settings_draft.meeting_audio_retention_days = n;
            }
            state.settings_dirty = true;
            Task::none()
        }
        Message::SettingsEditDictationActivation(c) => {
            state.settings_draft.dictation_activation_mode = c.value;
            state.settings_dirty = true;
            Task::none()
        }
        Message::SettingsEditDictationInsertion(c) => {
            state.settings_draft.dictation_insertion_mode = c.value;
            state.settings_dirty = true;
            Task::none()
        }
        Message::SettingsEditBeamSize(v) => {
            state.s_beam_size = v.clone();
            if let Ok(n) = v.trim().parse::<u32>() {
                state.settings_draft.beam_size = n;
            }
            state.settings_dirty = true;
            Task::none()
        }
        Message::SettingsEditVadSilence(v) => {
            state.s_vad_silence = v.clone();
            if let Ok(n) = v.trim().parse::<u32>() {
                state.settings_draft.vad_min_silence_ms = n;
            }
            state.settings_dirty = true;
            Task::none()
        }
        Message::SettingsEditBufferWarn(v) => {
            state.s_buffer_warn = v.clone();
            if let Ok(n) = v.trim().parse::<u32>() {
                state.settings_draft.buffer_warn_threshold = n;
            }
            state.settings_dirty = true;
            Task::none()
        }
        Message::SettingsEditChunkMs(v) => {
            state.s_chunk_ms = v.clone();
            if let Ok(n) = v.trim().parse::<u32>() {
                state.settings_draft.chunk_ms = n;
            }
            state.settings_dirty = true;
            Task::none()
        }
        Message::SettingsEditChannels(c) => {
            if let Ok(n) = c.value.parse::<u16>() {
                state.settings_draft.channels = n;
            }
            state.settings_dirty = true;
            Task::none()
        }
        Message::SettingsEditSinkName(v) => {
            state.s_sink_name = v.clone();
            let trimmed = v.trim();
            state.settings_draft.sink_name = (!trimmed.is_empty()).then(|| trimmed.to_string());
            state.settings_dirty = true;
            Task::none()
        }
        Message::SettingsEditSinkKeyword(v) => {
            state.s_sink_keyword = v.clone();
            state.settings_draft.sink_search_keyword = v;
            state.settings_dirty = true;
            Task::none()
        }
        Message::SettingsEditServerPort(v) => {
            state.s_server_port = v.clone();
            if let Ok(n) = v.trim().parse::<u16>() {
                state.settings_draft.server_port = n;
            }
            state.settings_dirty = true;
            Task::none()
        }
        Message::SettingsEditBackendInstances(v) => {
            state.s_backend_instances = v.clone();
            if let Ok(n) = v.trim().parse::<u32>() {
                state.settings_draft.backend_instances = n;
            }
            state.settings_dirty = true;
            Task::none()
        }
        Message::SettingsTogglePreload(v) => {
            state.settings_draft.preload_model = v;
            state.settings_dirty = true;
            Task::none()
        }

        Message::SettingsSave => {
            match state.controller.save_settings(state.settings_draft.clone()) {
                Ok(saved) => {
                    state.settings_draft = saved.clone();
                    state.sync_settings_inputs();
                    state.settings_dirty = false;
                    state.dictation_activation = DictationActivation::new(
                        ActivationMode::parse(&saved.dictation_activation_mode)
                            .unwrap_or(ActivationMode::PushToTalk),
                    );
                    state.toast = Some("Impostazioni salvate.".to_string());
                }
                Err(e) => state.toast = Some(e),
            }
            Task::none()
        }

        Message::SettingsRefreshModels => {
            state.whisper_models = state.controller.list_whisper_models();
            Task::none()
        }

        Message::SettingsDownloadModel(model) => {
            state.model_busy = Some(model.clone());
            state.model_progress = 0;
            let mgr = Arc::clone(&state.controller.whisper_models);
            let m_c = model.clone();
            Task::perform(
                async move {
                    let res = mgr
                        .download_model(&m_c, tokio_util::sync::CancellationToken::new(), |_, _| {})
                        .await
                        .map(|_| ());
                    (m_c, res)
                },
                |(m, res)| Message::SettingsModelFinished(m, res),
            )
        }

        Message::SettingsModelFinished(_model, res) => {
            state.model_busy = None;
            state.model_progress = 0;
            state.whisper_models = state.controller.list_whisper_models();
            match res {
                Ok(()) => state.toast = Some("Modello Whisper scaricato.".to_string()),
                Err(e) => state.toast = Some(format!("Errore download modello: {e}")),
            }
            Task::none()
        }

        // ---- Logs & Diagnostics ----
        Message::LogsRefresh => {
            state.log_text = state.controller.log_buffer.format_all();
            Task::none()
        }

        Message::LogsToggleAutoScroll(v) => {
            state.log_auto_scroll = v;
            Task::none()
        }

        Message::LogsRunDiagnostics => {
            let ctrl = Arc::clone(&state.controller);
            Task::perform(
                async move {
                    tokio::task::spawn_blocking(move || ctrl.run_diagnostics())
                        .await
                        .unwrap_or_else(|e| e.to_string())
                },
                Message::DiagnosticsDone,
            )
        }

        Message::DiagnosticsDone(report) => {
            state.diagnostics_text = report;
            Task::none()
        }

        // ---- Wayland GlobalShortcuts Dictation ----
        Message::PortalReady(Ok(hub)) => {
            state.portal_hub = Some(hub);
            Task::none()
        }
        Message::PortalReady(Err(e)) => {
            tracing::info!("Portal dettatura non disponibile: {e}");
            Task::none()
        }

        Message::PortalShortcut(ev) => match ev {
            PortalShortcutEvent::Pressed => {
                if state.dictation_activation.press() {
                    if state.dictation_activation.snapshot().active {
                        start_dictation(state)
                    } else {
                        finish_dictation(state, false)
                    }
                } else {
                    Task::none()
                }
            }
            PortalShortcutEvent::Released => {
                if state.dictation_activation.release()
                    && !state.dictation_activation.snapshot().active
                {
                    finish_dictation(state, true)
                } else {
                    Task::none()
                }
            }
            PortalShortcutEvent::Ready => Task::none(),
            PortalShortcutEvent::Error(e) => {
                state.toast = Some(format!("Errore portal dettatura: {e}"));
                Task::none()
            }
        },

        // ---- Automated `--capture-ui` verification loop ----
        Message::CaptureStep(idx) => {
            let Some(ref cap) = state.capture else {
                return Task::none();
            };
            let total = if cap.populated {
                CAPTURE_PAGES.len()
            } else {
                CAPTURE_PAGES.len() - 1
            };
            if idx >= total {
                return shutdown_and_exit(state);
            }
            let page = CAPTURE_PAGES[idx];
            match page {
                "live" => state.view = NavView::Live,
                "file" => state.view = NavView::File,
                "meeting" => state.view = NavView::Meeting,
                "history" => state.view = NavView::History,
                "settings" => {
                    state.view = NavView::Settings;
                    state.settings_advanced = false;
                }
                "logs" => state.view = NavView::Logs,
                "settings-advanced" => {
                    state.view = NavView::Settings;
                    state.settings_advanced = true;
                }
                "meeting-review" => {
                    state.view = NavView::Meeting;
                }
                _ => {}
            }
            let Some(win_id) = state.main_window else {
                return shutdown_and_exit(state);
            };
            let scroll_task = if page == "meeting-review" {
                scrollable::scroll_to(
                    state.review_scroll_id.clone(),
                    scrollable::AbsoluteOffset { x: 0.0, y: 660.0 },
                )
            } else {
                Task::none()
            };
            let shot_task = Task::perform(
                async {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                },
                |_| (),
            )
            .then(move |_| {
                window::screenshot(win_id).map(move |shot| Message::CaptureSaved(idx, shot))
            });
            Task::batch([scroll_task, shot_task])
        }

        Message::CaptureSaved(idx, shot) => {
            if let Some(ref cap) = state.capture {
                let _ = std::fs::create_dir_all(&cap.output_dir);
                let page = CAPTURE_PAGES[idx];
                let filename = format!("{page}-{}x{}.png", cap.width, cap.height);
                let out_path = cap.output_dir.join(filename);
                if let Some(sz) = tiny_skia::IntSize::from_wh(shot.size.width, shot.size.height)
                    && let Some(pm) = tiny_skia::Pixmap::from_vec(shot.bytes.to_vec(), sz)
                {
                    let _ = pm.save_png(&out_path);
                    tracing::info!("Captured {}", out_path.display());
                }
            }
            Task::done(Message::CaptureStep(idx + 1))
        }

        Message::AsyncFeedback(res) => {
            match res {
                Ok(msg) if !msg.is_empty() => state.toast = Some(msg),
                Ok(_) => {}
                Err(e) => state.toast = Some(e),
            }
            Task::none()
        }
    }
}

fn start_dictation(state: &mut AppState) -> Task<Message> {
    if state.controller.is_meeting_busy() {
        state.toast = Some("Dettatura non disponibile durante una riunione.".to_string());
        return Task::none();
    }
    state.dictation_overlay = Some(DictationOverlayHandle::show());
    let samples = Arc::new(Mutex::new(Vec::<f32>::new()));
    let samples_cb = Arc::clone(&samples);
    match PulseCaptureHandle::spawn(None, 48_000, ProcessDefaults::SAMPLE_RATE, move |chunk| {
        if let Ok(mut buf) = samples_cb.lock() {
            // Cap at 60 seconds (960_000 samples @ 16 kHz)
            if buf.len() < 960_000 {
                buf.extend_from_slice(&chunk);
            }
        }
    }) {
        Ok(cap) => {
            if let Ok(mut g) = runtime_ext().dictation_capture.lock() {
                *g = Some(ActiveDictationCapture {
                    capture: cap,
                    samples,
                });
            }
        }
        Err(e) => {
            state.dictation_overlay.take();
            state.toast = Some(format!("Errore microfono dettatura: {e}"));
        }
    }
    Task::none()
}

fn finish_dictation(state: &mut AppState, after_release: bool) -> Task<Message> {
    if let Some(overlay) = state.dictation_overlay.take() {
        overlay.hide();
    }
    let active = runtime_ext()
        .dictation_capture
        .lock()
        .ok()
        .and_then(|mut g| g.take());
    let Some(active) = active else {
        return Task::none();
    };
    active.capture.stop();
    let samples = active.samples.lock().map(|g| g.clone()).unwrap_or_default();
    if samples.len() < 3_200 {
        return Task::none();
    }

    let ctrl = Arc::clone(&state.controller);
    let hub = state.portal_hub.clone();
    let lang = ctrl.settings().language;
    Task::perform(
        async move {
            ctrl.ensure_whisper_started(tokio_util::sync::CancellationToken::new())
                .await?;
            let mut pcm16 = Vec::with_capacity(samples.len() * 2);
            ut_core::audio_math::pcm_f32_to_i16_le(&samples, &mut pcm16);
            let wav = encode_pcm16_to_wav(&pcm16, ProcessDefaults::SAMPLE_RATE);
            let resp = ctrl
                .whisper
                .transcribe_wav(
                    wav,
                    Some(&lang),
                    None,
                    false,
                    Duration::from_secs(30),
                    tokio_util::sync::CancellationToken::new(),
                )
                .await?;
            let raw = resp
                .get("text")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let cleaned = deduplicate_text(raw, false);
            if cleaned.is_empty() {
                return Ok(String::new());
            }
            if let Some(hub) = hub
                && let Ok(updated_tok) = hub.paste_text_wayland(&cleaned, after_release).await
                && let Some(tok) = updated_tok
            {
                let _ = ctrl.portal_state_store.set_restore_token(Some(&tok));
            }
            Ok(String::new())
        },
        Message::AsyncFeedback,
    )
}

fn shutdown_and_exit(state: &mut AppState) -> Task<Message> {
    if let Some(overlay) = state.dictation_overlay.take() {
        overlay.hide();
    }
    if let Some(active) = runtime_ext()
        .dictation_capture
        .lock()
        .ok()
        .and_then(|mut g| g.take())
    {
        active.capture.stop();
    }
    state.controller.shutdown();
    if let Some(tray) = state.tray_handle.take() {
        tray.shutdown();
    }
    let hub = state.portal_hub.take();
    if let Some(hub) = hub {
        return Task::perform(
            async move {
                hub.close().await;
            },
            |_| (),
        )
        .then(|_| iced::exit());
    }
    iced::exit()
}
