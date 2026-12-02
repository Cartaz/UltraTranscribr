//! Meeting acquisition, pipeline status, recent meetings, and 3-view ReviewEditor
//! (`Lista compatta`, `Due colonne`, `Documento continuo`) matching `MeetingPage.qml` & `ReviewEditor.qml`.

use std::collections::BTreeSet;

use iced::widget::{Column, button, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding, Shadow};
use suite_ui::{NeuKind, NeuSurface, ThemeTokens, neu_inset, styles};
use ut_core::languages::{
    format_duration_hhmmss, format_timestamp_mmss, language_name, meeting_languages, model_name,
    status_name,
};
use ut_core::meeting_alignment::{effective_speaker_id, speaker_label};

use crate::state::{AppState, ChoiceItem, ConfirmAction, Message, ReviewLayoutMode};
use crate::widgets::{
    COLOR_MUTED_DARK, COLOR_SEG_ACTIVE, COLOR_SEG_BG, FONT_BOLD, accent_help, card, card_head,
    compact_action, empty_state, field_label, help_text, locked_field, metric_row, neu_btn,
    neu_combo, neu_field, neu_progress, status_dot,
};

pub fn view(state: &AppState) -> Element<'_, Message> {
    let top_row = row![view_acquisition_card(state), view_status_card(state)]
        .spacing(16)
        .align_y(Alignment::Start)
        .width(Length::Fill);

    let mut page_col = Column::new()
        .spacing(18)
        .padding(Padding {
            top: 2.0,
            right: 12.0,
            bottom: 24.0,
            left: 2.0,
        })
        .width(Length::Fill)
        .push(top_row)
        .push(view_recent_meetings(state));

    if state.selected_meeting.is_some() {
        page_col = page_col.push(view_review_area(state));
    }

    scrollable(page_col)
        .id(state.review_scroll_id.clone())
        .style(styles::neu_scrollbar)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn view_acquisition_card(state: &AppState) -> Element<'_, Message> {
    let busy = state.controller.is_meeting_busy();
    let mut col = Column::new().spacing(10).width(Length::Fill);

    col = col.push(card_head(None, "Acquisisci e analizza", vec![]));

    // Mode toggle: In tempo reale / Da registrazione
    col = col.push(
        row![
            neu_btn(
                "In tempo reale",
                !state.meeting_from_file,
                false,
                true,
                (!busy).then_some(Message::MeetingSetFromFile(false)),
            ),
            neu_btn(
                "Da registrazione",
                state.meeting_from_file,
                false,
                true,
                (!busy).then_some(Message::MeetingSetFromFile(true)),
            ),
        ]
        .spacing(10)
        .width(Length::Fill),
    );

    if !state.meeting_from_file {
        col = col.push(card_head(
            None,
            "Sorgenti",
            vec![
                neu_btn(
                    "Aggiorna",
                    false,
                    true,
                    false,
                    Some(Message::RefreshSources),
                ),
                neu_btn(
                    "Aggiungi sorgente",
                    false,
                    true,
                    false,
                    (!busy && state.meeting_sources.len() < 8).then_some(Message::MeetingAddSource),
                ),
            ],
        ));

        let kind_opts = vec![
            ChoiceItem::new("microphone", "Microfono"),
            ChoiceItem::new("system", "Sistema"),
            ChoiceItem::new("application", "Applicazione"),
        ];

        for (idx, src) in state.meeting_sources.iter().enumerate() {
            let sel_kind = kind_opts
                .iter()
                .find(|k| k.value == src.source)
                .cloned()
                .unwrap_or_else(|| kind_opts[0].clone());

            let dev_opts = source_input_options(state, &src.source);
            let sel_dev = dev_opts
                .iter()
                .find(|d| d.value == src.selected_input)
                .cloned()
                .or_else(|| dev_opts.first().cloned());

            let row_item = neu_inset(
                row![
                    text(format!("{}", idx + 1))
                        .size(13)
                        .font(FONT_BOLD)
                        .color(ThemeTokens::TEXT)
                        .width(Length::Fixed(20.0)),
                    container(neu_combo(kind_opts.clone(), Some(sel_kind), move |c| {
                        Message::MeetingEditSourceKind(idx, c)
                    }))
                    .width(Length::Fixed(130.0)),
                    neu_combo(dev_opts, sel_dev, move |c| {
                        Message::MeetingEditSourceInput(idx, c)
                    }),
                    neu_btn(
                        "×",
                        false,
                        true,
                        false,
                        (!busy && state.meeting_sources.len() > 1)
                            .then_some(Message::MeetingRemoveSource(idx)),
                    ),
                ]
                .spacing(7)
                .align_y(Alignment::Center)
                .padding(Padding::from([8, 9]))
                .width(Length::Fill),
            )
            .radius(ThemeTokens::CONTROL_RADIUS)
            .width(Length::Fill);

            col = col.push(row_item);
        }
    } else {
        let sel_txt = if state.meeting_draft_files.is_empty() {
            String::new()
        } else if state.meeting_draft_files.len() == 1 {
            state.meeting_draft_files[0].to_string_lossy().into_owned()
        } else {
            format!(
                "{} registrazioni selezionate",
                state.meeting_draft_files.len()
            )
        };
        col = col.push(
            column![
                field_label("Registrazioni audio o video"),
                row![
                    neu_field::<Message>(
                        "Nessun file selezionato",
                        &sel_txt,
                        None::<fn(String) -> Message>
                    ),
                    neu_btn(
                        "Seleziona file",
                        false,
                        false,
                        false,
                        (!busy).then_some(Message::MeetingBrowseFiles),
                    ),
                ]
                .spacing(8),
            ]
            .spacing(6),
        );
        for (i, p) in state.meeting_draft_files.iter().enumerate() {
            col = col.push(
                row![
                    help_text(p.to_string_lossy().into_owned()),
                    neu_btn(
                        "Rimuovi",
                        false,
                        true,
                        false,
                        Some(Message::MeetingRemoveDraftFile(i))
                    ),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
        }
    }

    // Motore riunioni (Qwen · Riunioni)
    col = col.push(
        column![
            field_label("Motore riunioni"),
            locked_field("Qwen · Riunioni"),
            neu_btn(
                if state.qwen_status.ready {
                    "Verifica modelli riunioni"
                } else {
                    "Prepara modelli riunioni"
                },
                false,
                false,
                false,
                (!busy && state.qwen_status.dependencies_ready)
                    .then_some(Message::MeetingPrepareQwen),
            ),
        ]
        .spacing(6),
    );

    // Language + Speakers row
    let lang_opts: Vec<ChoiceItem> = meeting_languages()
        .into_iter()
        .map(|l| ChoiceItem::new(l.code, l.label))
        .collect();
    let sel_lang = ChoiceItem::new(
        state.meeting_language.clone(),
        language_name(&state.meeting_language),
    );
    col = col.push(
        row![
            column![
                field_label(if state.meeting_from_file {
                    "Lingua predefinita"
                } else {
                    "Lingua"
                }),
                row![
                    neu_combo(lang_opts, Some(sel_lang), Message::MeetingSelectLanguage),
                    neu_btn(
                        "Predef.",
                        false,
                        true,
                        false,
                        Some(Message::MeetingResetLanguage)
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            ]
            .spacing(6)
            .width(Length::Fill),
            column![
                field_label(if state.meeting_from_file {
                    "Interlocutori predefiniti"
                } else {
                    "Interlocutori"
                }),
                neu_field(
                    "0",
                    &state.meeting_num_speakers_text,
                    Some(Message::MeetingEditSpeakers)
                ),
            ]
            .spacing(6)
            .width(Length::Fill),
        ]
        .spacing(12),
    );

    // Action buttons
    let can_start = !state.controller.is_busy()
        && !state.settings_dirty
        && state.qwen_status.ready
        && (!state.meeting_from_file || !state.meeting_draft_files.is_empty());
    let start_label = if state.meeting_from_file {
        if state.meeting_draft_files.len() > 1 {
            format!("Avvia batch ({})", state.meeting_draft_files.len())
        } else {
            "Analizza registrazione".to_string()
        }
    } else {
        "Avvia riunione".to_string()
    };

    col = col.push(
        row![
            neu_btn(
                start_label,
                true,
                false,
                false,
                can_start.then_some(Message::MeetingStart)
            ),
            neu_btn(
                "Termina e analizza",
                false,
                false,
                false,
                (state.meeting_runtime.status == "recording").then_some(Message::MeetingFinish),
            ),
            neu_btn(
                "Annulla",
                false,
                false,
                false,
                busy.then_some(Message::MeetingCancel)
            ),
        ]
        .spacing(9),
    );

    card(col).width(Length::Fill).into()
}

fn view_status_card(state: &AppState) -> Element<'_, Message> {
    let rt = &state.meeting_runtime;
    let busy = state.controller.is_meeting_busy();

    let sources_txt = if rt.sources_count > 0 {
        rt.sources_count.to_string()
    } else {
        "—".to_string()
    };
    let lang_txt = if rt.language.is_empty() {
        "Rilevamento auto…".to_string()
    } else {
        language_name(&rt.language).to_string()
    };

    let metrics_box = neu_inset(
        column![
            row![
                metric_row("Stato", status_name(&rt.status)),
                metric_row("Durata", format_duration_hhmmss(rt.duration_s)),
            ]
            .spacing(16),
            row![
                metric_row("Sorgenti", sources_txt),
                metric_row("Modello", model_name(&rt.model)),
            ]
            .spacing(16),
            row![
                metric_row("Lingua", lang_txt),
                container(text("")).width(Length::Fill),
            ]
            .spacing(16),
        ]
        .spacing(6)
        .padding(Padding::from([10, 13])),
    )
    .radius(ThemeTokens::CONTROL_RADIUS)
    .width(Length::Fill);

    let mut col = column![
        card_head(None, "Pipeline riunione", vec![status_dot(busy)]),
        metrics_box,
        field_label("Trascrizione"),
        neu_progress(rt.progress),
        field_label("Diarizzazione"),
        neu_progress(rt.diarization_progress),
    ]
    .spacing(10)
    .width(Length::Fill);

    if !rt.processing_stage.is_empty() {
        col = col.push(help_text(rt.processing_stage.clone()));
    }
    if !rt.error.is_empty() {
        col = col.push(accent_help(rt.error.clone()));
    }

    card(col).width(Length::Fill).into()
}

fn view_recent_meetings(state: &AppState) -> Element<'_, Message> {
    let body: Element<'_, Message> = if state.meetings_list.is_empty() {
        empty_state("Nessuna riunione salvata.", 60.0)
    } else {
        let selected_id = state
            .selected_meeting
            .as_ref()
            .map(|m| m.session.id.as_str())
            .unwrap_or("");
        let mut list = Column::new().spacing(10).width(Length::Fill);
        for m in state.meetings_list.iter().take(12) {
            let is_sel = m.id == selected_id;
            let subtitle = format!(
                "{} · {} · {}",
                status_name(&m.status),
                language_name(&m.language),
                m.source
            );
            let preview = if m.text_preview.is_empty() {
                "Nessun testo"
            } else {
                m.text_preview.as_str()
            };
            let item_btn = button(
                column![
                    text(m.display_name.clone())
                        .size(14)
                        .font(FONT_BOLD)
                        .color(ThemeTokens::TEXT),
                    text(subtitle).size(11).color(COLOR_MUTED_DARK),
                    text(preview).size(12).color(ThemeTokens::MUTED),
                ]
                .spacing(3)
                .padding(Padding::from([12, 14]))
                .width(Length::Fill),
            )
            .width(Length::Fill)
            .padding(0)
            .style(|_, _| button::Style {
                background: None,
                text_color: ThemeTokens::TEXT,
                border: Border::default(),
                shadow: Shadow::default(),
            })
            .on_press(Message::MeetingSelect(m.id.clone()));

            let surface = NeuSurface::new(
                item_btn,
                if is_sel {
                    NeuKind::Inset
                } else {
                    NeuKind::RaisedSoft
                },
            )
            .radius(ThemeTokens::CONTROL_RADIUS)
            .focused(is_sel)
            .width(Length::Fill);

            let del_id = m.id.clone();
            list = list.push(
                row![
                    surface,
                    neu_btn(
                        "Elimina",
                        false,
                        true,
                        false,
                        Some(Message::AskConfirm(
                            "Eliminare questa riunione e il relativo audio?".to_string(),
                            ConfirmAction::DeleteMeeting(del_id),
                        )),
                    ),
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            );
        }
        list.into()
    };

    card(
        column![
            card_head(
                None,
                "Riunioni recenti",
                vec![neu_btn(
                    "Aggiorna",
                    false,
                    true,
                    false,
                    Some(Message::HistoryRefresh),
                )],
            ),
            body,
        ]
        .spacing(10),
    )
    .into()
}

fn view_review_area(state: &AppState) -> Element<'_, Message> {
    let Some(ref loaded) = state.selected_meeting else {
        return container(text("")).into();
    };
    let meta = &loaded.metadata;
    let meeting_title = if !loaded.session.name.is_empty() {
        loaded.session.name.clone()
    } else {
        "Revisione".to_string()
    };

    // Audio player bar (`AudioPlayer.qml`)
    let play_icon = if state.audio_playing { "Pausa" } else { "Play" };
    let progress_pct = if state.audio_duration_s > 0.0 {
        ((state.audio_position_s / state.audio_duration_s) * 100.0).round() as u32
    } else {
        0
    };
    let player_bar = neu_inset(
        row![
            button(
                text(play_icon)
                    .size(14)
                    .color(if state.review_audio_available {
                        ThemeTokens::TEXT
                    } else {
                        COLOR_MUTED_DARK
                    }),
            )
            .padding(Padding::from([4, 8]))
            .style(|_, _| button::Style {
                background: None,
                text_color: ThemeTokens::TEXT,
                border: Border::default(),
                shadow: Shadow::default(),
            })
            .on_press_maybe(
                state
                    .review_audio_available
                    .then_some(Message::AudioTogglePlay)
            ),
            text(format!(
                "{} / {}",
                format_timestamp_mmss(state.audio_position_s),
                format_timestamp_mmss(state.audio_duration_s)
            ))
            .size(12)
            .color(ThemeTokens::TEXT),
            neu_progress(progress_pct),
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .padding(Padding::from([10, 14]))
        .width(Length::Fill),
    )
    .radius(20.0)
    .width(Length::Fill);

    // Collect known speaker IDs
    let mut speaker_ids: BTreeSet<String> = BTreeSet::new();
    for seg in &meta.review_segments {
        if let Some(s) = seg.speaker_id.as_deref()
            && !s.is_empty()
        {
            speaker_ids.insert(s.to_string());
        }
        if let Some(s) = seg.speaker_override.as_deref()
            && !s.is_empty()
        {
            speaker_ids.insert(s.to_string());
        }
    }
    for k in meta.speaker_names.keys() {
        speaker_ids.insert(k.clone());
    }
    let speaker_list: Vec<String> = speaker_ids.into_iter().collect();

    let mut left_col = Column::new()
        .spacing(10)
        .width(Length::Fill)
        .push(card_head(None, meeting_title, vec![]))
        .push(player_bar);

    if !state.review_audio_available {
        left_col = left_col.push(help_text(
            "Originale non disponibile. Le registrazioni precedenti possono contenere soltanto audio elaborato; la qualità originale non può essere ricostruita.",
        ));
    }

    let sid = loaded.session.id.clone();
    left_col = left_col.push(
        row![
            compact_action("Esporta .txt", Some(Message::MeetingExport("txt".into()))),
            compact_action("Esporta .srt", Some(Message::MeetingExport("srt".into()))),
            compact_action(
                "Elimina audio",
                state.review_audio_available.then(|| Message::AskConfirm(
                    "Eliminare l’audio della riunione?".to_string(),
                    ConfirmAction::DeleteMeetingAudio(sid),
                )),
            ),
        ]
        .spacing(6),
    );

    // Rerun diarization controls
    left_col = left_col.push(
        row![
            column![
                field_label("Interlocutori per il ricalcolo"),
                neu_field(
                    "0",
                    &state.review_rerun_speakers_text,
                    Some(Message::MeetingRerunSpeakersChanged),
                ),
            ]
            .spacing(6)
            .width(Length::Fill),
            neu_btn(
                "Ricalcola",
                true,
                false,
                false,
                (state.review_audio_available && !state.controller.is_busy())
                    .then_some(Message::MeetingRerunDiarization),
            ),
        ]
        .spacing(12)
        .align_y(Alignment::End),
    );

    // Speaker name editor list
    left_col = left_col.push(
        text(format!("Interlocutori ({})", speaker_list.len()))
            .size(18)
            .font(FONT_BOLD)
            .color(ThemeTokens::TEXT),
    );
    for (idx, spk_id) in speaker_list.iter().enumerate() {
        let draft_val = state
            .review_speaker_name_drafts
            .get(spk_id)
            .cloned()
            .unwrap_or_else(|| speaker_label(Some(spk_id), &meta.speaker_names));
        let spk_edit = spk_id.clone();
        let spk_commit = spk_id.clone();
        let inp = text_input("Nome interlocutore", &draft_val)
            .size(14)
            .padding(Padding::from([8, 12]))
            .style(styles::neu_text_input)
            .on_input(move |v| Message::MeetingEditSpeakerName(spk_edit.clone(), v))
            .on_submit(Message::MeetingCommitSpeakerName(spk_commit));

        left_col = left_col.push(
            row![
                text(format!("Speaker {}", idx + 1))
                    .size(12)
                    .font(FONT_BOLD)
                    .color(ThemeTokens::MUTED)
                    .width(Length::Fixed(85.0)),
                neu_inset(inp)
                    .radius(ThemeTokens::CONTROL_RADIUS)
                    .width(Length::Fill),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );
    }

    // Collapsible Transcript raw originale
    let raw_label = if state.review_raw_expanded {
        "- Transcript raw originale"
    } else {
        "+ Transcript raw originale"
    };
    left_col = left_col.push(
        button(text(raw_label).size(13).color(ThemeTokens::TEXT))
            .padding(Padding::from([4, 0]))
            .style(|_, _| button::Style {
                background: None,
                text_color: ThemeTokens::TEXT,
                border: Border::default(),
                shadow: Shadow::default(),
            })
            .on_press(Message::MeetingToggleRawTranscript),
    );
    if state.review_raw_expanded {
        left_col = left_col.push(
            neu_inset(
                scrollable(
                    container(
                        text(loaded.session.text.as_str())
                            .size(13)
                            .color(ThemeTokens::TEXT),
                    )
                    .padding(10)
                    .width(Length::Fill),
                )
                .style(styles::neu_scrollbar)
                .height(Length::Fixed(180.0)),
            )
            .radius(ThemeTokens::CONTROL_RADIUS)
            .width(Length::Fill),
        );
    }

    let left_card = card(left_col).width(Length::FillPortion(7));

    // Right card: Interventi (3-view ReviewEditor)
    let can_undo = !meta.review_undo.is_empty();
    let can_redo = !meta.review_redo.is_empty();

    let mode_bar = row![
        neu_combo(
            vec![
                ReviewLayoutMode::Compact,
                ReviewLayoutMode::Columns,
                ReviewLayoutMode::Document,
            ],
            Some(state.review_mode),
            Message::MeetingSetReviewMode,
        ),
        neu_btn(
            if state.review_following {
                "Pausa sincronizzazione"
            } else {
                "Riprendi sincronizzazione"
            },
            state.review_following,
            true,
            false,
            Some(Message::MeetingToggleFollow),
        ),
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .width(Length::Fill);

    let mut speaker_choices = vec![ChoiceItem::new("", "Assegnazione automatica")];
    for spk_id in &speaker_list {
        speaker_choices.push(ChoiceItem::new(
            spk_id.clone(),
            speaker_label(Some(spk_id), &meta.speaker_names),
        ));
    }

    // Windowed rendering for large transcripts (render max 40 visible around selected/top so RAM & frame time stay tiny!)
    let seg_count = meta.review_segments.len();
    let segments_view: Element<'_, Message> = match state.review_mode {
        ReviewLayoutMode::Columns => {
            let mut idx_col = Column::new().spacing(5).width(Length::Fill);
            for (idx, seg) in meta.review_segments.iter().enumerate().take(60) {
                let lbl = speaker_label(effective_speaker_id(seg), &meta.speaker_names);
                let txt = state
                    .review_draft_edits
                    .get(&idx)
                    .map(String::as_str)
                    .unwrap_or(&seg.text);
                let snippet: String = txt.chars().take(42).collect();
                let entry_lbl = format!(
                    "{} · {}\n{}",
                    format_timestamp_mmss(seg.start),
                    lbl,
                    snippet
                );
                idx_col = idx_col.push(neu_btn(
                    entry_lbl,
                    state.review_selected_index == idx,
                    true,
                    true,
                    Some(Message::MeetingSelectSegment(idx)),
                ));
            }
            let detail: Element<'_, Message> = meta
                .review_segments
                .get(state.review_selected_index)
                .map(|seg| {
                    render_segment_row(
                        state,
                        state.review_selected_index,
                        seg,
                        &meta.speaker_names,
                        &speaker_choices,
                        true,
                    )
                })
                .unwrap_or_else(|| empty_state("Nessun segmento", 100.0));

            row![
                scrollable(idx_col)
                    .style(styles::neu_scrollbar)
                    .width(Length::Fixed(210.0))
                    .height(Length::Fixed(520.0)),
                container(detail).width(Length::Fill),
            ]
            .spacing(10)
            .width(Length::Fill)
            .into()
        }
        ReviewLayoutMode::Compact | ReviewLayoutMode::Document => {
            let doc_mode = state.review_mode == ReviewLayoutMode::Document;
            let mut list_col = Column::new()
                .spacing(if doc_mode { 2 } else { 8 })
                .width(Length::Fill);
            let display_limit = seg_count.min(60);
            for (idx, seg) in meta.review_segments.iter().enumerate().take(display_limit) {
                list_col = list_col.push(render_segment_row(
                    state,
                    idx,
                    seg,
                    &meta.speaker_names,
                    &speaker_choices,
                    doc_mode,
                ));
            }
            if seg_count > display_limit {
                list_col = list_col.push(help_text(format!(
                    "Mostrati {display_limit} di {seg_count} interventi."
                )));
            }
            scrollable(list_col)
                .style(styles::neu_scrollbar)
                .height(Length::Fixed(540.0))
                .width(Length::Fill)
                .into()
        }
    };

    let right_card = card(
        column![
            card_head(
                None,
                "Interventi",
                vec![
                    neu_btn(
                        "Annulla",
                        false,
                        true,
                        false,
                        can_undo.then_some(Message::MeetingUndo)
                    ),
                    neu_btn(
                        "Ripristina",
                        false,
                        true,
                        false,
                        can_redo.then_some(Message::MeetingRedo)
                    ),
                    help_text(state.review_draft_status.clone()),
                ],
            ),
            mode_bar,
            segments_view,
        ]
        .spacing(10),
    )
    .width(Length::FillPortion(13));

    row![left_card, right_card]
        .spacing(16)
        .align_y(Alignment::Start)
        .width(Length::Fill)
        .into()
}

fn render_segment_row<'a>(
    state: &'a AppState,
    idx: usize,
    seg: &'a ut_core::meeting_alignment::ReviewSegment,
    speaker_names: &'a std::collections::HashMap<String, String>,
    speaker_choices: &[ChoiceItem],
    document_mode: bool,
) -> Element<'a, Message> {
    let active = state.review_active_indices.contains(&idx);
    let has_overlap = !seg.overlap_speakers.is_empty();
    let eff_spk = effective_speaker_id(seg);
    let spk_label = speaker_label(eff_spk, speaker_names);
    let text_val = state
        .review_draft_edits
        .get(&idx)
        .map(String::as_str)
        .unwrap_or(&seg.text);

    let time_row = row![
        compact_action(
            format_timestamp_mmss(seg.start),
            Some(Message::AudioSeekSeconds(seg.start)),
        ),
        help_text(format!("– {}", format_timestamp_mmss(seg.end))),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let chosen_spk = seg
        .speaker_override
        .as_deref()
        .and_then(|ov| speaker_choices.iter().find(|c| c.value == ov).cloned())
        .unwrap_or_else(|| ChoiceItem::new("", spk_label));

    let spk_combo = neu_combo(speaker_choices.to_vec(), Some(chosen_spk), move |c| {
        Message::MeetingSetSegmentSpeaker(idx, c)
    });

    let editor = text_input("", text_val)
        .size(14)
        .padding(Padding::from([6, 8]))
        .style(styles::neu_text_input)
        .on_input(move |v| Message::MeetingEditSegmentText(idx, v))
        .on_submit(Message::MeetingSaveDraftsNow)
        .width(Length::Fill);

    let mut seg_col = column![time_row, spk_combo, editor]
        .spacing(6)
        .padding(10)
        .width(Length::Fill);

    if has_overlap || seg.uncertain {
        seg_col = seg_col.push(accent_help(if has_overlap {
            "Voci sovrapposte"
        } else {
            "Interlocutore incerto"
        }));
    }

    let bg = if active {
        COLOR_SEG_ACTIVE
    } else if document_mode {
        ThemeTokens::SURFACE
    } else {
        COLOR_SEG_BG
    };
    let show_accent_border = active || seg.uncertain || has_overlap;

    container(seg_col)
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(bg)),
            border: Border {
                color: if show_accent_border {
                    ThemeTokens::ACCENT
                } else {
                    Color::TRANSPARENT
                },
                width: if show_accent_border { 1.0 } else { 0.0 },
                radius: 10.0.into(),
            },
            ..container::Style::default()
        })
        .into()
}

fn source_input_options(state: &AppState, kind: &str) -> Vec<ChoiceItem> {
    match kind {
        "application" => {
            if state.inventory.streams.is_empty() {
                vec![ChoiceItem::new("", "Nessuna applicazione audio")]
            } else {
                state
                    .inventory
                    .streams
                    .iter()
                    .map(|s| ChoiceItem::new(s.id.to_string(), s.display_name()))
                    .collect()
            }
        }
        "system" => {
            let mut opts = vec![ChoiceItem::new("", "Rilevamento automatico")];
            for m in &state.inventory.monitors {
                opts.push(ChoiceItem::new(m.name.clone(), m.description.clone()));
            }
            opts
        }
        _ => {
            let mut opts = vec![ChoiceItem::new("", "Rilevamento automatico")];
            for m in &state.inventory.microphones {
                opts.push(ChoiceItem::new(m.name.clone(), m.description.clone()));
            }
            opts
        }
    }
}
