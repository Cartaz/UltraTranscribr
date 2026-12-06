//! Application log and audio diagnostics.

use iced::widget::{checkbox, column, container, row, scrollable, text};
use iced::{Alignment, Element, Length, Padding};
use suite_ui::{ThemeTokens, neu_inset, styles};

use crate::state::{AppState, Message};
use crate::widgets::{
    COLOR_MUTED_DARK, FONT_MONO, card, card_head, help_text, neu_btn, virtual_text,
};

pub fn view(state: &AppState) -> Element<'_, Message> {
    let auto_scroll = checkbox(state.log_auto_scroll)
        .label("Auto-scroll")
        .on_toggle(Message::LogsAutoScroll)
        .text_size(12)
        .size(14);

    let log_content: Element<'_, Message> = if state.log_text.trim().is_empty() {
        text("Nessun log persistente disponibile.")
            .size(12)
            .font(FONT_MONO)
            .color(COLOR_MUTED_DARK)
            .into()
    } else {
        virtual_text(&state.log_text, 12.0, FONT_MONO, ThemeTokens::TEXT)
            .anchor_bottom(state.log_auto_scroll)
            .into()
    };

    let logs_card = card(
        column![
            card_head(
                Some("RUNTIME"),
                "Log applicazione",
                vec![
                    auto_scroll.into(),
                    neu_btn("Aggiorna", false, true, false, Some(Message::LogsRefresh)),
                    neu_btn(
                        "Copia",
                        false,
                        true,
                        false,
                        Some(Message::Copy(state.log_text.clone())),
                    ),
                ],
            ),
            neu_inset(
                scrollable(
                    container(log_content)
                        .padding(Padding::from([10, 12]))
                        .width(Length::Fill),
                )
                .anchor_y(if state.log_auto_scroll {
                    scrollable::Anchor::End
                } else {
                    scrollable::Anchor::Start
                })
                .style(styles::neu_scrollbar)
                .height(Length::Fill)
                .width(Length::Fill),
            )
            .radius(ThemeTokens::CONTROL_RADIUS)
            .width(Length::Fill)
            .height(Length::Fill),
        ]
        .spacing(12)
        .width(Length::Fill)
        .height(Length::Fill),
    )
    .height(Length::Fill);

    let diag_content: Element<'_, Message> = if state.diagnostics.trim().is_empty() {
        text("")
            .size(12)
            .font(FONT_MONO)
            .color(COLOR_MUTED_DARK)
            .into()
    } else {
        text(&state.diagnostics)
            .size(12)
            .font(FONT_MONO)
            .color(ThemeTokens::TEXT)
            .into()
    };

    let diagnostics_card = card(
        column![
            card_head(
                Some("AUDIO"),
                "Diagnostica dispositivi",
                vec![neu_btn(
                    "Esegui",
                    false,
                    true,
                    false,
                    Some(Message::LogsRunDiagnostics),
                )],
            ),
            help_text(
                "Mostra output predefinito, monitor, dispositivi e stream applicazione PipeWire/PulseAudio.",
            ),
            neu_inset(
                scrollable(
                    container(diag_content)
                        .padding(Padding::from([10, 12]))
                        .width(Length::Fill),
                )
                .height(Length::Fill)
                .width(Length::Fill),
            )
            .radius(ThemeTokens::CONTROL_RADIUS)
            .width(Length::Fill)
            .height(Length::Fill),
        ]
        .spacing(10)
        .width(Length::Fill)
        .height(Length::Fill),
    )
    .width(Length::Fixed(300.0))
    .height(Length::Fill);

    container(
        row![container(logs_card).width(Length::Fill), diagnostics_card,]
            .spacing(18)
            .align_y(Alignment::Start)
            .width(Length::Fill),
    )
    .padding(Padding {
        top: 2.0,
        right: 12.0,
        bottom: 12.0,
        left: 2.0,
    })
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}
