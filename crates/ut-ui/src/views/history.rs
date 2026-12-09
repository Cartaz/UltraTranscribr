//! History and recovered audio.

use iced::widget::{Column, button, column, container, row, scrollable, text};
use iced::{Alignment, Border, Element, Font, Length, Padding};
use suite_ui::{NeuKind, NeuSurface, ThemeTokens, neu_inset, styles};
use ut_core::languages::{language_name, model_name, source_name, status_name};
use ut_core::models::session_title;
use ut_core::transcript_postprocess::PROFILES;

use crate::state::{AppState, ChoiceItem, ConfirmAction, Message, PlayerTarget};
use crate::views::player;
use crate::widgets::{
    COLOR_MUTED_DARK, FONT_BOLD, accent_help, card, card_head, empty_state, field_label, help_text,
    metric_row, neu_btn, neu_combo, neu_field, virtual_text,
};

pub fn view(state: &AppState) -> Element<'_, Message> {
    let list_card = view_history_list_card(state);
    let detail_card = view_history_detail_card(state);
    let top_row = row![
        container(list_card).width(Length::FillPortion(36)),
        container(detail_card).width(Length::FillPortion(64)),
    ]
    .spacing(18)
    .align_y(Alignment::Start)
    .width(Length::Fill);

    let recovery_card = view_recovery_card(state);

    let content = column![top_row, recovery_card]
        .spacing(18)
        .padding(Padding {
            top: 2.0,
            right: 12.0,
            bottom: 12.0,
            left: 2.0,
        })
        .width(Length::Fill);

    scrollable(content)
        .style(styles::neu_scrollbar)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn view_history_list_card(state: &AppState) -> Element<'_, Message> {
    let header = row![
        column![
            text("AUTOSAVE")
                .size(10)
                .font(FONT_BOLD)
                .color(ThemeTokens::ACCENT),
            text("Trascrizioni recenti")
                .size(18)
                .font(FONT_BOLD)
                .color(ThemeTokens::TEXT),
        ]
        .spacing(4)
        .width(Length::Fill),
        container(neu_field(
            "Cerca…",
            &state.history_query,
            Some(Message::HistorySearch),
        ))
        .width(Length::Fixed(148.0)),
    ]
    .spacing(12)
    .align_y(Alignment::Start)
    .width(Length::Fill);

    let selected_id = state
        .history_selected
        .as_ref()
        .map(|s| s.session.id.as_str());

    let list_body: Element<'_, Message> = if state.history.is_empty() {
        empty_state("Nessuna trascrizione salvata.", 120.0)
    } else {
        let mut items = Column::new().spacing(9).width(Length::Fill);
        for rec in &state.history {
            let is_sel = selected_id == Some(rec.id.as_str());
            let title = if !rec.display_name.is_empty() {
                rec.display_name.clone()
            } else if !rec.name.is_empty() {
                rec.name.clone()
            } else if !rec.source_path.is_empty() {
                rec.source_path.clone()
            } else {
                rec.id.clone()
            };
            let meta = format!(
                "{} · {}",
                status_name(&rec.status),
                language_name(&rec.language)
            );
            let inner = column![
                text(title)
                    .size(14)
                    .font(FONT_BOLD)
                    .color(ThemeTokens::TEXT),
                help_text(meta),
                text(&rec.started_at).size(11).color(COLOR_MUTED_DARK),
            ]
            .spacing(4)
            .padding(Padding::from([11, 13]))
            .width(Length::Fill);

            let btn = button(inner)
                .padding(0)
                .width(Length::Fill)
                .on_press(Message::HistorySelect(rec.id.clone()))
                .style(|_, _| button::Style {
                    background: None,
                    text_color: ThemeTokens::TEXT,
                    border: Border::default(),
                    ..button::Style::default()
                });

            let kind = if is_sel {
                NeuKind::Inset
            } else {
                NeuKind::RaisedSoft
            };
            items = items.push(
                NeuSurface::new(btn, kind)
                    .radius(ThemeTokens::CONTROL_RADIUS)
                    .focused(is_sel)
                    .width(Length::Fill),
            );
        }
        scrollable(items)
            .style(styles::neu_scrollbar)
            .height(Length::Fixed(540.0))
            .width(Length::Fill)
            .into()
    };

    card(column![header, list_body].spacing(12).width(Length::Fill))
        .height(Length::Fixed(640.0))
        .into()
}

fn view_history_detail_card(state: &AppState) -> Element<'_, Message> {
    let Some(selected) = &state.history_selected else {
        return card(
            column![
                card_head(Some("SESSIONE"), "Seleziona una trascrizione", vec![]),
                empty_state(
                    "Il contenuto della sessione selezionata apparirà qui.",
                    270.0
                ),
            ]
            .spacing(10),
        )
        .height(Length::Fixed(640.0))
        .into();
    };
    let sess = &selected.session;
    let title = session_title(sess);
    let renamed = !selected.name_input.trim().is_empty() && selected.name_input.trim() != title;
    let content = selected.text();
    let editing = state.review.id() == Some(sess.id.as_str()) && !state.review.is_settled();

    let actions = row![
        neu_btn(
            "Rinomina",
            false,
            true,
            false,
            renamed.then_some(Message::HistoryRename),
        ),
        neu_btn(
            "Copia",
            false,
            true,
            false,
            (!content.is_empty()).then(|| Message::Copy(content.to_string())),
        ),
        neu_btn(
            "Esporta .txt",
            false,
            true,
            false,
            Some(Message::HistoryExport("txt")),
        ),
        neu_btn(
            "Esporta .srt",
            false,
            true,
            false,
            Some(Message::HistoryExport("srt")),
        ),
    ]
    .spacing(8);
    let mut more = row![neu_btn(
        "Elimina",
        false,
        true,
        false,
        (!editing).then(|| Message::AskConfirm(
            "Eliminare questa trascrizione e il relativo audio?".to_string(),
            ConfirmAction::DeleteSession(sess.id.clone()),
        )),
    )]
    .spacing(8);
    if sess.kind == "meeting" {
        more = more.push(neu_btn(
            "Apri revisione",
            false,
            true,
            false,
            Some(Message::MeetingSelect(sess.id.clone())),
        ));
    }

    let header = row![
        column![
            text("SESSIONE")
                .size(10)
                .font(FONT_BOLD)
                .color(ThemeTokens::ACCENT),
            text(title)
                .size(18)
                .font(FONT_BOLD)
                .color(ThemeTokens::TEXT),
        ]
        .spacing(4)
        .width(Length::Fixed(140.0)),
        column![
            neu_field(
                "Nome sessione",
                &selected.name_input,
                Some(Message::HistoryEditName),
            ),
            actions,
            more,
        ]
        .spacing(8)
        .width(Length::Fill),
    ]
    .spacing(15)
    .width(Length::Fill);

    let metrics = row![
        column![
            metric_row("Tipo", sess.kind.as_str()),
            metric_row("Modello", model_name(&sess.model)),
            metric_row("Avvio", sess.started_at.as_str()),
        ]
        .spacing(5)
        .width(Length::FillPortion(1)),
        column![
            metric_row("Stato", status_name(&sess.status)),
            metric_row("Lingua", language_name(&sess.language)),
            metric_row("Sorgente", source_name(&sess.source)),
        ]
        .spacing(5)
        .width(Length::FillPortion(1)),
    ]
    .spacing(16);

    let profiles: Vec<ChoiceItem> = std::iter::once(ChoiceItem::new("raw", "Originale"))
        .chain(
            PROFILES
                .iter()
                .map(|(id, label)| ChoiceItem::new(*id, *label)),
        )
        .collect();
    let current = profiles
        .iter()
        .find(|c| c.value == selected.profile)
        .cloned();
    let profile_row = row![
        field_label("Vista testo"),
        container(neu_combo(profiles, current, Message::HistorySetProfile)).width(Length::Fill),
        neu_btn(
            "Genera profilo",
            false,
            true,
            false,
            (selected.profile != "raw").then_some(Message::HistoryGenerate),
        ),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    let mut body = column![header, metrics, profile_row]
        .spacing(10)
        .width(Length::Fill);
    if selected.recording.is_some() {
        body = body
            .push(player::view(state, PlayerTarget::History))
            .push(neu_btn(
                "Elimina audio",
                false,
                true,
                false,
                Some(Message::AskConfirm(
                    "Eliminare la registrazione microfono?".to_string(),
                    ConfirmAction::DeleteRecording(sess.id.clone()),
                )),
            ));
    }
    if !selected.quality.is_empty() {
        body = body.push(neu_btn(
            if selected.quality_expanded {
                "Nascondi tratti da verificare"
            } else {
                "Mostra tratti da verificare"
            },
            false,
            true,
            false,
            Some(Message::HistoryToggleQuality),
        ));
        if selected.quality_expanded {
            body = body.push(accent_help(selected.quality.clone()));
        }
    }

    let shown: Element<'_, Message> = if content.is_empty() {
        text(if selected.profile == "raw" {
            "Nessun testo."
        } else {
            "Profilo non ancora generato."
        })
        .size(13)
        .color(COLOR_MUTED_DARK)
        .into()
    } else {
        virtual_text(content, 13.0, Font::DEFAULT, ThemeTokens::TEXT).into()
    };
    body = body.push(
        neu_inset(
            scrollable(
                container(shown)
                    .padding(Padding::from([12, 14]))
                    .width(Length::Fill),
            )
            .style(styles::neu_scrollbar)
            .height(Length::Fixed(270.0))
            .width(Length::Fill),
        )
        .radius(ThemeTokens::CONTROL_RADIUS)
        .width(Length::Fill),
    );
    card(body).into()
}

fn view_recovery_card(state: &AppState) -> Element<'_, Message> {
    let head = card_head(Some("RECOVERY"), "Audio non trascritto", vec![]);
    let help = help_text(
        "I recovery WAV possono essere ritrascritti con il modello e la lingua correnti. Il file originale resta disponibile finché non lo elimini esplicitamente.",
    );

    let can_recover = !state.settings_dirty && !state.controller.is_file_busy();
    let list_body: Element<'_, Message> = if state.recovery.is_empty() {
        empty_state("Nessun audio da recuperare.", 70.0)
    } else {
        let mut col = Column::new().spacing(8).width(Length::Fill);
        for rec in &state.recovery {
            col = col.push(
                row![
                    help_text(rec.display_name.as_str()),
                    container(text("")).width(Length::Fill),
                    neu_btn(
                        "Ritrascrivi",
                        false,
                        true,
                        false,
                        can_recover.then(|| Message::HistoryRecover(rec.path.clone())),
                    ),
                    neu_btn(
                        "Elimina",
                        false,
                        true,
                        false,
                        Some(Message::AskConfirm(
                            "Eliminare questo audio da recuperare?".to_string(),
                            ConfirmAction::DeleteRecovery(rec.path.clone()),
                        )),
                    ),
                ]
                .spacing(8)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            );
        }
        col.into()
    };

    card(
        column![head, help, list_body]
            .spacing(10)
            .width(Length::Fill),
    )
    .into()
}
