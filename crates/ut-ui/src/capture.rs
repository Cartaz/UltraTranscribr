//! `--capture-ui DIR [--populated] [--width N] [--height N]`: saves a picture of every page,
//! rendered with isolated sample data.

use std::path::PathBuf;
use std::time::Duration;

use iced::widget::scrollable;
use iced::{Task, window};
use ut_core::meeting_alignment::ReviewSegment;
use ut_infra::controller::{AppController, LiveSessionSnapshot, MeetingBatchJob};
use ut_infra::paths::AppPaths;

use crate::state::{AppState, Message, NavView, ReviewLayoutMode};

const PAGES: &[&str] = &[
    "live",
    "file",
    "meeting",
    "history",
    "settings",
    "logs",
    "settings-advanced",
    "meeting-file",
    "meeting-review",
    "meeting-review-columns",
];

#[derive(Debug, Clone)]
pub enum CaptureMsg {
    Step(usize),
    Saved(usize, window::Screenshot),
}

pub struct Capture {
    pub output_dir: PathBuf,
    pub populated: bool,
    pub width: f32,
    pub height: f32,
    _data: tempfile::TempDir,
}

impl Capture {
    pub fn from_args(args: &[String]) -> Option<Self> {
        let value = |name: &str| {
            let at = args.iter().position(|a| a == name)?;
            args.get(at + 1).cloned()
        };
        let size =
            |name: &str, default: f32| value(name).and_then(|v| v.parse().ok()).unwrap_or(default);
        Some(Self {
            output_dir: value("--capture-ui")?.into(),
            populated: args.iter().any(|a| a == "--populated"),
            width: size("--width", 1200.0),
            height: size("--height", 800.0),
            _data: tempfile::tempdir().ok()?,
        })
    }

    pub fn paths(&self) -> AppPaths {
        let root = self._data.path();
        AppPaths::from_roots(root.join("config"), root.join("data"), root.join("cache"))
    }
}

fn segment(i: usize) -> ReviewSegment {
    let text = if i % 5 == 3 {
        format!(
            "Segmento {}: un intervento più lungo, che occupa diverse righe e serve a verificare \
             che l'altezza di ogni riga segua il testo senza tagliarlo né lasciare spazi vuoti \
             evidenti nella lista degli interventi.",
            i + 1
        )
    } else {
        format!(
            "Segmento {}: verifica della trascrizione e della revisione.",
            i + 1
        )
    };
    ReviewSegment {
        start: i as f64 * 2.0,
        end: i as f64 * 2.0 + 1.8,
        raw_text: text.clone(),
        text,
        speaker_id: Some(format!("SPEAKER_{:02}", i % 2)),
        speaker_override: None,
        uncertain: i == 1,
        speaker_candidates: Vec::new(),
        alignment: "segment".to_string(),
        source_segment_index: Some(i as i64),
        source_word_start: None,
        source_word_end: None,
        alignment_warnings: if i == 2 {
            vec!["degenerate_word_timing".to_string()]
        } else {
            Vec::new()
        },
        overlap_speakers: Vec::new(),
        quality_issues: None,
        quality_recovery: None,
        alignment_recovery_text: None,
    }
}

fn store_samples(ctrl: &AppController) -> Result<(String, String), String> {
    let history = &ctrl.history;
    let file = history.create_session(
        "file",
        "large-v3",
        "it",
        "file",
        "intervista.wav",
        "completed",
    )?;
    history.set_name(&file, "Intervista di prova")?;
    history.append_text(
        &file,
        "Una trascrizione di prova. Il testo originale resta disponibile nella cronologia.\n\
         Verifica delle correzioni e dell’esportazione locale.",
    )?;
    history.append_quality_issues(
        &file,
        &[serde_json::json!({"reason": "uncovered_audio", "start": 61.0, "end": 65.0})],
    )?;
    history.save_derived_output(&file, "clean", "Una trascrizione di prova corretta.")?;

    let meeting = ctrl.meetings.create(
        "cohere-transcribe-2",
        "it",
        "file",
        "riunione.wav",
        "file",
        2,
    )?;
    history.set_name(&meeting, "Riunione di prova")?;
    history.append_text(
        &meeting,
        "Testo originale della riunione. Verifica dei due interlocutori e delle correzioni.",
    )?;
    ctrl.meetings.set_diarization(
        &meeting,
        Vec::new(),
        (0..150).map(segment).collect(),
        None,
        Some(2),
    )?;
    ctrl.meetings
        .set_speaker_name(&meeting, "SPEAKER_00", "Francesca")?;
    ctrl.meetings
        .set_speaker_name(&meeting, "SPEAKER_01", "Mario")?;
    ctrl.meetings.set_status(&meeting, "completed", true)?;
    Ok((file, meeting))
}

fn live_sample(index: usize) -> LiveSessionSnapshot {
    let running = index == 1;
    LiveSessionSnapshot {
        id: format!("prova-{index}"),
        title: if running {
            "Uscita predefinita".to_string()
        } else {
            "Microfono".to_string()
        },
        source: if running { "system" } else { "microphone" }.to_string(),
        source_path: String::new(),
        model: "large-v3".to_string(),
        language: "it".to_string(),
        status: if running { "recording" } else { "completed" }.to_string(),
        terminal: !running,
        text: "Testo della sessione di prova.".to_string(),
        buffer_level: 20,
        pending_audio_s: if running { 4.5 } else { 0.0 },
        spooled_chunks: usize::from(running),
        queue_wait_ms: 12,
        queue_peak_ms: 24,
        record_audio: false,
        error: String::new(),
    }
}

pub fn populate(state: &mut AppState) -> Option<String> {
    let (file, meeting) = store_samples(&state.controller)
        .map_err(|e| tracing::error!("Dati di prova non creati: {e}"))
        .ok()?;
    state.refresh_archive();
    state.select_history(&file, "raw");
    state.live_sessions = (0..2).map(live_sample).collect();
    state.meeting_queue = vec![MeetingBatchJob {
        id: "coda".to_string(),
        path: "/registrazioni/consiglio.mp4".into(),
        language: "it".to_string(),
        num_speakers: 4,
        status: "running".to_string(),
        phase: "diarizing".to_string(),
        transcription_progress: 100,
        diarization_progress: 40,
        session_id: None,
        error: String::new(),
        cancelled: false,
    }];
    Some(meeting)
}

/// `None` when every page is saved.
pub fn update(state: &mut AppState, message: CaptureMsg) -> Option<Task<Message>> {
    let capture = state.capture.as_ref()?;
    match message {
        CaptureMsg::Step(step) => {
            let pages = if capture.populated {
                PAGES
            } else {
                &PAGES[..PAGES.len() - 2]
            };
            let page = *pages.get(step)?;
            let window = state.main_window?;
            let mut scroll = 0.0;
            match page {
                "file" => state.view = NavView::File,
                "meeting" => state.view = NavView::Meeting,
                "history" => {
                    state.view = NavView::History;
                    if let Some(s) = &mut state.history_selected {
                        s.quality_expanded = true;
                    }
                }
                "settings" => state.view = NavView::Settings,
                "logs" => state.view = NavView::Logs,
                "settings-advanced" => {
                    state.view = NavView::Settings;
                    state.settings_advanced = true;
                }
                "meeting-file" => {
                    state.view = NavView::Meeting;
                    state.meeting_from_file = true;
                }
                "meeting-review" => {
                    state.view = NavView::Meeting;
                    scroll = 20_000.0;
                }
                "meeting-review-columns" => {
                    state.review.mode = ReviewLayoutMode::Columns;
                    scroll = 20_000.0;
                }
                _ => state.view = NavView::Live,
            }
            let rows = state.sync_review_rows();
            let scroll = iced::widget::operation::scroll_to(
                state.meeting_scroll.clone(),
                scrollable::AbsoluteOffset { x: 0.0, y: scroll },
            );
            let wait = Task::future(async { tokio::time::sleep(Duration::from_millis(400)).await });
            let shot = wait.then(move |()| {
                window::screenshot(window)
                    .map(move |s| Message::Capture(CaptureMsg::Saved(step, s)))
            });
            // The page scroll runs after the row anchoring, which would otherwise undo it.
            Some(Task::batch([rows.chain(scroll), shot]))
        }
        CaptureMsg::Saved(step, shot) => {
            let _ = std::fs::create_dir_all(&capture.output_dir);
            let name = format!("{}-{}x{}.png", PAGES[step], capture.width, capture.height);
            let path = capture.output_dir.join(name);
            let pixmap = tiny_skia::IntSize::from_wh(shot.size.width, shot.size.height)
                .and_then(|size| tiny_skia::Pixmap::from_vec(shot.rgba.to_vec(), size));
            match pixmap.map(|p| p.save_png(&path)) {
                Some(Ok(())) => println!("{}", path.display()),
                _ => eprintln!("Schermata non salvata: {}", path.display()),
            }
            Some(Task::done(Message::Capture(CaptureMsg::Step(step + 1))))
        }
    }
}
