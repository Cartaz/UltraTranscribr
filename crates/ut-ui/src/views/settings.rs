//! Settings page (`SettingsPage.qml` 1:1 port: Normali & Avanzate tabs + Model Manager + Save Card).

use iced::widget::{Column, column, container, row, scrollable, text};
use iced::{Alignment, Element, Length, Padding};
use suite_ui::{ThemeTokens, neu_inset};
use ut_core::languages::LANGUAGES;

use crate::state::{AppState, ChoiceItem, ConfirmAction, Message};
use crate::widgets::{
    FONT_BOLD, card, card_head, empty_state, field_label, help_text, locked_field, neu_btn,
    neu_combo, neu_field, neu_progress, neu_tab_btn, neu_toggle, status_dot,
};

pub fn view(state: &AppState) -> Element<'_, Message> {
    let tab_bar = neu_inset(
        row![
            container(neu_tab_btn(
                "Normali",
                !state.settings_advanced,
                Message::SettingsSetAdvanced(false),
            ))
            .width(Length::FillPortion(1)),
            container(neu_tab_btn(
                "Avanzate",
                state.settings_advanced,
                Message::SettingsSetAdvanced(true),
            ))
            .width(Length::FillPortion(1)),
        ]
        .spacing(7)
        .padding(4)
        .width(Length::Fill),
    )
    .radius(ThemeTokens::CONTROL_RADIUS)
    .width(Length::Fixed(430.0));

    let busy = state.controller.is_busy();

    let tab_content: Element<'_, Message> = if !state.settings_advanced {
        view_normal_tab(state, busy)
    } else {
        view_advanced_tab(state, busy)
    };

    let save_card = view_save_card(state, busy);

    let page = column![tab_bar, tab_content, save_card]
        .spacing(20)
        .padding(Padding {
            top: 4.0,
            right: 12.0,
            bottom: 12.0,
            left: 2.0,
        })
        .width(Length::Fill);

    scrollable(page)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn view_normal_tab(state: &AppState, busy: bool) -> Element<'_, Message> {
    let s = &state.settings_draft;

    // Row 0: Riconoscimento card (left half matching SettingsPage.qml geometry)
    let lang_opts: Vec<ChoiceItem> = LANGUAGES
        .iter()
        .map(|opt| ChoiceItem::new(opt.code, opt.label))
        .collect();
    let sel_lang = lang_opts
        .iter()
        .find(|c| c.value == s.language)
        .cloned()
        .or_else(|| lang_opts.first().cloned());

    let src_opts = vec![
        ChoiceItem::new("system", "Audio di sistema"),
        ChoiceItem::new("application", "Applicazione"),
        ChoiceItem::new("microphone", "Microfono"),
    ];
    let sel_src = src_opts
        .iter()
        .find(|c| c.value == s.audio_source)
        .cloned()
        .or_else(|| src_opts.first().cloned());

    let recognition_card = card(
        column![
            card_head(
                None,
                "Riconoscimento",
                vec![neu_btn(
                    "Ripristina",
                    false,
                    true,
                    false,
                    (!busy).then_some(Message::SettingsResetSection("recognition")),
                )],
            ),
            row![
                column![
                    field_label("Modello Whisper"),
                    locked_field("Whisper Large v3")
                ]
                .spacing(5)
                .width(Length::FillPortion(1)),
                column![
                    field_label("Lingua predefinita"),
                    neu_combo(lang_opts, sel_lang, Message::SettingsEditLanguage),
                ]
                .spacing(5)
                .width(Length::FillPortion(1)),
            ]
            .spacing(13)
            .width(Length::Fill),
            column![
                field_label("Sorgente Live predefinita"),
                neu_combo(src_opts, sel_src, Message::SettingsEditAudioSource),
            ]
            .spacing(5)
            .width(Length::Fill),
            neu_toggle(
                "VAD",
                Some("Rilevamento del parlato per Live e File con Whisper."),
                s.vad_filter,
                (!busy).then_some(Message::SettingsToggleVad(!s.vad_filter)),
            ),
        ]
        .spacing(10)
        .width(Length::Fill),
    );

    let row0 = row![
        container(recognition_card).width(Length::FillPortion(1)),
        container(text("")).width(Length::FillPortion(1)),
    ]
    .spacing(18)
    .width(Length::Fill);

    // Row 1: Whisper Large v3 model manager card (full width)
    let mut model_rows = Column::new().spacing(10).width(Length::Fill);
    for m in &state.whisper_models {
        let is_busy_model = state.model_busy.as_deref() == Some(m.model.as_str());
        let size_line = if m.installed {
            format!("{:.1} MiB", m.size_bytes as f64 / 1_048_576.0)
        } else {
            format!("Minimo atteso: {:.1} MiB", m.min_bytes as f64 / 1_048_576.0)
        };
        let state_text = if is_busy_model {
            "Operazione in corso"
        } else if m.installed {
            "Installato"
        } else {
            "Non installato"
        };
        let sub_text = if m.installed {
            "Pronto all'uso"
        } else {
            "Non scaricato"
        };
        let prog = if is_busy_model {
            state.model_progress
        } else if m.installed {
            100
        } else if m.min_bytes > 0 {
            ((m.partial_bytes as f64 / m.min_bytes as f64) * 100.0).min(99.0) as u32
        } else {
            0
        };
        let action_label = if m.installed {
            "Elimina"
        } else if m.partial_bytes > 0 {
            "Riprendi"
        } else {
            "Scarica"
        };
        let can_act = !busy && state.model_busy.is_none();
        let on_act = can_act.then(|| {
            if m.installed {
                Message::AskConfirm(
                    "Eliminare Whisper Large v3 dal disco?".to_string(),
                    ConfirmAction::DeleteWhisperModel(m.model.clone()),
                )
            } else {
                Message::SettingsDownloadModel(m.model.clone())
            }
        });

        let item = neu_inset(
            row![
                column![
                    text("Whisper Large v3")
                        .size(14)
                        .font(FONT_BOLD)
                        .color(ThemeTokens::TEXT),
                    help_text(size_line),
                ]
                .spacing(4)
                .width(Length::Fill),
                column![
                    row![
                        status_dot(m.installed),
                        text(state_text)
                            .size(12)
                            .font(FONT_BOLD)
                            .color(ThemeTokens::MUTED),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                    neu_progress(prog),
                    text(sub_text).size(11).color(ThemeTokens::MUTED),
                ]
                .spacing(4)
                .width(Length::Fixed(240.0)),
                neu_btn(action_label, !m.installed, true, false, on_act),
            ]
            .spacing(14)
            .align_y(Alignment::Center)
            .padding(Padding::from([12, 14]))
            .width(Length::Fill),
        )
        .radius(ThemeTokens::CONTROL_RADIUS)
        .width(Length::Fill);

        model_rows = model_rows.push(item);
    }

    let model_card = card(
        column![
            card_head(
                None,
                "Whisper Large v3",
                vec![neu_btn(
                    "Aggiorna",
                    false,
                    true,
                    false,
                    Some(Message::SettingsRefreshModels),
                )],
            ),
            help_text("Live, File e Dettatura: Whisper Large v3. Riunioni: Qwen e Community-1."),
            model_rows,
        ]
        .spacing(10)
        .width(Length::Fill),
    );

    // Row 2: Retention card (left) + Dictation card (right)
    let retention_card = card(
        column![
            card_head(
                Some("CRONOLOGIA"),
                "Conservazione",
                vec![neu_btn(
                    "Ripristina",
                    false,
                    true,
                    false,
                    (!busy).then_some(Message::SettingsResetSection("history")),
                )],
            ),
            column![
                field_label("Conserva per giorni"),
                neu_field(
                    "90",
                    &state.s_history_retention,
                    (!busy).then_some(Message::SettingsEditHistoryRetention),
                ),
            ]
            .spacing(5),
            column![
                field_label("Audio riunioni (giorni)"),
                neu_field(
                    "90",
                    &state.s_meeting_retention,
                    (!busy).then_some(Message::SettingsEditMeetingAudioRetention),
                ),
            ]
            .spacing(5),
            help_text(
                "Default 90 giorni. Imposta 0 per conservare le trascrizioni senza scadenza automatica. L’audio delle riunioni ha una conservazione indipendente.",
            ),
        ]
        .spacing(10)
        .width(Length::Fill),
    );

    let act_opts = vec![
        ChoiceItem::new("push_to_talk", "Push-to-talk"),
        ChoiceItem::new("toggle", "Toggle"),
    ];
    let sel_act = act_opts
        .iter()
        .find(|c| c.value == s.dictation_activation_mode)
        .cloned()
        .or_else(|| act_opts.first().cloned());

    let ins_opts = vec![
        ChoiceItem::new("live", "Live progressivo"),
        ChoiceItem::new("final", "Solo testo finale"),
    ];
    let sel_ins = ins_opts
        .iter()
        .find(|c| c.value == s.dictation_insertion_mode)
        .cloned()
        .or_else(|| ins_opts.first().cloned());

    let dictation_card = card(
        column![
            card_head(
                Some("DETTATURA"),
                "Inserimento globale",
                vec![neu_btn(
                    "Ripristina",
                    false,
                    true,
                    false,
                    (!busy).then_some(Message::SettingsResetSection("dictation")),
                )],
            ),
            column![
                field_label("Attivazione"),
                neu_combo(act_opts, sel_act, Message::SettingsEditDictationActivation),
            ]
            .spacing(5),
            column![
                field_label("Inserimento"),
                neu_combo(ins_opts, sel_ins, Message::SettingsEditDictationInsertion),
            ]
            .spacing(5),
            help_text(
                "Scorciatoia proposta: Meta+H. In Push-to-talk il testo è inserito al rilascio; Live progressivo vale solo in Toggle. Per cambiarla: Impostazioni di sistema > Scorciatoie > UltraTranscribr.",
            ),
        ]
        .spacing(10)
        .width(Length::Fill),
    );

    let row2 = row![
        container(retention_card).width(Length::FillPortion(1)),
        container(dictation_card).width(Length::FillPortion(1)),
    ]
    .spacing(18)
    .align_y(Alignment::Start)
    .width(Length::Fill);

    column![row0, model_card, row2]
        .spacing(24)
        .width(Length::Fill)
        .into()
}

fn view_advanced_tab(state: &AppState, busy: bool) -> Element<'_, Message> {
    let s = &state.settings_draft;

    // Top-left: Regolazioni Whisper
    let tuning_card = card(
        column![
            card_head(
                None,
                "Regolazioni Whisper",
                vec![neu_btn(
                    "Ripristina",
                    false,
                    true,
                    false,
                    (!busy).then_some(Message::SettingsResetSection("tuning")),
                )],
            ),
            row![
                column![
                    field_label("Beam size"),
                    neu_field(
                        "5",
                        &state.s_beam_size,
                        (!busy).then_some(Message::SettingsEditBeamSize),
                    ),
                ]
                .spacing(5)
                .width(Length::FillPortion(1)),
                column![
                    field_label("Silenzio VAD (ms)"),
                    neu_field(
                        "500",
                        &state.s_vad_silence,
                        (!busy).then_some(Message::SettingsEditVadSilence),
                    ),
                ]
                .spacing(5)
                .width(Length::FillPortion(1)),
            ]
            .spacing(13)
            .width(Length::Fill),
            row![
                column![
                    field_label("Soglia buffer"),
                    neu_field(
                        "30",
                        &state.s_buffer_warn,
                        (!busy).then_some(Message::SettingsEditBufferWarn),
                    ),
                ]
                .spacing(5)
                .width(Length::FillPortion(1)),
                container(text("")).width(Length::FillPortion(1)),
            ]
            .spacing(13)
            .width(Length::Fill),
        ]
        .spacing(10)
        .width(Length::Fill),
    );

    // Top-right: AUDIO / Acquisizione avanzata
    let ch_opts = vec![ChoiceItem::new("1", "Mono"), ChoiceItem::new("2", "Stereo")];
    let sel_ch = ch_opts
        .iter()
        .find(|c| c.value == s.channels.to_string())
        .cloned()
        .or_else(|| ch_opts.first().cloned());

    let audio_card = card(
        column![
            card_head(
                Some("AUDIO"),
                "Acquisizione avanzata",
                vec![neu_btn(
                    "Ripristina",
                    false,
                    true,
                    false,
                    (!busy).then_some(Message::SettingsResetSection("audio")),
                )],
            ),
            row![
                column![
                    field_label("Chunk (ms)"),
                    neu_field(
                        "100",
                        &state.s_chunk_ms,
                        (!busy).then_some(Message::SettingsEditChunkMs),
                    ),
                ]
                .spacing(5)
                .width(Length::FillPortion(1)),
                column![
                    field_label("Canali"),
                    neu_combo(ch_opts, sel_ch, Message::SettingsEditChannels),
                ]
                .spacing(5)
                .width(Length::FillPortion(1)),
            ]
            .spacing(13)
            .width(Length::Fill),
            column![
                field_label("Sink/dispositivo forzato"),
                neu_field(
                    "Vuoto = automatico",
                    &state.s_sink_name,
                    (!busy).then_some(Message::SettingsEditSinkName),
                ),
            ]
            .spacing(5),
            column![
                field_label("Filtro microfono (opzionale)"),
                neu_field(
                    "Vuoto = microfono predefinito",
                    &state.s_sink_keyword,
                    (!busy).then_some(Message::SettingsEditSinkKeyword),
                ),
            ]
            .spacing(5),
        ]
        .spacing(10)
        .width(Length::Fill),
    );

    // Bottom-left: BACKEND / SYCL
    let backend_card = card(
        column![
            card_head(
                Some("BACKEND"),
                "SYCL",
                vec![neu_btn(
                    "Ripristina",
                    false,
                    true,
                    false,
                    (!busy).then_some(Message::SettingsResetSection("backend")),
                )],
            ),
            row![
                column![
                    field_label("Porta server"),
                    neu_field(
                        "8178",
                        &state.s_server_port,
                        (!busy).then_some(Message::SettingsEditServerPort),
                    ),
                ]
                .spacing(5)
                .width(Length::FillPortion(1)),
                column![field_label("Device"), locked_field("sycl")]
                    .spacing(5)
                    .width(Length::FillPortion(1)),
            ]
            .spacing(13)
            .width(Length::Fill),
            row![
                column![field_label("Sample rate"), locked_field("16000 Hz")]
                    .spacing(5)
                    .width(Length::FillPortion(1)),
                column![field_label("Formato"), locked_field("float32")]
                    .spacing(5)
                    .width(Length::FillPortion(1)),
            ]
            .spacing(13)
            .width(Length::Fill),
            row![
                column![
                    field_label("Istanze backend"),
                    neu_field(
                        "1",
                        &state.s_backend_instances,
                        (!busy).then_some(Message::SettingsEditBackendInstances),
                    ),
                ]
                .spacing(5)
                .width(Length::FillPortion(1)),
                container(text("")).width(Length::FillPortion(1)),
            ]
            .spacing(13)
            .width(Length::Fill),
            neu_toggle(
                "Precarica modello",
                Some("Avvia il modello installato selezionato all’apertura."),
                s.preload_model,
                (!busy).then_some(Message::SettingsTogglePreload(!s.preload_model)),
            ),
            help_text(
                "Porta e istanze vengono applicate al prossimo caricamento di Whisper. Il precaricamento agisce all’apertura del programma. Uso GPU e precisione sono gestiti dal motore e dal modello.",
            ),
        ]
        .spacing(10)
        .width(Length::Fill),
    );

    // Bottom-right: FINESTRA / Geometria automatica
    let geometry_card = card(
        column![
            card_head(Some("FINESTRA"), "Geometria automatica", vec![]),
            empty_state(
                "Salvataggio automatico attivo\nUltraTranscribr memorizza posizione e dimensioni e rispetta sempre il minimo 1200 × 800.",
                97.0,
            ),
        ]
        .spacing(10)
        .width(Length::Fill),
    );

    let top_row = row![
        container(tuning_card).width(Length::FillPortion(1)),
        container(audio_card).width(Length::FillPortion(1)),
    ]
    .spacing(18)
    .align_y(Alignment::Start)
    .width(Length::Fill);

    let bottom_row = row![
        container(backend_card).width(Length::FillPortion(1)),
        container(geometry_card).width(Length::FillPortion(1)),
    ]
    .spacing(18)
    .align_y(Alignment::Start)
    .width(Length::Fill);

    column![top_row, bottom_row]
        .spacing(24)
        .width(Length::Fill)
        .into()
}

fn view_save_card(state: &AppState, busy: bool) -> Element<'_, Message> {
    let status_msg = if busy {
        "Termina le attività in corso per salvare le impostazioni."
    } else if state.settings_dirty {
        "Modifiche non salvate. Salva prima di avviare una trascrizione. Le modifiche valgono per i nuovi lavori."
    } else {
        "Impostazioni salvate. Puoi scegliere una lingua diversa per ogni nuova trascrizione."
    };

    card(
        column![
            card_head(
                Some("SALVATAGGIO"),
                "Applica configurazione",
                vec![neu_btn(
                    "Salva impostazioni",
                    true,
                    false,
                    false,
                    (!busy).then_some(Message::SettingsSave),
                )],
            ),
            help_text(status_msg),
        ]
        .spacing(10)
        .width(Length::Fill),
    )
    .into()
}
