//! File transcription page matching `ui/qml/FilePage.qml`.

use iced::widget::{Column, column, container, row, scrollable, text};
use iced::{Alignment, Element, Length, Padding};
use suite_ui::{ThemeTokens, neu_inset, styles};
use ut_core::languages::{LANGUAGES, language_name, status_name};

use crate::state::{AppState, ChoiceItem, Message};
use crate::widgets::{
    COLOR_MUTED_DARK, card, card_head, empty_state, field_label, help_text, neu_btn, neu_combo,
    neu_field, neu_progress, neu_toggle,
};

pub fn view(state: &AppState) -> Element<'_, Message> {
    let busy = state.controller.is_file_busy();
    let can_pick = !state.settings_dirty
        && !state.controller.is_meeting_busy()
        && state.controller.active_live_count() == 0;

    let selection_display = if state.file_selected_paths.is_empty() {
        String::new()
    } else if state.file_selected_paths.len() == 1 {
        state.file_selected_paths[0].to_string_lossy().into_owned()
    } else {
        format!("{} file selezionati", state.file_selected_paths.len())
    };

    let lang_options: Vec<ChoiceItem> = LANGUAGES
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
                    state.file_song_mode,
                    Some(Message::FileToggleSong(!state.file_song_mode)),
                ),
                neu_toggle(
                    "Isola voce",
                    None,
                    state.file_isolate_vocals,
                    state
                        .file_song_mode
                        .then_some(Message::FileToggleIsolate(!state.file_isolate_vocals)),
                ),
            ]
            .spacing(12),
            row![
                neu_btn(
                    "Accoda",
                    true,
                    false,
                    false,
                    can_pick.then_some(Message::FileStartQueue),
                ),
                neu_btn(
                    "Ferma",
                    false,
                    false,
                    false,
                    busy.then_some(Message::FileCancelQueue),
                ),
            ]
            .spacing(10),
        ]
        .spacing(11),
    );

    let completed_count = state
        .file_queue
        .iter()
        .filter(|i| matches!(i.status.as_str(), "completed" | "error" | "cancelled"))
        .count();
    let queue_summary = format!(
        "{} · {} / {} file terminati",
        status_name(&state.file_status),
        completed_count,
        state.file_queue.len()
    );

    let queue_body: Element<'_, Message> = if state.file_queue.is_empty() {
        empty_state("Coda vuota.", 60.0)
    } else {
        let mut qcol = Column::new().spacing(6).width(Length::Fill);
        for item in &state.file_queue {
            let fname = item
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file");
            qcol = qcol.push(
                neu_inset(
                    row![
                        text(fname)
                            .size(13)
                            .color(ThemeTokens::TEXT)
                            .width(Length::Fill),
                        help_text(format!(
                            "{} · {}%",
                            status_name(&item.status),
                            item.progress
                        )),
                    ]
                    .spacing(10)
                    .padding(Padding::from([8, 12])),
                )
                .radius(ThemeTokens::SMALL_RADIUS)
                .width(Length::Fill),
            );
        }
        qcol.into()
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
                        Some(Message::FileClearFinished),
                    ),
                    neu_btn(
                        "Annulla coda",
                        false,
                        true,
                        false,
                        busy.then_some(Message::FileCancelQueue),
                    ),
                ],
            ),
            help_text(queue_summary),
            row![
                field_label("File corrente"),
                neu_progress(state.file_progress),
                help_text(format!("{}%", state.file_progress)),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .width(Length::Fill),
            queue_body,
        ]
        .spacing(10),
    );

    let transcript_content: Element<'_, Message> = if state.file_text.is_empty() {
        text("Il testo trascritto apparirà qui.")
            .size(14)
            .color(COLOR_MUTED_DARK)
            .into()
    } else {
        text(state.file_text.as_str())
            .size(14)
            .color(ThemeTokens::TEXT)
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
                        Some(Message::CopyText(state.file_text.clone())),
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
                .style(styles::neu_scrollbar)
                .height(Length::Fixed(180.0))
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
