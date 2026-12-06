//! Live transcription page.

use iced::widget::{Column, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Element, Font, Length, Padding};
use suite_ui::{ThemeTokens, neu_inset, neu_raised_soft, styles};
use ut_core::languages::{LANGUAGES, language_name, source_name, status_name};
use ut_infra::controller::LiveSessionSnapshot;

use crate::state::{AppState, ChoiceItem, Message};
use crate::widgets::{
    accent_help, card, card_head, empty_state, field_label, help_text, neu_btn, neu_combo,
    virtual_text,
};

pub fn view(state: &AppState) -> Element<'_, Message> {
    let device_options = state.source_inputs(state.live_source);
    let selected_device = device_options
        .iter()
        .find(|c| c.value == state.live_input)
        .cloned();

    let lang_options: Vec<ChoiceItem> = LANGUAGES
        .iter()
        .map(|l| ChoiceItem::new(l.code, l.label))
        .collect();
    let selected_lang = ChoiceItem::new(
        state.live_language.clone(),
        language_name(&state.live_language),
    );

    let can_start = !state.settings_dirty
        && !state.controller.is_file_busy()
        && !state.controller.is_meeting_busy()
        && !state.controller.is_batch_busy()
        && (state.live_source != "application" || !state.live_input.is_empty());

    let source_tabs = row![
        neu_btn(
            "Audio di sistema",
            state.live_source == "system",
            false,
            false,
            Some(Message::LiveSetSource("system")),
        ),
        neu_btn(
            "Applicazione",
            state.live_source == "application",
            false,
            false,
            Some(Message::LiveSetSource("application")),
        ),
        neu_btn(
            "Microfono",
            state.live_source == "microphone",
            false,
            false,
            Some(Message::LiveSetSource("microphone")),
        ),
    ]
    .spacing(9);

    let device_label = if state.live_source == "application" {
        "Applicazione"
    } else {
        "Dispositivo"
    };

    let controls_row = row![
        column![
            field_label(device_label),
            neu_combo(device_options, selected_device, Message::LiveSelectInput),
        ]
        .spacing(6)
        .width(Length::Fill),
        column![
            field_label("Lingua"),
            neu_combo(
                lang_options,
                Some(selected_lang),
                Message::LiveSelectLanguage
            ),
        ]
        .spacing(6)
        .width(Length::Fixed(230.0)),
        container(neu_btn(
            "Predef.",
            false,
            true,
            false,
            Some(Message::LiveResetLanguage),
        ))
        .padding(Padding {
            top: 22.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        }),
    ]
    .spacing(12)
    .align_y(Alignment::Start)
    .width(Length::Fill);

    let mut bottom_row = row![]
        .spacing(12)
        .align_y(Alignment::Center)
        .width(Length::Fill);
    if state.live_source == "microphone" {
        bottom_row = bottom_row.push(
            container(crate::widgets::neu_toggle(
                "Salva registrazione",
                None,
                state.live_record,
                Some(Message::LiveToggleRecord(!state.live_record)),
            ))
            .width(Length::Fixed(245.0)),
        );
    }
    bottom_row = bottom_row.push(container(text("")).width(Length::Fill));
    bottom_row = bottom_row.push(neu_btn(
        "Inizia registrazione",
        true,
        false,
        false,
        can_start.then_some(Message::LiveStart),
    ));

    let input_card = card(
        column![
            card_head(
                None,
                "Sorgente audio",
                vec![neu_btn(
                    "Aggiorna sorgenti",
                    false,
                    true,
                    false,
                    Some(Message::RefreshSources),
                )],
            ),
            source_tabs,
            controls_row,
            bottom_row,
        ]
        .spacing(12),
    );

    let active_count = state.live_sessions.iter().filter(|s| !s.terminal).count();
    let sessions_body: Element<'_, Message> = if state.live_sessions.is_empty() {
        empty_state("Scegli una sorgente e premi “Inizia registrazione”.", 320.0)
    } else {
        let mut col = Column::new().spacing(12).width(Length::Fill);
        for sess in &state.live_sessions {
            col = col.push(view_session(state, sess));
        }
        scrollable(col)
            .style(styles::neu_scrollbar)
            .height(Length::Fill)
            .width(Length::Fill)
            .into()
    };

    let sessions_card = card(
        column![
            card_head(
                None,
                "Trascrizioni in corso",
                vec![
                    neu_btn(
                        "Completa tutte",
                        false,
                        true,
                        false,
                        (active_count > 0).then_some(Message::LiveStopAll(true)),
                    ),
                    neu_btn(
                        "Ferma tutte",
                        false,
                        true,
                        false,
                        (active_count > 0).then_some(Message::LiveStopAll(false)),
                    ),
                ],
            ),
            sessions_body,
        ]
        .spacing(10)
        .height(Length::Fill),
    )
    .height(Length::Fill);

    column![input_card, sessions_card]
        .spacing(14)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn view_session<'a>(state: &'a AppState, sess: &'a LiveSessionSnapshot) -> Element<'a, Message> {
    let title = state.live_titles.get(&sess.id).unwrap_or(&sess.title);
    let (edit_id, commit_id) = (sess.id.clone(), sess.id.clone());
    let title_input = text_input(source_name(&sess.source), title)
        .size(14)
        .padding(Padding::from([8, 12]))
        .style(styles::neu_text_input)
        .on_input(move |v| Message::LiveEditTitle(edit_id.clone(), v))
        .on_submit(Message::LiveCommitTitle(commit_id));
    let header = row![
        neu_inset(title_input)
            .radius(ThemeTokens::SMALL_RADIUS)
            .width(Length::Fill),
        help_text(status_name(&sess.status)),
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .width(Length::Fill);

    // The line keeps its place when nothing is pending: the buttons below must not move.
    let waiting = sess.pending_audio_s > 0.05;
    let pending = if waiting {
        format!("{:.1} s di audio in attesa", sess.pending_audio_s)
    } else {
        " ".to_string()
    };
    let mut line = row![if sess.buffer_level >= 100 {
        accent_help(pending)
    } else {
        help_text(pending)
    }]
    .spacing(12);
    if waiting && sess.spooled_chunks > 0 {
        line = line.push(help_text("Conservato anche su disco"));
    }
    let mut status = column![line].spacing(10);
    if !sess.error.is_empty() {
        status = status.push(accent_help(sess.error.clone()));
    }
    let body = column![header, status].spacing(10).width(Length::Fill);

    let transcript_inner: Element<'_, Message> = if sess.text.is_empty() {
        text("In attesa di parlato…")
            .size(14)
            .color(ThemeTokens::TEXT)
            .into()
    } else {
        virtual_text(sess.text.as_str(), 14.0, Font::DEFAULT, ThemeTokens::TEXT)
            .anchor_bottom(true)
            .into()
    };
    let transcript = neu_inset(
        scrollable(container(transcript_inner).padding(12).width(Length::Fill))
            .anchor_bottom()
            .style(styles::neu_scrollbar)
            .height(Length::Fixed(230.0))
            .width(Length::Fill),
    )
    .radius(ThemeTokens::CONTROL_RADIUS)
    .width(Length::Fill);

    let capturing = !sess.terminal && !matches!(sess.status.as_str(), "stopping" | "draining");
    let footer = row![
        neu_btn(
            "Copia",
            false,
            true,
            false,
            (!sess.text.is_empty()).then(|| Message::Copy(sess.text.clone())),
        ),
        neu_btn(
            "Termina e completa",
            false,
            true,
            false,
            capturing.then(|| Message::LiveStop(sess.id.clone(), true)),
        ),
        neu_btn(
            "Ferma",
            false,
            true,
            false,
            (!sess.terminal).then(|| Message::LiveStop(sess.id.clone(), false)),
        ),
        neu_btn(
            "Rimuovi",
            false,
            true,
            false,
            sess.terminal.then(|| Message::LiveRemove(sess.id.clone())),
        ),
    ]
    .spacing(8);

    neu_raised_soft(body.push(transcript).push(footer))
        .radius(ThemeTokens::CONTROL_RADIUS)
        .padding(12)
        .width(Length::Fill)
        .into()
}
