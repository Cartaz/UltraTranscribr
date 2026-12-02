//! Live transcription page matching `ui/qml/LivePage.qml` & `LiveSessionCard.qml`.

use iced::widget::{Column, column, container, row, scrollable, text};
use iced::{Alignment, Element, Length, Padding};
use suite_ui::{ThemeTokens, neu_inset, neu_raised_soft, styles};
use ut_core::languages::{LANGUAGES, language_name, source_name, status_name};

use crate::state::{AppState, ChoiceItem, Message};
use crate::widgets::{
    FONT_BOLD, card, card_head, empty_state, field_label, help_text, neu_btn, neu_combo,
};

pub fn view(state: &AppState) -> Element<'_, Message> {
    let device_options = build_source_options(state);
    let selected_device = device_options
        .iter()
        .find(|c| c.value == state.live_selected_input)
        .cloned()
        .or_else(|| device_options.first().cloned());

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
        && (state.live_source != "application" || !state.live_selected_input.is_empty());

    let source_tabs = row![
        neu_btn(
            "Audio di sistema",
            state.live_source == "system",
            false,
            false,
            Some(Message::LiveSetSource("system".into())),
        ),
        neu_btn(
            "Applicazione",
            state.live_source == "application",
            false,
            false,
            Some(Message::LiveSetSource("application".into())),
        ),
        neu_btn(
            "Microfono",
            state.live_source == "microphone",
            false,
            false,
            Some(Message::LiveSetSource("microphone".into())),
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
                state.live_record_audio,
                Some(Message::LiveToggleRecord(!state.live_record_audio)),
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
            let title = if sess.source == "microphone" {
                "Microfono".to_string()
            } else if !sess.source_path.is_empty() {
                sess.source_path.clone()
            } else {
                source_name(&sess.source).to_string()
            };
            let header = row![
                neu_inset(
                    container(
                        text(title)
                            .size(14)
                            .font(FONT_BOLD)
                            .color(ThemeTokens::TEXT)
                    )
                    .padding(Padding::from([8, 12]))
                    .width(Length::Fill),
                )
                .radius(ThemeTokens::SMALL_RADIUS)
                .width(Length::Fill),
                help_text(status_name(&sess.status)),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .width(Length::Fill);

            let transcript_box = neu_inset(
                scrollable(
                    container(
                        text(if sess.text.is_empty() {
                            "In attesa di parlato…"
                        } else {
                            sess.text.as_str()
                        })
                        .size(14)
                        .color(ThemeTokens::TEXT),
                    )
                    .padding(12)
                    .width(Length::Fill),
                )
                .style(styles::neu_scrollbar)
                .height(Length::Fixed(270.0))
                .width(Length::Fill),
            )
            .radius(ThemeTokens::CONTROL_RADIUS)
            .width(Length::Fill);

            let footer = row![
                neu_btn(
                    "Copia",
                    false,
                    true,
                    false,
                    Some(Message::CopyText(sess.text.clone())),
                ),
                neu_btn(
                    "Termina e completa",
                    false,
                    true,
                    false,
                    (!sess.terminal).then(|| Message::LiveStopSession(sess.id.clone(), true)),
                ),
                neu_btn(
                    "Ferma",
                    false,
                    true,
                    false,
                    (!sess.terminal).then(|| Message::LiveStopSession(sess.id.clone(), false)),
                ),
                neu_btn(
                    "Rimuovi",
                    false,
                    true,
                    false,
                    sess.terminal
                        .then(|| Message::LiveRemoveSession(sess.id.clone())),
                ),
            ]
            .spacing(8);

            let card_item = neu_raised_soft(
                column![header, transcript_box, footer]
                    .spacing(10)
                    .width(Length::Fill),
            )
            .radius(ThemeTokens::CONTROL_RADIUS)
            .padding(12)
            .width(Length::Fill);

            col = col.push(card_item);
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

pub fn build_source_options(state: &AppState) -> Vec<ChoiceItem> {
    match state.live_source.as_str() {
        "application" => {
            if state.inventory.streams.is_empty() {
                vec![ChoiceItem::new("", "Nessuna applicazione audio attiva")]
            } else {
                state
                    .inventory
                    .streams
                    .iter()
                    .map(|s| ChoiceItem::new(s.id.to_string(), s.display_name()))
                    .collect()
            }
        }
        "microphone" => {
            let mut opts = vec![ChoiceItem::new("", "Rilevamento automatico")];
            for m in &state.inventory.microphones {
                opts.push(ChoiceItem::new(m.name.clone(), m.description.clone()));
            }
            opts
        }
        _ => {
            let mut opts = vec![ChoiceItem::new("", "Rilevamento automatico")];
            for m in &state.inventory.monitors {
                opts.push(ChoiceItem::new(m.name.clone(), m.description.clone()));
            }
            opts
        }
    }
}
