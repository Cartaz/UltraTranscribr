//! State transitions.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::{Size, Task, window};
use suite_dbus::tray::SimpleTrayEvent;
use suite_platform::atomic_write_bytes;
use ut_core::settings::Settings;
use ut_core::transcript_export::render_export;
use ut_infra::controller::{FileRequest, MeetingBatchEntry, MeetingSourceSpec};
use ut_infra::portal_dictation::{InjectorEvent, PortalShortcutEvent};

use crate::open_main_window;
use crate::review::{ReviewEffect, ReviewMsg, background};
use crate::state::{
    AppState, ConfirmAction, MAX_MEETING_SOURCES, MeetingDraft, Message, NavView, PlayerMsg,
    PlayerTarget, SettingChoice, SettingToggle, SettingsMsg, is_recovered,
    meeting_language_or_default, parse_speakers, source_key,
};

const MEDIA_EXTENSIONS: &[&str] = &[
    "wav", "mp3", "flac", "m4a", "ogg", "opus", "aac", "wma", "mp4", "mkv", "webm", "mov", "avi",
];
const RESIZE_SETTLE: Duration = Duration::from_millis(500);
const SETTINGS_PENDING: &str = "Salva le impostazioni modificate prima di avviare un'attività.";

pub fn update(state: &mut AppState, message: Message) -> Task<Message> {
    let task = handle(state, message);
    if state.view == NavView::Meeting {
        return Task::batch([task, state.sync_review_rows()]);
    }
    task
}

fn handle(state: &mut AppState, message: Message) -> Task<Message> {
    match message {
        Message::WindowOpened(id) => {
            state.main_window = Some(id);
            #[cfg(feature = "capture")]
            if state.capture.is_some() {
                return Task::done(Message::Capture(crate::capture::CaptureMsg::Step(0)));
            }
            Task::none()
        }
        Message::WindowCloseRequested(id) => {
            if state.tray.is_some() {
                state.main_window = None;
                return window::close(id);
            }
            request_quit(state)
        }
        Message::WindowResized(size) => {
            state.window_size = size;
            state.resized_at = Some(Instant::now());
            Task::none()
        }
        Message::Tray(event) => match event {
            SimpleTrayEvent::ShowWindow => show_window(state),
            SimpleTrayEvent::CancelOperation => {
                cancel_everything(state);
                Task::none()
            }
            SimpleTrayEvent::Quit => request_quit(state),
        },
        Message::Quit => request_quit(state),
        Message::Terminate => shut_down(state),
        Message::ShutdownDone => iced::exit(),
        Message::Tick => tick(state),

        Message::SelectView(view) => {
            state.view = view;
            match view {
                NavView::History | NavView::Meeting => {
                    state.refresh_archive();
                    if view == NavView::Meeting {
                        state.meeting_models = state.controller.refresh_meeting_models_status();
                    }
                }
                NavView::Logs => state.log_text = state.controller.log_buffer.format_all(),
                NavView::Live => return Task::done(Message::RefreshSources),
                NavView::Settings => {
                    state.asr_models = state.controller.list_asr_models();
                }
                NavView::File => {}
            }
            Task::none()
        }
        Message::DismissToast => {
            state.toast = None;
            Task::none()
        }
        Message::Copy(text) => {
            state.notify_done("Copiato negli appunti.");
            iced::clipboard::write(text)
        }
        Message::AskConfirm(prompt, action) => {
            state.confirm = Some((prompt, action));
            Task::none()
        }
        Message::Escape => {
            state.confirm = None;
            state.toast = None;
            Task::none()
        }
        Message::ConfirmAccept => match state.confirm.take() {
            Some((_, action)) => confirmed(state, action),
            None => Task::none(),
        },

        Message::RefreshSources => {
            let ctrl = Arc::clone(&state.controller);
            background(
                move || ctrl.query_audio_inventory(),
                |r| Message::SourcesLoaded(r.unwrap_or_default()),
            )
        }
        Message::SourcesLoaded(inventory) => {
            state.inventory = inventory;
            state.revalidate_inputs();
            Task::none()
        }

        Message::LiveSetSource(source) => {
            state.live_source = source;
            state.live_input = state.valid_input(source, "");
            Task::none()
        }
        Message::LiveSelectInput(choice) => {
            state.live_input = choice.value;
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
        Message::LiveToggleRecord(record) => {
            state.live_record = record;
            state.settings_draft.live_microphone_recording = record;
            let stored = Settings {
                live_microphone_recording: record,
                ..state.controller.settings()
            };
            let result = state.controller.save_settings(stored).map(|_| ());
            state.report(result);
            Task::none()
        }
        Message::LiveStart => {
            if state.settings_dirty {
                state.notify(SETTINGS_PENDING);
                return Task::none();
            }
            let record = state.live_record && state.live_source == "microphone";
            let result = state
                .controller
                .start_live_session(
                    state.live_source,
                    &state.live_input,
                    &state.live_language,
                    record,
                )
                .map(|_| ());
            state.report(result);
            state.live_sessions = state.controller.live_sessions_snapshot();
            Task::none()
        }
        Message::LiveStop(id, drain) => {
            state.controller.stop_live_session(&id, drain);
            state.live_sessions = state.controller.live_sessions_snapshot();
            Task::none()
        }
        Message::LiveStopAll(drain) => {
            state.controller.stop_all_live(drain);
            state.live_sessions = state.controller.live_sessions_snapshot();
            Task::none()
        }
        Message::LiveRemove(id) => {
            state.controller.remove_live_session(&id);
            state.live_titles.remove(&id);
            state.live_sessions = state.controller.live_sessions_snapshot();
            Task::none()
        }
        Message::LiveEditTitle(id, title) => {
            state.live_titles.insert(id, title);
            Task::none()
        }
        Message::LiveCommitTitle(id) => {
            if let Some(title) = state.live_titles.remove(&id) {
                let result = state.controller.rename_session(&id, &title).map(|_| ());
                state.report(result);
                state.live_sessions = state.controller.live_sessions_snapshot();
            }
            Task::none()
        }

        Message::FileBrowse => pick_media("Seleziona file audio o video", Message::FilePicked),
        Message::FilePicked(paths) => {
            if !paths.is_empty() {
                state.file_paths = paths;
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
        Message::FileToggleSong(song) => {
            state.file_song = song;
            state.file_isolate &= song;
            Task::none()
        }
        Message::FileToggleIsolate(isolate) => {
            state.file_isolate = isolate;
            Task::none()
        }
        Message::FileEnqueue => {
            if state.settings_dirty {
                state.notify(SETTINGS_PENDING);
                return Task::none();
            }
            match state.controller.start_file_batch(FileRequest {
                paths: state.file_paths.clone(),
                language: state.file_language.clone(),
                song_mode: state.file_song,
                isolate_vocals: state.file_isolate,
            }) {
                Ok(()) => state.file_paths.clear(),
                Err(e) => state.notify(e),
            }
            state.file = state.controller.file_snapshot();
            Task::none()
        }
        Message::FileCancel => {
            state.controller.cancel_file_batch();
            Task::none()
        }
        Message::FileRemove(id) => {
            state.controller.remove_queued_file(&id);
            state.file = state.controller.file_snapshot();
            Task::none()
        }
        Message::FileClearFinished => {
            state.controller.clear_finished_file_queue();
            state.file = state.controller.file_snapshot();
            Task::none()
        }
        Message::FileClearText => {
            state.controller.clear_file_text();
            state.file = state.controller.file_snapshot();
            Task::none()
        }

        Message::MeetingSetFromFile(from_file) => {
            state.meeting_from_file = from_file;
            Task::none()
        }
        Message::MeetingAddSource => {
            if state.meeting_sources.len() < MAX_MEETING_SOURCES {
                state.meeting_sources.push(MeetingSourceSpec {
                    source: "microphone".to_string(),
                    selected_input: String::new(),
                });
            }
            Task::none()
        }
        Message::MeetingRemoveSource(index) => {
            if state.meeting_sources.len() > 1 && index < state.meeting_sources.len() {
                state.meeting_sources.remove(index);
            }
            Task::none()
        }
        Message::MeetingSourceKind(index, choice) => {
            let input = state.valid_input(&choice.value, "");
            if let Some(spec) = state.meeting_sources.get_mut(index) {
                spec.source = choice.value;
                spec.selected_input = input;
            }
            Task::none()
        }
        Message::MeetingSourceInput(index, choice) => {
            if let Some(spec) = state.meeting_sources.get_mut(index) {
                spec.selected_input = choice.value;
            }
            Task::none()
        }
        Message::MeetingBrowse => pick_media("Seleziona registrazioni", Message::MeetingPicked),
        Message::MeetingPicked(paths) => {
            for path in paths {
                if !state.meeting_drafts.iter().any(|d| d.path == path) {
                    state.meeting_drafts.push(MeetingDraft {
                        path,
                        language: state.meeting_language.clone(),
                        speakers: state.meeting_speakers.clone(),
                    });
                }
            }
            Task::none()
        }
        Message::MeetingDraftLanguage(index, choice) => {
            if let Some(draft) = state.meeting_drafts.get_mut(index) {
                draft.language = choice.value;
            }
            Task::none()
        }
        Message::MeetingDraftSpeakers(index, speakers) => {
            if let Some(draft) = state.meeting_drafts.get_mut(index) {
                draft.speakers = speakers;
            }
            Task::none()
        }
        Message::MeetingRemoveDraft(index) => {
            if index < state.meeting_drafts.len() {
                state.meeting_drafts.remove(index);
            }
            Task::none()
        }
        Message::MeetingSelectLanguage(choice) => {
            state.meeting_language = choice.value;
            Task::none()
        }
        Message::MeetingResetLanguage => {
            state.meeting_language =
                meeting_language_or_default(&state.controller.settings().language);
            Task::none()
        }
        Message::MeetingEditSpeakers(speakers) => {
            state.meeting_speakers = speakers;
            Task::none()
        }
        Message::MeetingStart => start_meeting(state),
        Message::MeetingStarted(result) => {
            state.meeting_starting = false;
            state.report(result);
            Task::none()
        }
        Message::MeetingFinish => {
            let result = state.controller.finish_meeting_realtime();
            state.report(result);
            Task::none()
        }
        Message::MeetingCancel => {
            let ctrl = &state.controller;
            if ctrl.is_batch_busy() {
                ctrl.cancel_meeting_batch();
            } else {
                ctrl.cancel_meeting();
            }
            Task::none()
        }
        Message::MeetingModelsPrepare => {
            let result = state.controller.prepare_meeting_models();
            state.report(result);
            state.meeting_models = state.controller.meeting_models_status();
            Task::none()
        }
        Message::MeetingModelsCancel => {
            state.controller.cancel_meeting_models_preparation();
            Task::none()
        }
        Message::BatchCancelJob(id) => {
            state.controller.cancel_meeting_job(&id);
            state.meeting_queue = state.controller.meeting_batch_snapshot();
            Task::none()
        }
        Message::BatchCancel => {
            state.controller.cancel_meeting_batch();
            state.meeting_queue = state.controller.meeting_batch_snapshot();
            Task::none()
        }
        Message::BatchClear => {
            state.controller.clear_finished_meetings();
            state.meeting_queue = state.controller.meeting_batch_snapshot();
            Task::none()
        }
        Message::MeetingSelect(id) => {
            state.view = NavView::Meeting;
            if state.review.id() == Some(id.as_str()) && !state.review.is_settled() {
                // Staying here withdraws a switch still waiting for the save and any other
                // meeting being read; a re-read of this one (it finished processing) goes on.
                state.review.cancel_pending_open();
                if state.meeting_load.pending_id() != Some(id.as_str()) {
                    state.meeting_load.cancel();
                }
                return Task::none();
            }
            // This choice replaces any meeting still being read (a new read of the same one
            // keeps its reason).
            let ctrl = Arc::clone(&state.controller);
            match state.review.request_open(&id, &ctrl) {
                Some(saving) => {
                    state.meeting_load.cancel();
                    saving
                }
                None => open_meeting(state, &id),
            }
        }
        Message::MeetingLoaded(seq, id, result) => {
            let Some(start) = state.meeting_load.finish(seq) else {
                return Task::none();
            };
            let (loaded, doubtful) = match result {
                Ok(read) => read,
                Err(e) => {
                    state.notify(format!("Lettura della riunione non riuscita: {e}"));
                    return Task::none();
                }
            };
            let same = state.review.id() == Some(id.as_str());
            if state.review.is_settled() {
                if same && state.review.generation() != start.generation {
                    // A write landed while reading: the copy read is older than the screen.
                    return read_meeting(state, &id, start.refresh);
                }
                return apply_loaded_meeting(state, &id, loaded, doubtful);
            }
            // Something was typed while the meeting was read: it must not be discarded.
            let ctrl = Arc::clone(&state.controller);
            if same && start.refresh {
                // The segments being edited no longer exist: the edits become drafts.
                reload_unsettled(state, &id)
            } else if same {
                // The meeting is on screen and being edited: the copy read adds nothing.
                Task::none()
            } else {
                state
                    .review
                    .request_open(&id, &ctrl)
                    .unwrap_or_else(|| apply_loaded_meeting(state, &id, loaded, doubtful))
            }
        }
        Message::Review(message) => review(state, message),
        Message::Player(target, message) => {
            player(state, target, message);
            Task::none()
        }

        Message::MeetingAudio(id, path) => {
            if state.review.id() == Some(id.as_str()) {
                state.meeting_audio = path;
                if !state.player_owns(PlayerTarget::Meeting) {
                    state.controller.player.load(state.meeting_audio.clone());
                }
            }
            Task::none()
        }
        Message::ArchiveRefresh => {
            state.refresh_archive();
            Task::none()
        }
        Message::HistorySearch(query) => {
            state.history_query = query;
            state.refresh_archive();
            Task::none()
        }
        Message::HistorySelect(id) => {
            state.select_history(&id, "raw");
            if !state.controller.player.is_playing() {
                state
                    .controller
                    .player
                    .load(state.player_path(PlayerTarget::History));
            }
            Task::none()
        }
        Message::HistoryEditName(name) => {
            if let Some(selected) = &mut state.history_selected {
                selected.name_input = name;
            }
            Task::none()
        }
        Message::HistoryRename => {
            if let Some(selected) = &state.history_selected {
                let (id, profile) = (selected.session.id.clone(), selected.profile.clone());
                match state
                    .controller
                    .rename_session(&id, selected.name_input.trim())
                {
                    Ok(_) => {
                        state.select_history(&id, &profile);
                        state.refresh_archive();
                        state.notify_done("Sessione rinominata.");
                    }
                    Err(e) => state.notify(e),
                }
            }
            Task::none()
        }
        Message::HistorySetProfile(choice) => {
            if let Some(selected) = &mut state.history_selected {
                selected.profile = choice.value;
            }
            Task::none()
        }
        Message::HistoryGenerate => {
            if let Some(selected) = &state.history_selected {
                let (id, profile) = (selected.session.id.clone(), selected.profile.clone());
                match state.controller.generate_postprocess(&id, &profile) {
                    Ok(_) => state.select_history(&id, &profile),
                    Err(e) => state.notify(e),
                }
            }
            Task::none()
        }
        Message::HistoryToggleQuality => {
            if let Some(selected) = &mut state.history_selected {
                selected.quality_expanded = !selected.quality_expanded;
            }
            Task::none()
        }
        Message::HistoryExport(format) => {
            let Some(selected) = &state.history_selected else {
                return Task::none();
            };
            let (id, profile) = (selected.session.id.clone(), selected.profile.clone());
            let name = export_name(&selected.name_input, &id, format);
            Task::perform(save_dialog(name, format), move |path| {
                Message::HistoryExportPicked(id.clone(), profile.clone(), format, path)
            })
        }
        Message::HistoryExportPicked(id, profile, format, path) => {
            if let Some(path) = path {
                let result = export_history(state, &id, &profile, format, &path);
                exported(state, result);
            }
            Task::none()
        }
        Message::HistoryRecover(path) => {
            let language = state.controller.settings().language;
            match state.controller.transcribe_recovery(&path, &language) {
                Ok(()) => state.view = NavView::File,
                Err(e) => state.notify(e),
            }
            Task::none()
        }

        Message::Settings(message) => settings(state, message),

        Message::LogsRefresh => {
            state.log_text = state.controller.log_buffer.format_all();
            Task::none()
        }
        Message::LogsAutoScroll(enabled) => {
            state.log_auto_scroll = enabled;
            Task::none()
        }
        Message::LogsRunDiagnostics => {
            let ctrl = Arc::clone(&state.controller);
            background(
                move || ctrl.run_diagnostics(),
                |r| Message::DiagnosticsDone(r.unwrap_or_else(|e| e)),
            )
        }
        Message::DiagnosticsDone(report) => {
            state.diagnostics = report;
            Task::none()
        }

        Message::PortalReady(Ok(hub)) => {
            state.dictation.attach(Arc::clone(&hub));
            Task::perform(
                async move { hub.start_global_shortcuts().await },
                Message::ShortcutsReady,
            )
        }
        Message::PortalReady(Err(e)) | Message::ShortcutsReady(Err(e)) => {
            state
                .controller
                .error(&format!("Dettatura non disponibile: {e}"));
            Task::none()
        }
        Message::ShortcutsReady(Ok(())) => {
            state.controller.info("Scorciatoia di dettatura registrata");
            Task::none()
        }
        Message::Shortcut(event) => {
            if matches!(event, PortalShortcutEvent::Lost) {
                state
                    .controller
                    .error("Scorciatoia di dettatura chiusa dal desktop: riavvia l'applicazione.");
                state.notify(
                    "La scorciatoia di dettatura è stata chiusa dal desktop: riavvia UltraTranscribr.",
                );
            }
            if state.closing {
                return Task::none();
            }
            let ctrl = Arc::clone(&state.controller);
            match state.dictation.shortcut(&event, &ctrl) {
                Ok(()) => Task::none(),
                Err(e) => {
                    ctrl.error(&e);
                    state.notify(e.clone());
                    state.dictation.show_error(&e)
                }
            }
        }
        Message::Dictation(event) => {
            let ctrl = Arc::clone(&state.controller);
            state.dictation.event(event, &ctrl)
        }
        Message::Injector(event) => match event {
            InjectorEvent::Inserted(text) => {
                state.dictation.inserted();
                state.controller.dictation_text_inserted(&text);
                Task::none()
            }
            InjectorEvent::Token(token) => {
                let stored = state
                    .controller
                    .portal_state_store
                    .set_restore_token(token.as_deref());
                if let Err(e) = stored {
                    state
                        .controller
                        .error(&format!("Permesso tastiera non salvato: {e}"));
                }
                Task::none()
            }
            InjectorEvent::Error(e) => {
                state.controller.error(&format!("Inserimento testo: {e}"));
                state.notify(e.clone());
                state.dictation.insertion_failed(&e)
            }
        },
        Message::OverlayExpired(seq) => {
            state.dictation.overlay_expired(seq);
            Task::none()
        }

        #[cfg(feature = "capture")]
        Message::Capture(message) => match crate::capture::update(state, message) {
            Some(task) => task,
            None => shut_down(state),
        },
    }
}

// ---- Lifecycle ----

fn show_window(state: &mut AppState) -> Task<Message> {
    if let Some(id) = state.main_window {
        return window::gain_focus(id);
    }
    let settings = state.controller.settings();
    let size = Size::new(settings.window_width as f32, settings.window_height as f32);
    let (id, open) = open_main_window(size);
    state.main_window = Some(id);
    open.map(Message::WindowOpened)
}

fn cancel_everything(state: &mut AppState) {
    let ctrl = Arc::clone(&state.controller);
    state.dictation.abort(&ctrl);
    ctrl.stop_all_live(false);
    ctrl.cancel_file_batch();
    ctrl.cancel_meeting_batch();
    ctrl.cancel_meeting();
    state.notify("Attività in corso interrotte.");
}

fn request_quit(state: &mut AppState) -> Task<Message> {
    let Some(busy) = state.controller.busy_summary() else {
        return shut_down(state);
    };
    state.confirm = Some((
        format!("Chiudere UltraTranscribr? In corso: {busy}."),
        ConfirmAction::Quit,
    ));
    show_window(state)
}

fn shut_down(state: &mut AppState) -> Task<Message> {
    if state.closing {
        return Task::none();
    }
    state.closing = true;
    let ctrl = Arc::clone(&state.controller);
    if let Err(e) = state.review.flush(&ctrl) {
        // The drafts written while typing are recovered when the meeting is opened again.
        ctrl.error(&format!("Revisione non salvata alla chiusura: {e}"));
    }
    save_window_size(state);
    let hub = state.dictation.hub.take();
    state.dictation.close();
    let tray = state.tray.take();
    Task::future(async move {
        let stopped = Arc::clone(&ctrl);
        let _ = tokio::task::spawn_blocking(move || stopped.shutdown()).await;
        if let Some(hub) = hub {
            let _ = tokio::time::timeout(Duration::from_secs(2), hub.close()).await;
        }
        if let Some(tray) = tray {
            tray.shutdown();
        }
        Message::ShutdownDone
    })
}

fn save_window_size(state: &mut AppState) {
    if state.resized_at.take().is_some() && !state.is_capturing_ui() {
        let size = state.window_size;
        state
            .controller
            .save_window_size(size.width.round() as u32, size.height.round() as u32);
    }
}

fn tick(state: &mut AppState) -> Task<Message> {
    if state.closing {
        return Task::none();
    }
    let ctrl = Arc::clone(&state.controller);
    if state
        .resized_at
        .is_some_and(|t| t.elapsed() >= RESIZE_SETTLE)
    {
        save_window_size(state);
    }
    state.expire_toast(Instant::now());
    let notifications = ctrl.take_notifications();
    if !notifications.is_empty() {
        state.notify(notifications.join(" · "));
        state.refresh_archive();
    }
    state.live_sessions = ctrl.live_sessions_snapshot();
    state.file = ctrl.file_snapshot();
    state.meeting_queue = ctrl.meeting_batch_snapshot();
    state.meeting_models = ctrl.meeting_models_status();
    let operation = ctrl.model_operation();
    if operation.is_some() != state.model_operation.is_some() {
        state.asr_models = ctrl.list_asr_models();
    }
    state.model_operation = operation;
    if state.view == NavView::Logs {
        state.log_text = ctrl.log_buffer.format_all();
    }

    let mut tasks = Vec::new();
    let runtime = ctrl.meeting_runtime_snapshot();
    let ended = runtime.status != state.meeting_runtime.status
        && matches!(
            runtime.status.as_str(),
            "completed" | "error" | "cancelled" | "interrupted"
        );
    let completed = ended && runtime.status == "completed";
    let id = runtime.id.clone();
    state.meeting_runtime = runtime;
    if ended {
        state.refresh_archive();
        // A finished meeting never takes the place of a review being edited or opened.
        let free = state
            .meeting_load
            .pending_id()
            .or(state.review.id())
            .is_none_or(|open| open == id);
        let settled = state.review.is_settled();
        if completed && settled && (free || state.view != NavView::Meeting) {
            tasks.push(read_meeting(state, &id, true));
        } else if completed && !settled && state.review.id() == Some(id.as_str()) {
            // The segments on screen no longer exist.
            tasks.push(reload_unsettled(state, &id));
        }
    }
    if state.player_owns(PlayerTarget::Meeting) && ctrl.player.is_playing() {
        tasks.push(state.review.set_position(ctrl.player.position_seconds()));
    }
    Task::batch(tasks)
}

fn confirmed(state: &mut AppState, action: ConfirmAction) -> Task<Message> {
    let ctrl = Arc::clone(&state.controller);
    let result = match action {
        ConfirmAction::DeleteSession(id) => {
            if state.review.id() == Some(id.as_str()) && !state.review.is_settled() {
                state.notify("Salva prima le modifiche della revisione.");
                return Task::none();
            }
            ctrl.delete_session(&id).map(|_| {
                if state
                    .history_selected
                    .as_ref()
                    .is_some_and(|s| s.session.id == id)
                {
                    state.history_selected = None;
                }
                if state.review.id() == Some(id.as_str()) {
                    state.review.close();
                    state.meeting_audio = None;
                }
                state.meeting_load.cancel_for(&id);
                state.live_sessions = ctrl.live_sessions_snapshot();
                "Trascrizione eliminata."
            })
        }
        ConfirmAction::DeleteMeetingAudio(id) => ctrl.delete_meeting_audio(&id).map(|_| {
            state.meeting_audio = None;
            "Audio della riunione eliminato."
        }),
        ConfirmAction::DeleteRecording(id) => ctrl.delete_live_recording(&id).map(|_| {
            let profile = state
                .history_selected
                .as_ref()
                .map_or_else(|| "raw".to_string(), |s| s.profile.clone());
            state.select_history(&id, &profile);
            "Registrazione eliminata."
        }),
        ConfirmAction::DeleteRecovery(path) => {
            ctrl.delete_recovery(&path).map(|()| "Audio eliminato.")
        }
        ConfirmAction::DeleteAsrModel(model) => ctrl.delete_asr_model(&model).map(|_| {
            state.asr_models = ctrl.list_asr_models();
            "Modello eliminato dal disco."
        }),
        ConfirmAction::Quit => return shut_down(state),
    };
    state.refresh_archive();
    match result {
        Ok(message) => state.notify_done(message),
        Err(e) => state.notify(e),
    }
    Task::none()
}

// ---- Files ----

fn pick_media(title: &'static str, map: fn(Vec<PathBuf>) -> Message) -> Task<Message> {
    Task::perform(
        async move {
            suite_dbus::open_files_dialog(title, None, &[("Audio e video", MEDIA_EXTENSIONS)]).await
        },
        map,
    )
}

async fn save_dialog(name: String, format: &'static str) -> Option<PathBuf> {
    suite_dbus::save_file_dialog("Esporta", &name, &format.to_uppercase(), &[format]).await
}

fn export_name(title: &str, id: &str, format: &str) -> String {
    let clean: String = title
        .trim()
        .chars()
        .map(|c| if c == '/' || c.is_control() { '-' } else { c })
        .take(80)
        .collect();
    let stem = if clean.is_empty() { id } else { &clean };
    format!("{stem}.{format}")
}

fn export_history(
    state: &AppState,
    id: &str,
    profile: &str,
    format: &str,
    path: &Path,
) -> Result<PathBuf, String> {
    let session = state
        .controller
        .get_history_session(id)
        .ok_or_else(|| "Sessione non trovata.".to_string())?;
    let text = if profile == "raw" {
        &session.text
    } else {
        session
            .derived_outputs
            .get(profile)
            .ok_or_else(|| "Genera il profilo prima di esportarlo.".to_string())?
    };
    let content = render_export(text, &session.segments, format)?;
    atomic_write_bytes(path, content.as_bytes(), 0o644).map_err(|e| e.to_string())?;
    Ok(path.to_path_buf())
}

fn exported(state: &mut AppState, result: Result<PathBuf, String>) {
    match result {
        Ok(path) => state.notify(format!("Esportato in {}", path.display())),
        Err(e) => state.notify(format!("Esportazione non riuscita: {e}")),
    }
}

// ---- Meeting ----

fn start_meeting(state: &mut AppState) -> Task<Message> {
    if state.settings_dirty {
        state.notify(SETTINGS_PENDING);
        return Task::none();
    }
    if state.meeting_from_file {
        let entries: Result<Vec<_>, String> = state
            .meeting_drafts
            .iter()
            .map(|d| {
                Ok(MeetingBatchEntry {
                    path: d.path.clone(),
                    language: d.language.clone(),
                    num_speakers: parse_speakers(&d.speakers)?,
                })
            })
            .collect();
        match entries.and_then(|e| state.controller.enqueue_meetings(e)) {
            Ok(_) => state.meeting_drafts.clear(),
            Err(e) => state.notify(e),
        }
        state.meeting_queue = state.controller.meeting_batch_snapshot();
        return Task::none();
    }
    let speakers = match parse_speakers(&state.meeting_speakers) {
        Ok(speakers) => speakers,
        Err(e) => {
            state.notify(e);
            return Task::none();
        }
    };
    state.meeting_starting = true;
    let ctrl = Arc::clone(&state.controller);
    let (sources, language) = (
        state.meeting_sources.clone(),
        state.meeting_language.clone(),
    );
    background(
        move || {
            ctrl.start_meeting_realtime(sources, &language, speakers)
                .map(|_| ())
        },
        |r| Message::MeetingStarted(r.and_then(std::convert::identity)),
    )
}

/// Loads a meeting off the UI thread so parsing large JSON files never blocks a 120Hz frame.
pub fn open_meeting(state: &mut AppState, id: &str) -> Task<Message> {
    read_meeting(state, id, false)
}

/// `refresh`: the meeting changed on disk, so the read replaces even a screen being edited.
fn read_meeting(state: &mut AppState, id: &str, refresh: bool) -> Task<Message> {
    let seq = state
        .meeting_load
        .start(id, state.review.generation(), refresh);
    let ctrl = Arc::clone(&state.controller);
    let target = id.to_string();
    let id_for_msg = target.clone();
    background(
        move || {
            let loaded = ctrl.get_meeting(&target).map(Arc::new);
            let doubtful = ctrl
                .history
                .read_quality_issues(&target)
                .iter()
                .any(|issue| !is_recovered(issue));
            (loaded, doubtful)
        },
        move |read| Message::MeetingLoaded(seq, id_for_msg, read),
    )
}

/// Replaces the open meeting while edits are unsaved: they become drafts first, then the
/// meeting is read in the same step so the drafts it restores are the ones just stored.
fn reload_unsettled(state: &mut AppState, id: &str) -> Task<Message> {
    let ctrl = Arc::clone(&state.controller);
    match state.review.store_before_reload(&ctrl) {
        Ok(lost) => {
            let task = open_meeting_sync(state, id);
            if let Some(e) = lost {
                state.notify(format!("Una modifica non è stata applicata: {e}"));
            }
            task
        }
        Err(e) => {
            state.notify(e);
            Task::none()
        }
    }
}

pub fn open_meeting_sync(state: &mut AppState, id: &str) -> Task<Message> {
    // A read of this meeting still running would bring back an older copy.
    state.meeting_load.cancel_for(id);
    let ctrl = Arc::clone(&state.controller);
    let loaded = ctrl.get_meeting(id).map(Arc::new);
    let doubtful = ctrl
        .history
        .read_quality_issues(id)
        .iter()
        .any(|issue| !is_recovered(issue));
    apply_loaded_meeting(state, id, loaded, doubtful)
}

fn apply_loaded_meeting(
    state: &mut AppState,
    id: &str,
    loaded: Option<Arc<ut_infra::meeting_store::LoadedMeeting>>,
    doubtful: bool,
) -> Task<Message> {
    let ctrl = Arc::clone(&state.controller);
    if loaded.is_none() {
        state.notify("Riunione non trovata.");
    }
    let reopened = state.review.id() == Some(id);
    if let Some(notice) = state.review.open_arc(loaded, doubtful) {
        state.notify(notice);
    }
    let mut tasks = Vec::new();
    if !reopened {
        if state.player_owns(PlayerTarget::Meeting) {
            ctrl.player.load(None);
        }
        state.meeting_audio = None;
    }
    if let Some(id) = state.review.id().map(str::to_string) {
        // The original recording is verified: hashing a long video takes seconds.
        let target = id.clone();
        tasks.push(background(
            move || ctrl.meetings.playback_path(&target),
            move |path| Message::MeetingAudio(id, path.ok().flatten()),
        ));
    }
    let scroll = iced::widget::operation::scroll_to(
        state.review.list_id.clone(),
        iced::widget::scrollable::AbsoluteOffset { x: 0.0, y: 0.0 },
    );
    tasks.push(scroll);
    if state.review.is_dirty() {
        // Drafts recovered from an interrupted session.
        tasks.push(state.review.schedule_save());
    }
    Task::batch(tasks)
}

fn review(state: &mut AppState, message: ReviewMsg) -> Task<Message> {
    let ctrl = Arc::clone(&state.controller);
    match message {
        ReviewMsg::Undo | ReviewMsg::Redo
            if state.view != NavView::Meeting || state.review.id().is_none() =>
        {
            Task::none()
        }
        ReviewMsg::Rerun => {
            let Some(id) = state.review.id().map(str::to_string) else {
                return Task::none();
            };
            let result = if state.review.is_settled() {
                parse_speakers(&state.review.rerun_speakers)
                    .and_then(|n| ctrl.rerun_meeting_diarization(&id, n))
            } else {
                Err("Salva prima le modifiche della revisione.".to_string())
            };
            state.report(result);
            Task::none()
        }
        ReviewMsg::Export(format) => {
            let Some(id) = state.review.id().map(str::to_string) else {
                return Task::none();
            };
            let name = export_name(&state.review.title(), &id, format);
            Task::perform(save_dialog(name, format), move |path| {
                Message::Review(ReviewMsg::ExportPicked(id.clone(), format, path))
            })
        }
        ReviewMsg::ExportPicked(id, format, path) => {
            if let Some(path) = path {
                let result = if state.review.id() == Some(id.as_str()) {
                    // What is on screen is what gets exported.
                    state.review.flush(&ctrl)
                } else {
                    Ok(())
                };
                let result = result.and_then(|()| ctrl.meetings.export(&id, &path, format));
                exported(state, result);
                if state.review.id() == Some(id.as_str())
                    && let Some(loaded) = ctrl.get_meeting(&id)
                {
                    state.review.reload(loaded);
                }
            }
            Task::none()
        }
        message => {
            let mut effects = Vec::new();
            let mut tasks = vec![state.review.update(message, &ctrl, &mut effects)];
            for effect in effects {
                match effect {
                    ReviewEffect::Toast(text) => state.notify(text),
                    ReviewEffect::Open(id) => tasks.push(open_meeting(state, &id)),
                }
            }
            Task::batch(tasks)
        }
    }
}

fn player(state: &mut AppState, target: PlayerTarget, message: PlayerMsg) {
    let player = Arc::clone(&state.controller.player);
    if !state.player_owns(target) {
        player.load(state.player_path(target));
    }
    match message {
        PlayerMsg::Toggle => player.toggle(),
        PlayerMsg::Seek(seconds) => player.seek_seconds(seconds),
        PlayerMsg::Volume(volume) => player.set_volume(volume),
        PlayerMsg::Mute => player.toggle_mute(),
        PlayerMsg::Speed(choice) => {
            if let Ok(speed) = choice.value.parse() {
                player.set_speed(speed);
            }
        }
    }
}

// ---- Settings ----

fn settings(state: &mut AppState, message: SettingsMsg) -> Task<Message> {
    match message {
        // Saving replaces the fields with what was stored: changes made now would be lost.
        SettingsMsg::ResetSection(_)
        | SettingsMsg::Text(..)
        | SettingsMsg::Choice(..)
        | SettingsMsg::Toggle(..)
        | SettingsMsg::Save
            if state.settings_saving =>
        {
            return Task::none();
        }
        SettingsMsg::SetAdvanced(advanced) => {
            state.settings_advanced = advanced;
            return Task::none();
        }
        SettingsMsg::ResetSection(section) => {
            state.settings_draft.reset_section(section);
            state.settings_inputs.load(&state.settings_draft);
        }
        SettingsMsg::Text(field, value) => state.settings_inputs.set(field, value),
        SettingsMsg::Choice(field, choice) => {
            let draft = &mut state.settings_draft;
            match field {
                SettingChoice::Language => draft.language = choice.value,
                SettingChoice::AudioSource => draft.audio_source = choice.value,
                SettingChoice::DictationActivation => {
                    draft.dictation_activation_mode = choice.value;
                }
                SettingChoice::DictationInsertion => draft.dictation_insertion_mode = choice.value,
            }
        }
        SettingsMsg::Toggle(field, value) => match field {
            SettingToggle::Vad => state.settings_draft.vad_filter = value,
            SettingToggle::PreloadNano => state.settings_draft.preload_nano = value,
        },
        SettingsMsg::Save => {
            let mut draft = state.settings_draft.clone();
            if let Err(e) = state.settings_inputs.apply(&mut draft) {
                state.notify(e);
                return Task::none();
            }
            // Saving may stop the engine: keep the window responsive.
            state.settings_saving = true;
            let ctrl = Arc::clone(&state.controller);
            return background(
                move || {
                    let old = ctrl.settings();
                    ctrl.save_settings(draft).map(|new| Box::new((old, new)))
                },
                |r| Message::Settings(SettingsMsg::Saved(r.and_then(std::convert::identity))),
            );
        }
        SettingsMsg::Saved(Ok(saved)) => {
            state.settings_saving = false;
            settings_saved(state, &saved.0, saved.1);
            return Task::none();
        }
        SettingsMsg::Saved(Err(e)) => {
            state.settings_saving = false;
            state.notify(e);
            return Task::none();
        }
        SettingsMsg::RefreshModels => {
            state.asr_models = state.controller.list_asr_models();
            return Task::none();
        }
        SettingsMsg::DownloadModel(model) => {
            let result = state.controller.start_model_download(&model);
            state.report(result);
            return Task::none();
        }
        SettingsMsg::CancelDownload => {
            state.controller.cancel_model_download();
            return Task::none();
        }
    }
    state.settings_dirty = true;
    Task::none()
}

fn settings_saved(state: &mut AppState, old: &Settings, new: Settings) {
    let ctrl = Arc::clone(&state.controller);
    state.dictation.settings_changed(&new, &ctrl);
    // New defaults reach the pages; choices made there survive unrelated changes.
    if old.language != new.language {
        state.live_language = new.language.clone();
        state.file_language = new.language.clone();
        state.meeting_language = meeting_language_or_default(&new.language);
    }
    if old.audio_source != new.audio_source {
        state.live_source = source_key(&new.audio_source);
        state.live_input = state.valid_input(state.live_source, "");
    }
    state.settings_inputs.load(&new);
    state.settings_draft = new;
    state.settings_dirty = false;
    state.asr_models = ctrl.list_asr_models();
    state.notify_done("Impostazioni salvate.");
}

#[cfg(test)]
mod tests {
    use super::export_name;

    #[test]
    fn export_names_come_from_the_title() {
        assert_eq!(
            export_name("  Riunione A/B ", "id", "srt"),
            "Riunione A-B.srt"
        );
        assert_eq!(export_name(" ", "20260101-x", "txt"), "20260101-x.txt");
    }
}
