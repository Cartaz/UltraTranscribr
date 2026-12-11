//! Settings: normal and advanced tabs, Cohere Transcribe 2 models, save.

use iced::widget::{Column, column, container, row, scrollable, text};
use iced::{Alignment, Element, Length, Padding};
use suite_ui::{ThemeTokens, neu_inset, styles};
use ut_core::constants::AsrModel;
use ut_core::languages::transcription_languages;

use crate::state::{
    AppState, ChoiceItem, ConfirmAction, Message, SettingChoice, SettingText, SettingToggle,
    SettingsMsg,
};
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
                Message::Settings(SettingsMsg::SetAdvanced(false)),
            ))
            .width(Length::FillPortion(1)),
            container(neu_tab_btn(
                "Avanzate",
                state.settings_advanced,
                Message::Settings(SettingsMsg::SetAdvanced(true)),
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
        .style(styles::neu_scrollbar)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn edit(field: SettingText) -> impl Fn(String) -> Message {
    move |value| Message::Settings(SettingsMsg::Text(field, value))
}

fn choose(field: SettingChoice) -> impl Fn(ChoiceItem) -> Message {
    move |choice| Message::Settings(SettingsMsg::Choice(field, choice))
}

fn view_normal_tab(state: &AppState, busy: bool) -> Element<'_, Message> {
    let s = &state.settings_draft;

    // Row 0: Riconoscimento card (left half matching SettingsPage.qml geometry)
    let lang_opts: Vec<ChoiceItem> = transcription_languages()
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
                    (!busy).then_some(Message::Settings(SettingsMsg::ResetSection("recognition"))),
                )],
            ),
            row![
                column![
                    field_label("Modelli"),
                    locked_field("Cohere Transcribe 2 · Nano e 2B")
                ]
                .spacing(5)
                .width(Length::FillPortion(1)),
                column![
                    field_label("Lingua predefinita"),
                    neu_combo(lang_opts, sel_lang, choose(SettingChoice::Language)),
                ]
                .spacing(5)
                .width(Length::FillPortion(1)),
            ]
            .spacing(13)
            .width(Length::Fill),
            column![
                field_label("Sorgente Live predefinita"),
                neu_combo(src_opts, sel_src, choose(SettingChoice::AudioSource)),
            ]
            .spacing(5)
            .width(Length::Fill),
            neu_toggle(
                "VAD",
                Some("Rilevamento del parlato per Live, File e Dettatura."),
                s.vad_filter,
                (!busy).then_some(Message::Settings(SettingsMsg::Toggle(
                    SettingToggle::Vad,
                    !s.vad_filter
                ))),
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

    // Row 1: Cohere Transcribe 2 model manager card (full width)
    let mut model_rows = Column::new().spacing(10).width(Length::Fill);
    for m in &state.asr_models {
        let name =
            AsrModel::from_id(&m.model).map_or_else(|| m.model.clone(), |a| a.label().to_string());
        let operation = state
            .model_operation
            .as_ref()
            .filter(|op| op.model == m.model);
        let size = if m.installed {
            format!("{:.1} MiB", m.size_bytes as f64 / 1_048_576.0)
        } else {
            format!("{:.1} MiB", m.expected_bytes as f64 / 1_048_576.0)
        };
        let (done, total) = operation.map_or((m.partial_bytes, m.expected_bytes), |op| {
            (op.done_bytes, op.total_bytes)
        });
        let percent = if m.installed {
            100
        } else {
            done.saturating_mul(100)
                .checked_div(total)
                .unwrap_or(0)
                .min(99) as u32
        };
        let (state_text, sub_text) = if operation.is_some() {
            ("Download in corso", format!("{percent}%"))
        } else if m.installed {
            ("Installato", "Pronto all'uso".to_string())
        } else {
            ("Non installato", "Non scaricato".to_string())
        };
        let action = if operation.is_some() {
            neu_btn(
                "Annulla",
                false,
                true,
                false,
                Some(Message::Settings(SettingsMsg::CancelDownload)),
            )
        } else if m.installed {
            neu_btn(
                "Elimina",
                false,
                true,
                false,
                (!busy).then(|| {
                    Message::AskConfirm(
                        format!("Eliminare {name} dal disco?"),
                        ConfirmAction::DeleteAsrModel(m.model.clone()),
                    )
                }),
            )
        } else {
            neu_btn(
                if m.partial_bytes > 0 {
                    "Riprendi"
                } else {
                    "Scarica"
                },
                true,
                true,
                false,
                (!busy).then(|| Message::Settings(SettingsMsg::DownloadModel(m.model.clone()))),
            )
        };

        let item = neu_inset(
            row![
                column![
                    text(name.clone())
                        .size(14)
                        .font(FONT_BOLD)
                        .color(ThemeTokens::TEXT),
                    help_text(size),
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
                    neu_progress(percent),
                    text(sub_text).size(11).color(ThemeTokens::MUTED),
                ]
                .spacing(4)
                .width(Length::Fixed(240.0)),
                action,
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
                "Cohere Transcribe 2",
                vec![neu_btn(
                    "Aggiorna",
                    false,
                    true,
                    false,
                    Some(Message::Settings(SettingsMsg::RefreshModels)),
                )],
            ),
            help_text(
                "Dettatura: Nano, sempre pronto. Live, File e Riunioni: 2B, che prende il posto di Nano fino alla fine dell’attività. Interlocutori delle riunioni: Community-1.",
            ),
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
                    (!busy).then_some(Message::Settings(SettingsMsg::ResetSection("history"))),
                )],
            ),
            column![
                field_label("Conserva per giorni"),
                neu_field(
                    "90",
                    state.settings_inputs.get(SettingText::HistoryRetention),
                    (!busy).then_some(edit(SettingText::HistoryRetention)),
                ),
            ]
            .spacing(5),
            column![
                field_label("Audio riunioni (giorni)"),
                neu_field(
                    "90",
                    state.settings_inputs.get(SettingText::MeetingRetention),
                    (!busy).then_some(edit(SettingText::MeetingRetention)),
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
                    (!busy).then_some(Message::Settings(SettingsMsg::ResetSection("dictation"))),
                )],
            ),
            column![
                field_label("Attivazione"),
                neu_combo(act_opts, sel_act, choose(SettingChoice::DictationActivation)),
            ]
            .spacing(5),
            column![
                field_label("Inserimento"),
                neu_combo(ins_opts, sel_ins, choose(SettingChoice::DictationInsertion)),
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

    // Top-left: engine tuning
    let tuning_card = card(
        column![
            card_head(
                None,
                "Regolazioni del motore",
                vec![neu_btn(
                    "Ripristina",
                    false,
                    true,
                    false,
                    (!busy).then_some(Message::Settings(SettingsMsg::ResetSection("tuning"))),
                )],
            ),
            row![
                column![
                    field_label("Beam size"),
                    neu_field(
                        "5",
                        state.settings_inputs.get(SettingText::BeamSize),
                        (!busy).then_some(edit(SettingText::BeamSize)),
                    ),
                ]
                .spacing(5)
                .width(Length::FillPortion(1)),
                column![
                    field_label("Silenzio VAD (ms)"),
                    neu_field(
                        "500",
                        state.settings_inputs.get(SettingText::VadSilence),
                        (!busy).then_some(edit(SettingText::VadSilence)),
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
                        state.settings_inputs.get(SettingText::BufferWarn),
                        (!busy).then_some(edit(SettingText::BufferWarn)),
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
                    (!busy).then_some(Message::Settings(SettingsMsg::ResetSection("audio"))),
                )],
            ),
            column![
                field_label("Chunk (ms)"),
                neu_field(
                    "100",
                    state.settings_inputs.get(SettingText::ChunkMs),
                    (!busy).then_some(edit(SettingText::ChunkMs)),
                ),
            ]
            .spacing(5),
            column![
                field_label("Sink/dispositivo forzato"),
                neu_field(
                    "Vuoto = automatico",
                    state.settings_inputs.get(SettingText::SinkName),
                    (!busy).then_some(edit(SettingText::SinkName)),
                ),
            ]
            .spacing(5),
            column![
                field_label("Filtro microfono (opzionale)"),
                neu_field(
                    "Vuoto = microfono predefinito",
                    state.settings_inputs.get(SettingText::SinkKeyword),
                    (!busy).then_some(edit(SettingText::SinkKeyword)),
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
                    (!busy).then_some(Message::Settings(SettingsMsg::ResetSection("backend"))),
                )],
            ),
            row![
                column![
                    field_label("Porta server"),
                    neu_field(
                        "8178",
                        state.settings_inputs.get(SettingText::ServerPort),
                        (!busy).then_some(edit(SettingText::ServerPort)),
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
                container(text("")).width(Length::FillPortion(1)),
            ]
            .spacing(13)
            .width(Length::Fill),
            row![
                column![
                    field_label("Istanze backend"),
                    neu_field(
                        "1",
                        state.settings_inputs.get(SettingText::BackendInstances),
                        (!busy).then_some(edit(SettingText::BackendInstances)),
                    ),
                ]
                .spacing(5)
                .width(Length::FillPortion(1)),
                container(text("")).width(Length::FillPortion(1)),
            ]
            .spacing(13)
            .width(Length::Fill),
            neu_toggle(
                "Nano sempre pronto",
                Some("Carica Nano all’apertura e dopo Live, File e Riunioni, per dettare subito."),
                s.preload_nano,
                (!busy).then_some(Message::Settings(SettingsMsg::Toggle(
                    SettingToggle::PreloadNano,
                    !s.preload_nano
                ))),
            ),
            help_text(
                "Porta e istanze vengono applicate al prossimo caricamento del motore di trascrizione. Uso GPU e precisione sono gestiti dal motore e dal modello.",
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
                "Salvataggio automatico attivo\nUltraTranscribr memorizza le dimensioni e rispetta sempre il minimo 1200 × 800.",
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
    } else if state.settings_saving {
        "Salvataggio in corso…"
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
                    (!busy && !state.settings_saving)
                        .then_some(Message::Settings(SettingsMsg::Save)),
                )],
            ),
            help_text(status_msg),
        ]
        .spacing(10)
        .width(Length::Fill),
    )
    .into()
}
