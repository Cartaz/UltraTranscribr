//! History & Recovery page (`HistoryPage.qml` 1:1 port).

use iced::widget::{Column, button, column, container, row, scrollable, text};
use iced::{Alignment, Border, Element, Length, Padding, Shadow};
use suite_ui::{NeuKind, NeuSurface, ThemeTokens, neu_inset};
use ut_core::languages::language_name;
use ut_core::models::session_title;
use ut_core::transcript_postprocess::PROFILES;

use crate::state::{AppState, ChoiceItem, ConfirmAction, Message, NavView};
use crate::widgets::{
    COLOR_MUTED_DARK, FONT_BOLD, card, card_head, empty_state, field_label, help_text, metric_row,
    neu_btn, neu_combo, neu_field,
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
            Some(Message::HistorySearchChanged),
        ))
        .width(Length::Fixed(148.0)),
    ]
    .spacing(12)
    .align_y(Alignment::Start)
    .width(Length::Fill);

    let selected_id = state.selected_history.as_ref().map(|s| s.id.as_str());

    let list_body: Element<'_, Message> = if state.history_list.is_empty() {
        empty_state("Nessuna trascrizione salvata.", 120.0)
    } else {
        let mut items = Column::new().spacing(9).width(Length::Fill);
        for rec in &state.history_list {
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
                status_label(&rec.status),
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
                    shadow: Shadow::default(),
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
            .height(Length::Fixed(460.0))
            .width(Length::Fill)
            .into()
    };

    card(column![header, list_body].spacing(12).width(Length::Fill))
        .height(Length::Fixed(640.0))
        .into()
}

fn view_history_detail_card(state: &AppState) -> Element<'_, Message> {
    let sess = state.selected_history.as_ref();
    let title_text = match sess {
        Some(s) => session_title(s),
        None => "Seleziona una trascrizione".to_string(),
    };
    let current_name = match sess {
        Some(s) => session_title(s),
        None => String::new(),
    };
    let has_sess = sess.is_some();
    let can_rename = has_sess && state.history_name_input.trim() != current_name.as_str();

    let displayed_text = match sess {
        Some(s) => {
            if state.history_profile == "raw" {
                s.text.clone()
            } else {
                s.derived_outputs
                    .get(&state.history_profile)
                    .cloned()
                    .unwrap_or_else(|| s.text.clone())
            }
        }
        None => String::new(),
    };

    let mut actions_row1 = row![
        neu_btn(
            "Rinomina",
            false,
            true,
            false,
            can_rename.then_some(Message::HistoryCommitRename),
        ),
        neu_btn(
            "Copia",
            false,
            true,
            false,
            has_sess.then(|| Message::CopyText(displayed_text.clone())),
        ),
        neu_btn(
            "Esporta .txt",
            false,
            true,
            false,
            has_sess.then(|| Message::HistoryExport("txt".to_string())),
        ),
        neu_btn(
            "Esporta .srt",
            false,
            true,
            false,
            has_sess.then(|| Message::HistoryExport("srt".to_string())),
        ),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let mut actions_row2 = row![neu_btn(
        "Elimina",
        false,
        true,
        false,
        sess.map(|s| Message::AskConfirm(
            "Eliminare questa trascrizione?".to_string(),
            ConfirmAction::DeleteHistorySession(s.id.clone()),
        )),
    )]
    .spacing(8)
    .align_y(Alignment::Center);

    if let Some(s) = sess
        && s.kind == "meeting"
    {
        actions_row2 = actions_row2.push(neu_btn(
            "Apri revisione",
            false,
            true,
            false,
            Some(Message::MeetingSelect(s.id.clone())),
        ));
        actions_row1 = actions_row1.spacing(8);
    }

    let name_field: Element<'_, Message> = if has_sess {
        neu_field(
            "Nome sessione",
            &state.history_name_input,
            Some(Message::HistoryEditName),
        )
    } else {
        neu_field("Nome sessione", "", None::<fn(String) -> Message>)
    };

    let header = row![
        column![
            text("SESSIONE")
                .size(10)
                .font(FONT_BOLD)
                .color(ThemeTokens::ACCENT),
            text(title_text)
                .size(18)
                .font(FONT_BOLD)
                .color(ThemeTokens::TEXT),
        ]
        .spacing(4)
        .width(Length::Fixed(140.0)),
        column![name_field, actions_row1, actions_row2]
            .spacing(8)
            .width(Length::Fill),
    ]
    .spacing(15)
    .align_y(Alignment::Start)
    .width(Length::Fill);

    let mut body = Column::new().spacing(10).width(Length::Fill).push(header);

    if let Some(s) = sess {
        let metrics_left = column![
            metric_row("Tipo", &s.kind),
            metric_row("Modello", model_label(&s.model)),
            metric_row("Avvio", &s.started_at),
        ]
        .spacing(5)
        .width(Length::FillPortion(1));
        let metrics_right = column![
            metric_row("Stato", status_label(&s.status)),
            metric_row(
                "Lingua",
                if s.language.is_empty() {
                    "auto"
                } else {
                    &s.language
                }
            ),
            metric_row("Sorgente", &s.source),
        ]
        .spacing(5)
        .width(Length::FillPortion(1));

        body = body.push(
            row![metrics_left, metrics_right]
                .spacing(16)
                .width(Length::Fill),
        );

        let mut profile_opts = vec![ChoiceItem::new("raw", "Originale")];
        profile_opts.extend(
            PROFILES
                .iter()
                .map(|(id, label)| ChoiceItem::new(*id, *label)),
        );
        let selected_prof = profile_opts
            .iter()
            .find(|c| c.value == state.history_profile)
            .cloned()
            .or_else(|| profile_opts.first().cloned());

        let profile_row = row![
            field_label("Vista testo"),
            container(neu_combo(
                profile_opts,
                selected_prof,
                Message::HistorySetProfile,
            ))
            .width(Length::Fill),
            neu_btn(
                "Genera profilo",
                false,
                true,
                false,
                (state.history_profile != "raw").then_some(Message::HistoryGenerateProfile),
            ),
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .width(Length::Fill);
        body = body.push(profile_row);
    }

    let text_el: Element<'_, Message> = if displayed_text.is_empty() {
        text("Il contenuto della sessione selezionata apparirà qui.")
            .size(13)
            .color(COLOR_MUTED_DARK)
            .into()
    } else {
        text(displayed_text)
            .size(13)
            .color(ThemeTokens::TEXT)
            .into()
    };

    let transcript_box = neu_inset(
        scrollable(
            container(text_el)
                .padding(Padding::from([12, 14]))
                .width(Length::Fill),
        )
        .height(Length::Fixed(270.0))
        .width(Length::Fill),
    )
    .radius(ThemeTokens::CONTROL_RADIUS)
    .width(Length::Fill);

    body = body.push(transcript_box);

    // Quick jump link if meeting is opened from history
    if let Some(s) = sess
        && s.kind == "meeting"
        && state
            .selected_meeting
            .as_ref()
            .map(|m| m.session.id.as_str())
            == Some(s.id.as_str())
    {
        body = body.push(neu_btn(
            "Vai alla pagina Riunione",
            false,
            true,
            false,
            Some(Message::SelectView(NavView::Meeting)),
        ));
    }

    card(body).height(Length::Fixed(640.0)).into()
}

fn view_recovery_card(state: &AppState) -> Element<'_, Message> {
    let head = card_head(Some("RECOVERY"), "Audio non trascritto", vec![]);
    let help = help_text(
        "I recovery WAV possono essere ritrascritti con il modello e la lingua correnti. Il file originale resta disponibile finché non lo elimini esplicitamente.",
    );

    let list_body: Element<'_, Message> = if state.recovery_wavs.is_empty() {
        empty_state("Nessun audio da recuperare.", 70.0)
    } else {
        let mut col = Column::new().spacing(8).width(Length::Fill);
        for rec in &state.recovery_wavs {
            let label = format!("{} ({:.1} KiB)", rec.name, rec.size_bytes as f64 / 1024.0);
            col = col.push(
                row![
                    help_text(label),
                    container(text("")).width(Length::Fill),
                    neu_btn(
                        "Ritrascrivi",
                        false,
                        true,
                        false,
                        Some(Message::HistoryRecoverWav(rec.path.clone())),
                    ),
                    neu_btn(
                        "Elimina",
                        false,
                        true,
                        false,
                        Some(Message::AskConfirm(
                            "Eliminare questo audio da recuperare?".to_string(),
                            ConfirmAction::DeleteRecoveryWav(rec.path.clone()),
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

fn status_label(status: &str) -> &str {
    match status {
        "completed" => "Completata",
        "running" => "In corso",
        "recording" => "Registrazione",
        "transcribing" => "Trascrizione",
        "diarizing" => "Diarizzazione",
        "cancelled" => "Annullata",
        "error" => "Errore",
        "interrupted" => "Interrotta",
        other => other,
    }
}

fn model_label(model: &str) -> &str {
    match model {
        "large-v3" => "Whisper Large v3",
        "Qwen3-ASR-1.7B" => "Qwen3-ASR 1.7B",
        other => other,
    }
}
