//! Meetings: acquisition, queue, progress and recent meetings.

use iced::widget::{Column, button, column, container, row, scrollable, text};
use iced::{Alignment, Border, Element, Length, Padding};
use suite_ui::{NeuKind, NeuSurface, ThemeTokens, neu_inset, styles};
use ut_core::languages::{
    format_duration_hhmmss, language_name, meeting_languages, model_name, source_name, status_name,
};
use ut_infra::controller::MeetingBatchJob;

use crate::state::{AppState, ChoiceItem, ConfirmAction, MAX_MEETING_SOURCES, Message};
use crate::views::review;
use crate::widgets::{
    COLOR_MUTED_DARK, FONT_BOLD, accent_help, card, card_head, empty_state, field_label, help_text,
    locked_field, metric_row, neu_btn, neu_combo, neu_field, neu_progress, status_dot,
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
        .push(top_row);
    if !state.meeting_queue.is_empty() {
        page_col = page_col.push(view_queue(state));
    }
    page_col = page_col.push(view_recent_meetings(state));
    if state.review.id().is_some() {
        page_col = page_col.push(review::view(state));
    }

    scrollable(page_col)
        .id(state.meeting_scroll.clone())
        .style(styles::neu_scrollbar)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn view_acquisition_card(state: &AppState) -> Element<'_, Message> {
    let busy = state.meeting_starting
        || state.controller.is_meeting_busy()
        || state.controller.is_batch_busy();
    let mut col = Column::new().spacing(10).width(Length::Fill);

    col = col.push(card_head(None, "Acquisisci e analizza", vec![]));

    col = col.push(
        row![
            neu_btn(
                "In tempo reale",
                !state.meeting_from_file,
                false,
                true,
                Some(Message::MeetingSetFromFile(false)),
            ),
            neu_btn(
                "Da registrazione",
                state.meeting_from_file,
                false,
                true,
                Some(Message::MeetingSetFromFile(true)),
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
                    (!busy && state.meeting_sources.len() < MAX_MEETING_SOURCES)
                        .then_some(Message::MeetingAddSource),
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

            let dev_opts = state.source_inputs(&src.source);
            let sel_dev = dev_opts
                .iter()
                .find(|d| d.value == src.selected_input)
                .cloned();

            let row_item = neu_inset(
                row![
                    text(format!("{}", idx + 1))
                        .size(13)
                        .font(FONT_BOLD)
                        .color(ThemeTokens::TEXT)
                        .width(Length::Fixed(20.0)),
                    container(neu_combo(kind_opts.clone(), Some(sel_kind), move |c| {
                        Message::MeetingSourceKind(idx, c)
                    }))
                    .width(Length::Fixed(130.0)),
                    neu_combo(dev_opts, sel_dev, move |c| {
                        Message::MeetingSourceInput(idx, c)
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
        let sel_txt = if state.meeting_drafts.is_empty() {
            String::new()
        } else if state.meeting_drafts.len() == 1 {
            state.meeting_drafts[0].path.to_string_lossy().into_owned()
        } else {
            format!("{} registrazioni selezionate", state.meeting_drafts.len())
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
                        Some(Message::MeetingBrowse),
                    ),
                ]
                .spacing(8),
            ]
            .spacing(6),
        );
        for index in 0..state.meeting_drafts.len() {
            col = col.push(view_draft(state, index));
        }
    }

    col = col.push(view_engine(state, busy));

    let lang_opts = language_choices();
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
                    &state.meeting_speakers,
                    Some(Message::MeetingEditSpeakers)
                ),
            ]
            .spacing(6)
            .width(Length::Fill),
        ]
        .spacing(12),
    );

    let engine_ready = !state.settings_dirty
        && state.meeting_models.ready
        && !state.meeting_models.transcription_model_missing;
    let can_start = if state.meeting_from_file {
        // A running queue accepts more recordings.
        engine_ready
            && !state.meeting_drafts.is_empty()
            && (state.controller.is_batch_busy() || !state.controller.is_busy())
    } else {
        engine_ready && !state.meeting_starting && !state.controller.is_busy()
    };
    let start_label = if state.meeting_from_file {
        if state.meeting_drafts.len() > 1 {
            format!("Avvia batch ({})", state.meeting_drafts.len())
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

    let sources_txt = if rt.sources.is_empty() {
        "—".to_string()
    } else {
        rt.sources
            .iter()
            .map(|s| source_name(s))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let lang_txt = if rt.language.is_empty() {
        "—".to_string()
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
    let body: Element<'_, Message> = if state.meetings.is_empty() {
        empty_state("Nessuna riunione salvata.", 60.0)
    } else {
        let selected_id = state.review.id().unwrap_or("");
        let mut list = Column::new().spacing(10).width(Length::Fill);
        for m in &state.meetings {
            let is_sel = m.id == selected_id;
            let subtitle = format!(
                "{} · {} · {}",
                status_name(&m.status),
                language_name(&m.language),
                source_name(&m.source)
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
                ..button::Style::default()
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
                            ConfirmAction::DeleteSession(del_id),
                        )),
                    ),
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            );
        }
        container(
            scrollable(container(list).padding(Padding {
                top: 2.0,
                right: 16.0,
                bottom: 2.0,
                left: 2.0,
            }))
            .style(styles::neu_scrollbar),
        )
        .max_height(300.0)
        .into()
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
                    Some(Message::ArchiveRefresh),
                )],
            ),
            body,
        ]
        .spacing(10),
    )
    .into()
}

fn language_choices() -> Vec<ChoiceItem> {
    meeting_languages()
        .into_iter()
        .map(|l| ChoiceItem::new(l.code, l.label))
        .collect()
}

fn view_draft(state: &AppState, index: usize) -> Element<'_, Message> {
    let draft = &state.meeting_drafts[index];
    let selected = ChoiceItem::new(draft.language.clone(), language_name(&draft.language));
    neu_inset(
        column![
            help_text(draft.path.to_string_lossy().into_owned()),
            row![
                neu_combo(language_choices(), Some(selected), move |c| {
                    Message::MeetingDraftLanguage(index, c)
                }),
                container(neu_field(
                    "Interlocutori",
                    &draft.speakers,
                    Some(move |v| Message::MeetingDraftSpeakers(index, v)),
                ))
                .width(Length::Fixed(90.0)),
                neu_btn(
                    "Rimuovi",
                    false,
                    true,
                    false,
                    Some(Message::MeetingRemoveDraft(index))
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(6)
        .padding(Padding::from([8, 9])),
    )
    .radius(ThemeTokens::CONTROL_RADIUS)
    .width(Length::Fill)
    .into()
}

fn view_engine(state: &AppState, busy: bool) -> Element<'_, Message> {
    let speakers = &state.meeting_models;
    let mut col = column![
        field_label("Motore riunioni"),
        locked_field("Cohere Transcribe 2 · Community-1")
    ]
    .spacing(6);
    if speakers.transcription_model_missing {
        col = col.push(accent_help(
            "Scarica Cohere Transcribe 2 (4,3 GB) in Impostazioni per trascrivere le riunioni."
                .to_string(),
        ));
    }
    if !speakers.error.is_empty() {
        col = col.push(accent_help(speakers.error.clone()));
    } else if !speakers.ready && !speakers.busy {
        col = col.push(help_text(format!(
            "Il riconoscimento dei parlanti richiede circa {} MB di modelli locali.",
            speakers.download_mb
        )));
    }
    if speakers.busy {
        col = col.push(neu_progress(speakers.progress)).push(neu_btn(
            "Annulla preparazione",
            false,
            true,
            false,
            Some(Message::MeetingModelsCancel),
        ));
    } else {
        col = col.push(neu_btn(
            if speakers.ready {
                "Verifica modelli riunioni"
            } else {
                "Prepara modelli riunioni"
            },
            false,
            false,
            false,
            (!busy && speakers.dependencies_ready).then_some(Message::MeetingModelsPrepare),
        ));
    }
    col.into()
}

fn view_queue(state: &AppState) -> Element<'_, Message> {
    let jobs = &state.meeting_queue;
    let mut list = Column::new().spacing(8).width(Length::Fill);
    for job in jobs {
        list = list.push(view_queue_job(job));
    }
    card(
        column![
            card_head(
                None,
                "Coda riunioni",
                vec![
                    neu_btn(
                        "Pulisci completate",
                        false,
                        true,
                        false,
                        jobs.iter()
                            .any(MeetingBatchJob::is_finished)
                            .then_some(Message::BatchClear),
                    ),
                    neu_btn(
                        "Annulla coda",
                        false,
                        true,
                        false,
                        jobs.iter()
                            .any(|j| !j.is_finished())
                            .then_some(Message::BatchCancel),
                    ),
                ],
            ),
            list,
        ]
        .spacing(10),
    )
    .into()
}

fn view_queue_job(job: &MeetingBatchJob) -> Element<'_, Message> {
    let status = if job.is_active() && !job.phase.is_empty() {
        &job.phase
    } else {
        &job.status
    };
    let detail = if job.error.is_empty() {
        help_text(format!(
            "{} · {}",
            status_name(status),
            language_name(&job.language)
        ))
    } else {
        accent_help(job.error.clone())
    };
    let action = match &job.session_id {
        Some(id) if job.is_finished() => neu_btn(
            "Apri revisione",
            false,
            true,
            false,
            (job.status == "completed").then(|| Message::MeetingSelect(id.clone())),
        ),
        _ => neu_btn(
            "Annulla",
            false,
            true,
            false,
            (!job.is_finished()).then(|| Message::BatchCancelJob(job.id.clone())),
        ),
    };
    neu_inset(
        row![
            column![
                text(job.path.to_string_lossy().into_owned())
                    .size(13)
                    .font(FONT_BOLD)
                    .color(ThemeTokens::TEXT),
                detail,
            ]
            .spacing(3)
            .width(Length::Fill),
            column![
                neu_progress(job.transcription_progress),
                neu_progress(job.diarization_progress),
            ]
            .spacing(6)
            .width(Length::Fixed(150.0)),
            action,
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .padding(Padding::from([8, 12])),
    )
    .radius(ThemeTokens::SMALL_RADIUS)
    .width(Length::Fill)
    .into()
}
