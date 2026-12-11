//! File transcription page.

use iced::widget::{Column, column, container, row, scrollable, text};
use iced::{Alignment, Element, Font, Length, Padding};
use suite_ui::{ThemeTokens, neu_inset, styles};
use ut_core::languages::{language_name, model_name, status_name, transcription_languages};
use ut_infra::controller::FileJob;

use crate::state::{AppState, ChoiceItem, Message};
use crate::widgets::{
    COLOR_MUTED_DARK, FONT_BOLD, accent_help, card, card_head, empty_state, field_label, help_text,
    neu_btn, neu_combo, neu_field, neu_progress, neu_toggle, virtual_text,
};

pub fn view(state: &AppState) -> Element<'_, Message> {
    let busy = state.file.busy;
    let can_pick = !state.settings_dirty
        && !state.controller.is_meeting_busy()
        && !state.controller.is_batch_busy()
        && state.controller.active_live_count() == 0;

    let selection_display = if state.file_paths.is_empty() {
        String::new()
    } else if state.file_paths.len() == 1 {
        state.file_paths[0].to_string_lossy().into_owned()
    } else {
        format!("{} file selezionati", state.file_paths.len())
    };

    let lang_options: Vec<ChoiceItem> = transcription_languages()
        .iter()
        .map(|l| ChoiceItem::new(l.code, l.label))
        .collect();
    let selected_lang = ChoiceItem::new(
        state.file_language.clone(),
        language_name(&state.file_language),
    );

    let input_card = card(
        column![
            card_head(None, "Selezione file", vec![]),
            column![
                field_label("File audio o video"),
                row![
                    neu_field::<Message>(
                        "Nessun file selezionato",
                        &selection_display,
                        None::<fn(String) -> Message>
                    ),
                    neu_btn(
                        "Sfoglia multipli",
                        false,
                        false,
                        false,
                        can_pick.then_some(Message::FileBrowse),
                    ),
                ]
                .spacing(9)
                .align_y(Alignment::Center),
            ]
            .spacing(6),
            column![
                field_label("Lingua dei nuovi file"),
                row![
                    neu_combo(
                        lang_options,
                        Some(selected_lang),
                        Message::FileSelectLanguage
                    ),
                    neu_btn(
                        "Predefinita",
                        false,
                        true,
                        false,
                        Some(Message::FileResetLanguage),
                    ),
                ]
                .spacing(9)
                .align_y(Alignment::Center),
            ]
            .spacing(6),
            row![
                neu_toggle(
                    "Modalità musica",
                    None,
                    state.file_song,
                    Some(Message::FileToggleSong(!state.file_song)),
                ),
                neu_toggle(
                    "Isola voce",
                    None,
                    state.file_isolate,
                    state
                        .file_song
                        .then_some(Message::FileToggleIsolate(!state.file_isolate)),
                ),
            ]
            .spacing(12),
            row![
                neu_btn(
                    "Accoda",
                    true,
                    false,
                    false,
                    (can_pick && !state.file_paths.is_empty()).then_some(Message::FileEnqueue),
                ),
                neu_btn(
                    "Ferma",
                    false,
                    false,
                    false,
                    busy.then_some(Message::FileCancel),
                ),
            ]
            .spacing(10),
        ]
        .spacing(11),
    );

    let jobs = &state.file.jobs;
    let progress = state.file.active.as_ref().map_or(0, |j| j.progress);
    let queue_summary = format!(
        "{} · {} / {} file terminati",
        status_name(state.file.active.as_ref().map_or("idle", |j| &j.status)),
        jobs.iter().filter(|j| j.is_finished()).count(),
        jobs.len()
    );

    let queue_body: Element<'_, Message> = if jobs.is_empty() {
        empty_state("Coda vuota.", 60.0)
    } else {
        let mut list = Column::new().spacing(8).width(Length::Fill);
        for job in jobs {
            list = list.push(view_job(job));
        }
        list.into()
    };

    let queue_card = card(
        column![
            card_head(
                None,
                "Coda file",
                vec![
                    neu_btn(
                        "Pulisci completati",
                        false,
                        true,
                        false,
                        jobs.iter()
                            .any(FileJob::is_finished)
                            .then_some(Message::FileClearFinished),
                    ),
                    neu_btn(
                        "Annulla coda",
                        false,
                        true,
                        false,
                        busy.then_some(Message::FileCancel),
                    ),
                ],
            ),
            help_text(queue_summary),
            row![
                field_label("File corrente"),
                neu_progress(progress),
                help_text(format!("{progress}%")),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .width(Length::Fill),
            queue_body,
        ]
        .spacing(10),
    );

    let transcript_content: Element<'_, Message> = if state.file.text.is_empty() {
        text("Il testo trascritto apparirà qui.")
            .size(14)
            .color(COLOR_MUTED_DARK)
            .into()
    } else {
        virtual_text(
            state.file.text.as_str(),
            14.0,
            Font::DEFAULT,
            ThemeTokens::TEXT,
        )
        .into()
    };

    let transcript_card = card(
        column![
            card_head(
                None,
                "Trascrizione file",
                vec![
                    neu_btn(
                        "Copia",
                        false,
                        true,
                        false,
                        Some(Message::Copy(state.file.text.clone())),
                    ),
                    neu_btn(
                        "Pulisci",
                        false,
                        true,
                        false,
                        (!busy).then_some(Message::FileClearText),
                    ),
                ],
            ),
            neu_inset(
                scrollable(
                    container(transcript_content)
                        .padding(14)
                        .width(Length::Fill)
                )
                .anchor_bottom()
                .style(styles::neu_scrollbar)
                .height(Length::Fixed(220.0))
                .width(Length::Fill),
            )
            .radius(ThemeTokens::CONTROL_RADIUS)
            .width(Length::Fill),
        ]
        .spacing(10),
    );

    scrollable(
        column![input_card, queue_card, transcript_card]
            .spacing(18)
            .padding(Padding {
                top: 2.0,
                right: 12.0,
                bottom: 12.0,
                left: 2.0,
            })
            .width(Length::Fill),
    )
    .style(styles::neu_scrollbar)
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

fn view_job(job: &FileJob) -> Element<'_, Message> {
    let name = job
        .path
        .file_name()
        .map_or_else(|| job.path.to_string_lossy(), |n| n.to_string_lossy());
    let detail = if job.error.is_empty() {
        help_text(format!(
            "{} · {} · {}",
            status_name(&job.status),
            language_name(&job.language),
            model_name(&job.model)
        ))
    } else {
        accent_help(job.error.clone())
    };
    neu_inset(
        row![
            column![
                text(name.into_owned())
                    .size(13)
                    .font(FONT_BOLD)
                    .color(ThemeTokens::TEXT),
                detail,
            ]
            .spacing(3)
            .width(Length::Fill),
            container(neu_progress(job.progress)).width(Length::Fixed(150.0)),
            help_text(format!("{}%", job.progress)),
            neu_btn(
                "Rimuovi",
                false,
                true,
                false,
                (job.status == "queued").then(|| Message::FileRemove(job.id.clone())),
            ),
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .padding(Padding::from([8, 12])),
    )
    .radius(ThemeTokens::SMALL_RADIUS)
    .width(Length::Fill)
    .into()
}
