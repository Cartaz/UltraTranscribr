//! Review of a meeting: speakers, audio and the editable segment list.

use iced::widget::{
    Column, button, column, container, keyed_column, row, scrollable, text, text_editor, text_input,
};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding};
use serde_json::Value;
use suite_ui::{ThemeTokens, neu_inset, styles};
use ut_core::languages::{format_timestamp_mmss, source_name};
use ut_core::meeting_alignment::{ReviewSegment, effective_speaker_id, speaker_label};

use crate::review::{
    EDITOR_PADDING, EDITOR_SIZE, INDEX_ROW, LIST_HEIGHT, NOTE_SIZE, ROW_GAP, ROW_HEADER,
    ROW_PADDING, ReviewMsg, has_overlap, segment_note,
};
use crate::state::{
    AppState, ChoiceItem, ConfirmAction, Message, PlayerMsg, PlayerTarget, ReviewLayoutMode,
};
use crate::views::player;
use crate::widgets::{
    COLOR_SEG_ACTIVE, COLOR_SEG_BG, FONT_BOLD, accent_help, card, card_head, compact_action,
    empty_state, field_label, help_text, neu_btn, neu_combo, neu_field, segment_editor,
    virtual_text,
};

const LIST_PADDING: Padding = Padding {
    top: 0.0,
    right: 16.0,
    bottom: 0.0,
    left: 0.0,
};

pub fn view(state: &AppState) -> Element<'_, Message> {
    row![
        card(view_details(state)).width(Length::FillPortion(7)),
        card(view_segments(state)).width(Length::FillPortion(13)),
    ]
    .spacing(16)
    .align_y(Alignment::Start)
    .width(Length::Fill)
    .into()
}

fn send(message: ReviewMsg) -> Message {
    Message::Review(message)
}

fn view_details(state: &AppState) -> Element<'_, Message> {
    let review = &state.review;
    let Some(loaded) = &review.loaded else {
        return text("").into();
    };
    let has_audio = state.meeting_audio.is_some();
    let mut col = Column::new()
        .spacing(10)
        .width(Length::Fill)
        .push(card_head(None, review.title(), vec![]))
        .push(player::view(state, PlayerTarget::Meeting));

    for track in tracks(&loaded.metadata.acquisition) {
        col = col.push(help_text(track));
    }
    if !has_audio {
        col = col.push(help_text(
            "Originale non disponibile. Le registrazioni precedenti possono contenere soltanto audio elaborato; la qualità originale non può essere ricostruita.",
        ));
    }
    col = col.push(
        row![
            compact_action("Esporta .txt", Some(send(ReviewMsg::Export("txt")))),
            compact_action("Esporta .srt", Some(send(ReviewMsg::Export("srt")))),
            compact_action(
                "Elimina audio",
                has_audio.then(|| Message::AskConfirm(
                    "Eliminare l’audio della riunione?".to_string(),
                    ConfirmAction::DeleteMeetingAudio(loaded.session.id.clone()),
                )),
            ),
        ]
        .spacing(6),
    );
    col = col.push(
        row![
            column![
                field_label("Interlocutori per il ricalcolo"),
                neu_field(
                    "0",
                    &review.rerun_speakers,
                    Some(|v| send(ReviewMsg::RerunSpeakers(v))),
                ),
            ]
            .spacing(6)
            .width(Length::Fill),
            neu_btn(
                "Ricalcola",
                true,
                false,
                false,
                (has_audio && review.is_settled() && !state.controller.is_busy())
                    .then(|| send(ReviewMsg::Rerun)),
            ),
        ]
        .spacing(12)
        .align_y(Alignment::End),
    );
    if review.quality_notice {
        col = col.push(accent_help(
            "Ci sono tratti da riascoltare: gli avvisi di qualità sono conservati con la trascrizione",
        ));
    }

    col = col.push(
        text(format!("Interlocutori ({})", review.speakers.len()))
            .size(18)
            .font(FONT_BOLD)
            .color(ThemeTokens::TEXT),
    );
    for (index, speaker) in review.speakers.iter().enumerate() {
        let draft = review.name_drafts.get(&speaker.id);
        let (edit, commit) = (speaker.id.clone(), speaker.id.clone());
        let input = text_input("Nome interlocutore", draft.unwrap_or(&speaker.label))
            .size(14)
            .padding(Padding::from([8, 12]))
            .style(styles::neu_text_input)
            .on_input(move |v| send(ReviewMsg::EditName(edit.clone(), v)))
            .on_submit(send(ReviewMsg::CommitName(commit)));
        let mut line = row![
            text(format!("Speaker {}", index + 1))
                .size(12)
                .font(FONT_BOLD)
                .color(ThemeTokens::MUTED)
                .width(Length::Fixed(78.0)),
            neu_inset(input)
                .radius(ThemeTokens::CONTROL_RADIUS)
                .width(Length::Fill),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        if draft.is_some_and(|d| *d != speaker.label) {
            line = line.push(compact_action(
                "Salva",
                Some(send(ReviewMsg::CommitName(speaker.id.clone()))),
            ));
        }
        col = col.push(line);
    }

    col = col.push(disclosure(
        if review.raw_expanded {
            "- Transcript raw originale"
        } else {
            "+ Transcript raw originale"
        },
        ReviewMsg::ToggleRaw,
    ));
    if review.raw_expanded {
        col = col.push(text_box(&loaded.session.text));
    }
    col.into()
}

/// The sources a meeting was recorded from.
fn tracks(acquisition: &Value) -> Vec<String> {
    let field = |track: &Value, key: &str| {
        track
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    acquisition
        .get("sources")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|track| {
            let label = field(track, "label");
            let label = if label.is_empty() {
                source_name(&field(track, "source")).to_string()
            } else {
                label
            };
            let input = field(track, "selected_input");
            let input = if input.is_empty() {
                "Automatico"
            } else {
                &input
            };
            format!("{label} · {input}")
        })
        .collect()
}

fn disclosure<'a>(label: &'a str, message: ReviewMsg) -> Element<'a, Message> {
    button(text(label).size(13).color(ThemeTokens::TEXT))
        .padding(Padding::from([4, 0]))
        .style(plain_button)
        .on_press(send(message))
        .into()
}

fn plain_button(_: &iced::Theme, _: button::Status) -> button::Style {
    button::Style {
        background: None,
        text_color: ThemeTokens::TEXT,
        border: Border::default(),
        ..button::Style::default()
    }
}

fn text_box(content: &str) -> Element<'_, Message> {
    neu_inset(
        scrollable(
            container(virtual_text(
                content,
                13.0,
                iced::Font::DEFAULT,
                ThemeTokens::TEXT,
            ))
            .padding(10)
            .width(Length::Fill),
        )
        .style(styles::neu_scrollbar)
        .height(Length::Fixed(180.0)),
    )
    .radius(ThemeTokens::CONTROL_RADIUS)
    .width(Length::Fill)
    .into()
}

fn view_segments(state: &AppState) -> Element<'_, Message> {
    let review = &state.review;
    let mut actions = vec![
        neu_btn(
            "Annulla",
            false,
            true,
            false,
            review.can_undo().then(|| send(ReviewMsg::Undo)),
        ),
        neu_btn(
            "Ripristina",
            false,
            true,
            false,
            review.can_redo().then(|| send(ReviewMsg::Redo)),
        ),
        help_text(review.status()),
    ];
    if review.has_save_error() {
        actions.push(neu_btn(
            "Riprova salvataggio",
            true,
            true,
            false,
            (!review.is_saving()).then(|| send(ReviewMsg::SaveNow)),
        ));
    }
    let mut col = column![card_head(None, "Interventi", actions)].spacing(10);

    if !review.recovered_drafts.is_empty() {
        col = col.push(disclosure(
            if review.conflicts_expanded {
                "Nascondi bozze da recuperare"
            } else {
                "Mostra bozze da recuperare"
            },
            ReviewMsg::ToggleConflicts,
        ));
        if review.conflicts_expanded {
            col = col.push(text_box(&review.recovered_drafts)).push(neu_btn(
                "Copia",
                false,
                true,
                false,
                Some(Message::Copy(review.recovered_drafts.clone())),
            ));
        }
    }

    col = col.push(
        row![
            neu_combo(
                vec![
                    ReviewLayoutMode::Compact,
                    ReviewLayoutMode::Columns,
                    ReviewLayoutMode::Document,
                ],
                Some(review.mode),
                |mode| send(ReviewMsg::SetMode(mode)),
            ),
            neu_btn(
                if review.following {
                    "Pausa sincronizzazione"
                } else {
                    "Riprendi sincronizzazione"
                },
                review.following,
                true,
                false,
                Some(send(ReviewMsg::ToggleFollow)),
            ),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    );

    let body = if review.segments().is_empty() {
        empty_state("Nessun intervento.", 100.0)
    } else if review.mode == ReviewLayoutMode::Columns {
        row![view_index(state), view_selected(state)]
            .spacing(10)
            .into()
    } else {
        view_list(state)
    };
    col.push(body).into()
}

fn view_list(state: &AppState) -> Element<'_, Message> {
    let review = &state.review;
    let document = review.mode == ReviewLayoutMode::Document;
    let rows = review.visible_rows();
    let spacing = if document { 2.0 } else { 8.0 };

    // Keyed, so that focus and cursor stay with their segment while the list scrolls.
    let list = keyed_column(rows.clone().map(|index| (index, view_row(state, index))))
        .spacing(spacing)
        .width(Length::Fill);
    let content = column![
        container(text("")).height(Length::Fixed(review.space_before(&rows))),
        list,
        container(text("")).height(Length::Fixed(review.space_after(&rows) + spacing)),
    ]
    .padding(LIST_PADDING);
    scrollable(content)
        .id(review.list_id.clone())
        .on_scroll(|viewport| send(ReviewMsg::Scrolled(viewport)))
        .style(styles::neu_scrollbar)
        .width(Length::Fill)
        .height(Length::Fixed(LIST_HEIGHT))
        .into()
}

fn view_index(state: &AppState) -> Element<'_, Message> {
    let review = &state.review;
    let count = review.segments().len();
    let rows = review.visible_index();
    let before = rows.start as f32 * INDEX_ROW;
    let after = (count - rows.end) as f32 * INDEX_ROW;
    let mut list = column![container(text("")).height(Length::Fixed(before))];
    for index in rows {
        list = list.push(view_index_row(state, index));
    }
    list = list.push(container(text("")).height(Length::Fixed(after)));
    scrollable(list.padding(LIST_PADDING))
        .id(review.index_id.clone())
        .on_scroll(|viewport| send(ReviewMsg::IndexScrolled(viewport)))
        .style(styles::neu_scrollbar)
        .width(Length::Fixed(210.0))
        .height(Length::Fixed(LIST_HEIGHT))
        .into()
}

fn view_index_row(state: &AppState, index: usize) -> Element<'_, Message> {
    let review = &state.review;
    let segment = &review.segments()[index];
    let snippet: String = review.text_of(index).chars().take(48).collect();
    let selected = review.selected == index;
    let head = format!(
        "{} · {}",
        format_timestamp_mmss(segment.start),
        automatic_label(state, segment, true)
    );
    let entry = button(
        column![
            text(head)
                .size(12)
                .font(FONT_BOLD)
                .color(if selected {
                    ThemeTokens::ACCENT
                } else {
                    ThemeTokens::TEXT
                })
                .wrapping(text::Wrapping::None),
            text(snippet).size(12).color(ThemeTokens::MUTED),
        ]
        .spacing(2)
        .padding(Padding::from([6, 8])),
    )
    .padding(0)
    .width(Length::Fill)
    .height(Length::Fixed(INDEX_ROW - 5.0))
    .clip(true)
    .style(move |_, _| button::Style {
        background: Some(Background::Color(if selected {
            COLOR_SEG_ACTIVE
        } else {
            COLOR_SEG_BG
        })),
        text_color: ThemeTokens::TEXT,
        border: accent_border(selected),
        ..button::Style::default()
    })
    .on_press(send(ReviewMsg::Select(index)));
    container(entry).height(Length::Fixed(INDEX_ROW)).into()
}

fn view_selected(state: &AppState) -> Element<'_, Message> {
    let index = state.review.selected;
    scrollable(
        keyed_column([(index, view_row(state, index))])
            .padding(LIST_PADDING)
            .width(Length::Fill),
    )
    .style(styles::neu_scrollbar)
    .width(Length::Fill)
    .height(Length::Fixed(LIST_HEIGHT))
    .into()
}

/// The speaker shown for a segment; `with_override` also considers the manual assignment.
fn automatic_label(state: &AppState, segment: &ReviewSegment, with_override: bool) -> String {
    let Some(loaded) = &state.review.loaded else {
        return String::new();
    };
    let speaker = if with_override {
        effective_speaker_id(segment)
    } else {
        segment.speaker_id.as_deref()
    };
    speaker_label(speaker, &loaded.metadata.speaker_names)
}

fn view_row(state: &AppState, index: usize) -> Element<'_, Message> {
    let review = &state.review;
    let Some(segment) = review.segments().get(index) else {
        return text("").into();
    };
    let active = review.active.contains(&index);
    let note = segment_note(segment);

    let automatic = ChoiceItem::new(
        "",
        format!("Automatico · {}", automatic_label(state, segment, false)),
    );
    let choices: Vec<ChoiceItem> = std::iter::once(automatic.clone())
        .chain(
            review
                .speakers
                .iter()
                .map(|s| ChoiceItem::new(s.id.clone(), s.label.clone())),
        )
        .collect();
    let chosen = segment
        .speaker_override
        .as_deref()
        .and_then(|id| choices.iter().find(|c| c.value == id).cloned())
        .unwrap_or(automatic);

    let header = row![
        compact_action(
            format_timestamp_mmss(segment.start),
            state
                .meeting_audio
                .is_some()
                .then(|| Message::Player(PlayerTarget::Meeting, PlayerMsg::Seek(segment.start))),
        ),
        help_text(format!("– {}", format_timestamp_mmss(segment.end))),
        neu_combo(choices, Some(chosen), move |c| {
            send(ReviewMsg::SetSpeaker(index, c))
        }),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .height(Length::Fixed(ROW_HEADER));

    let editor: Element<'_, Message> = match review.editor(index) {
        Some(content) => text_editor(content)
            .size(EDITOR_SIZE)
            .padding(EDITOR_PADDING)
            .style(segment_editor)
            .on_action(move |action| send(ReviewMsg::Edit(index, action)))
            .into(),
        None => text(review.text_of(index)).size(EDITOR_SIZE).into(),
    };
    let mut body = column![
        header,
        container(editor).height(Length::Fixed(review.editor_height(index)))
    ]
    .spacing(ROW_GAP)
    .padding(ROW_PADDING)
    .width(Length::Fill);
    let flagged = active || segment.uncertain || has_overlap(segment);
    if let Some(note) = note {
        body = body.push(text(note).size(NOTE_SIZE).color(ThemeTokens::ACCENT));
    }

    let background = if active {
        COLOR_SEG_ACTIVE
    } else if review.mode == ReviewLayoutMode::Document {
        ThemeTokens::SURFACE
    } else {
        COLOR_SEG_BG
    };
    container(body)
        .width(Length::Fill)
        .height(Length::Fixed(review.row_height(index)))
        .style(move |_| container::Style {
            background: Some(Background::Color(background)),
            border: accent_border(flagged),
            ..container::Style::default()
        })
        .into()
}

fn accent_border(visible: bool) -> Border {
    Border {
        color: if visible {
            ThemeTokens::ACCENT
        } else {
            Color::TRANSPARENT
        },
        width: if visible { 1.0 } else { 0.0 },
        radius: 10.0.into(),
    }
}
