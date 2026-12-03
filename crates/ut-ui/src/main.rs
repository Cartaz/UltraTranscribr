//! UltraTranscribr desktop application.

#[cfg(feature = "capture")]
mod capture;
mod dictation;
mod dictation_overlay;
mod review;
mod state;
mod update;
mod views;
mod widgets;

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iced::futures::channel::mpsc::Sender;
use iced::widget::{self, svg};
use iced::{Element, Size, Subscription, Task, Theme, keyboard, window};
use suite_dbus::DesktopNotifier;
use suite_dbus::tray::{SimpleTrayConfig, spawn_simple_tray};
use suite_platform::FileLock;
use suite_ui::theme::app_theme;
use tokio::sync::mpsc;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use ut_core::constants::AppMeta;
use ut_infra::controller::{AppController, MeetingSourceSpec};
use ut_infra::paths::AppPaths;
use ut_infra::portal_dictation::PortalHub;

use crate::dictation::DictationUi;
use crate::review::ReviewState;
use crate::state::{
    AppState, Message, NavView, SettingInputs, meeting_language_or_default, source_key,
};
use crate::widgets::{APP_ICON_SVG, BRAND_WAVEFORM_SVG};

const MIN_WINDOW: Size = Size::new(1200.0, 800.0);
const LOG_ROTATE_BYTES: u64 = 2 * 1024 * 1024;

struct Launch {
    paths: AppPaths,
    start_in_tray: bool,
    #[cfg(feature = "capture")]
    capture: Option<capture::Capture>,
}

fn main() -> iced::Result {
    // SAFETY: the process is still single-threaded.
    unsafe {
        for (name, value) in [
            ("TOKIO_WORKER_THREADS", "2"),
            ("RAYON_NUM_THREADS", "2"),
            ("MALLOC_ARENA_MAX", "2"),
        ] {
            if std::env::var_os(name).is_none() {
                std::env::set_var(name, value);
            }
        }
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(feature = "capture")]
    let capture = capture::Capture::from_args(&args);
    #[cfg(feature = "capture")]
    let paths = capture
        .as_ref()
        .map_or_else(AppPaths::from_env, capture::Capture::paths);
    #[cfg(not(feature = "capture"))]
    let paths = AppPaths::from_env();

    if let Some(code) = run_command(&args, &paths) {
        std::process::exit(code);
    }

    let _ = paths.ensure_dirs();
    init_logging(&paths.log_path);
    // Two instances would fight over recordings, audio routes and the shortcut.
    let lock = FileLock::try_acquire(&paths.cache_dir.join("ultratranscribr.lock"));
    let _lock = match lock {
        Ok(lock) => lock,
        Err(e) => {
            tracing::warn!("Avvio annullato: {e}");
            notify_already_running();
            return Ok(());
        }
    };

    let launch = Launch {
        paths,
        start_in_tray: args.iter().any(|a| a == "--start-in-tray"),
        #[cfg(feature = "capture")]
        capture,
    };
    let launch = RefCell::new(Some(launch));
    let boot = move || boot(launch.take().expect("iced boots the program once"));
    iced::daemon(boot, update::update, view)
        .title(title)
        .theme(theme)
        .subscription(subscription)
        .run()
}

/// Headless commands, for the installer and for diagnostics.
fn run_command(args: &[String], paths: &AppPaths) -> Option<i32> {
    let result = match args.first()?.as_str() {
        "--check" if ut_infra::self_check::run(paths) => Ok(()),
        "--check" => Err("Verifica non superata".to_string()),
        "--check-whisper" => ut_infra::self_check::check_whisper().map(|path| println!("{path}")),
        "--prepare-models" => ut_infra::self_check::prepare_models(paths),
        "--dictation-report" => {
            let path = args
                .get(1)
                .map_or_else(|| paths.dictation_metrics_path.clone(), Into::into);
            ut_infra::self_check::dictation_report(&path).map(|report| println!("{report}"))
        }
        "--version" => {
            println!("{} {}", AppMeta::NAME, env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => return None,
    };
    Some(match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e}");
            1
        }
    })
}

fn init_logging(path: &Path) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new("warn,ultratranscribr=info,ut_infra=info")
    });
    let file = open_log(path).map(|file| {
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(Mutex::new(file))
    });
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .with(file)
        .try_init();
}

fn open_log(path: &Path) -> Option<File> {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > LOG_ROTATE_BYTES) {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
    OpenOptions::new().create(true).append(true).open(path).ok()
}

fn notify_already_running() {
    let text = "UltraTranscribr è già in esecuzione: aprilo dall'icona nel vassoio di sistema.";
    eprintln!("{text}");
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    runtime.block_on(async {
        let notifier = DesktopNotifier::new(AppMeta::NAME, AppMeta::ID);
        let _ = notifier.notify(AppMeta::NAME, text, -1).await;
    });
}

fn title(_state: &AppState, _window: window::Id) -> String {
    format!("{} — v{}", AppMeta::NAME, AppMeta::VERSION)
}

fn theme(_state: &AppState, _window: window::Id) -> Theme {
    app_theme()
}

pub fn open_main_window(size: Size) -> (window::Id, Task<window::Id>) {
    window::open(window::Settings {
        size: Size::new(
            size.width.max(MIN_WINDOW.width),
            size.height.max(MIN_WINDOW.height),
        ),
        min_size: Some(MIN_WINDOW),
        exit_on_close_request: false,
        platform_specific: window::settings::PlatformSpecific {
            application_id: AppMeta::ID.to_string(),
            ..window::settings::PlatformSpecific::default()
        },
        ..window::Settings::default()
    })
}

fn receive<T: Send + 'static>(
    rx: mpsc::UnboundedReceiver<T>,
    map: impl Fn(T) -> Message + Send + 'static,
) -> Task<Message> {
    let stream = iced::futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|value| (value, rx))
    });
    Task::run(stream, map)
}

fn boot(launch: Launch) -> (AppState, Task<Message>) {
    let controller = AppController::new(launch.paths, AppPaths::discover_project_root());
    let settings = controller.settings();
    let window_size = Size::new(settings.window_width as f32, settings.window_height as f32);
    let interactive = true;
    #[cfg(feature = "capture")]
    let (window_size, interactive) = match &launch.capture {
        Some(capture) => (Size::new(capture.width, capture.height), false),
        None => (window_size, interactive),
    };

    let (dictation_tx, dictation_rx) = mpsc::unbounded_channel();
    let (injector_tx, injector_rx) = mpsc::unbounded_channel();
    let mut tasks = vec![
        receive(dictation_rx, Message::Dictation),
        receive(injector_rx, Message::Injector),
        Task::done(Message::RefreshSources),
    ];

    let mut tray = None;
    if interactive {
        let (tray_tx, tray_rx) = mpsc::unbounded_channel();
        tray = spawn_simple_tray(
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
        );
        tasks.push(receive(tray_rx, Message::Tray));

        let (portal_tx, portal_rx) = mpsc::unbounded_channel();
        tasks.push(receive(portal_rx, Message::Shortcut));
        tasks.push(Task::perform(
            PortalHub::connect(controller.portal_state_store.restore_token(), portal_tx),
            Message::PortalReady,
        ));
        tasks.push(Task::future(Arc::clone(&controller).preload_backend()).discard());
    }

    let mut settings_inputs = SettingInputs::default();
    settings_inputs.load(&settings);
    let mut state = AppState {
        main_window: None,
        window_size,
        resized_at: None,
        view: NavView::Live,
        brand_svg: svg::Handle::from_memory(BRAND_WAVEFORM_SVG.to_vec()),
        tray,
        closing: false,
        dictation: DictationUi::new(&settings, dictation_tx, injector_tx),
        toast: None,
        confirm: None,
        inventory: Default::default(),
        live_source: source_key(&settings.audio_source),
        live_input: String::new(),
        live_language: settings.language.clone(),
        live_record: settings.live_microphone_recording,
        live_sessions: Vec::new(),
        live_titles: HashMap::new(),
        file_paths: Vec::new(),
        file_language: settings.language.clone(),
        file_song: false,
        file_isolate: false,
        file: Default::default(),
        meeting_from_file: false,
        meeting_sources: vec![MeetingSourceSpec {
            source: "microphone".to_string(),
            selected_input: String::new(),
        }],
        meeting_drafts: Vec::new(),
        meeting_language: meeting_language_or_default(&settings.language),
        meeting_speakers: "0".to_string(),
        meeting_starting: false,
        meeting_runtime: Default::default(),
        meeting_queue: Vec::new(),
        meetings: Vec::new(),
        qwen: controller.qwen_status(),
        review: ReviewState::default(),
        meeting_audio: None,
        meeting_scroll: widget::Id::unique(),
        history_query: String::new(),
        history: Vec::new(),
        history_selected: None,
        recovery: Vec::new(),
        settings_advanced: false,
        settings_draft: settings,
        settings_inputs,
        settings_dirty: false,
        settings_saving: false,
        whisper_models: controller.list_whisper_models(),
        model_operation: None,
        log_text: controller.log_buffer.format_all(),
        log_auto_scroll: true,
        diagnostics: String::new(),
        #[cfg(feature = "capture")]
        capture: launch.capture,
        controller,
    };
    state.refresh_archive();

    #[cfg(feature = "capture")]
    if state.capture.as_ref().is_some_and(|c| c.populated)
        && let Some(meeting) = capture::populate(&mut state)
    {
        tasks.push(update::open_meeting(&mut state, &meeting));
        state.toast = None;
    }

    if !launch.start_in_tray || state.tray.is_none() {
        let (id, open) = open_main_window(state.window_size);
        state.main_window = Some(id);
        tasks.push(open.map(Message::WindowOpened));
    }
    (state, Task::batch(tasks))
}

fn view(state: &AppState, _window: window::Id) -> Element<'_, Message> {
    views::view_shell(state)
}

fn subscription(state: &AppState) -> Subscription<Message> {
    let tick_ms = match state.main_window {
        Some(_) if state.controller.player.is_playing() => 100,
        Some(_) => 250,
        None => 1500,
    };
    let mut subscriptions = vec![
        window::close_requests().map(Message::WindowCloseRequested),
        window::resize_events().map(|(_, size)| Message::WindowResized(size)),
        keyboard::listen().filter_map(shortcut),
        Subscription::run(termination_signals),
    ];
    if !state.is_capturing_ui() {
        subscriptions
            .push(iced::time::every(Duration::from_millis(tick_ms)).map(|_| Message::Tick));
    }
    Subscription::batch(subscriptions)
}

fn shortcut(event: keyboard::Event) -> Option<Message> {
    use crate::review::ReviewMsg;
    let keyboard::Event::KeyPressed { key, modifiers, .. } = event else {
        return None;
    };
    if key == keyboard::Key::Named(keyboard::key::Named::Escape) {
        return Some(Message::Escape);
    }
    let keyboard::Key::Character(c) = key else {
        return None;
    };
    if !modifiers.control() {
        return None;
    }
    Some(match c.to_lowercase().as_str() {
        "1" => Message::SelectView(NavView::Live),
        "2" => Message::SelectView(NavView::File),
        "3" => Message::SelectView(NavView::Meeting),
        "4" => Message::SelectView(NavView::History),
        "5" => Message::SelectView(NavView::Settings),
        "6" => Message::SelectView(NavView::Logs),
        "q" => Message::Quit,
        "z" if modifiers.shift() => Message::Review(ReviewMsg::Redo),
        "z" => Message::Review(ReviewMsg::Undo),
        "y" => Message::Review(ReviewMsg::Redo),
        _ => return None,
    })
}

/// The first SIGTERM/SIGINT asks for an orderly stop, the second one forces it.
fn termination_signals() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(1, |mut output: Sender<Message>| async move {
        use iced::futures::SinkExt;
        use tokio::signal::unix::{SignalKind, signal};

        let (Ok(mut term), Ok(mut int)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::interrupt()),
        ) else {
            return;
        };
        let mut requested = false;
        loop {
            tokio::select! {
                _ = term.recv() => {},
                _ = int.recv() => {},
            }
            if requested {
                std::process::exit(130);
            }
            requested = true;
            let _ = output.send(Message::Terminate).await;
        }
    })
}
