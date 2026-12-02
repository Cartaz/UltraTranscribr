//! All 6 views + dark neumorphism application shell (`Main.qml` 1:1 port).

pub mod file;
pub mod history;
pub mod live;
pub mod logs;
pub mod meeting;
pub mod settings;

use iced::widget::{Column, Stack, column, container, row, svg, text};
use iced::{Alignment, Background, Color, Element, Length, Padding};
use suite_ui::{ThemeTokens, neu_inset, neu_raised_soft, neu_raised_strong, styles};
use ut_core::constants::AppMeta;

use crate::state::{AppState, Message, NavView};
use crate::widgets::{FONT_BOLD, help_text, neu_btn, status_dot};

pub fn view_shell(state: &AppState) -> Element<'_, Message> {
    let sidebar = view_sidebar(state);
    let page = match state.view {
        NavView::Live => live::view(state),
        NavView::File => file::view(state),
        NavView::Meeting => meeting::view(state),
        NavView::History => history::view(state),
        NavView::Settings => settings::view(state),
        NavView::Logs => logs::view(state),
    };

    let mut content_col = Column::new()
        .spacing(8)
        .width(Length::Fill)
        .height(Length::Fill);
    if state.settings_dirty {
        content_col = content_col.push(
            text("Impostazioni modificate: salvale prima di avviare nuove trascrizioni.")
                .size(12)
                .color(ThemeTokens::ACCENT),
        );
    }
    content_col = content_col.push(page);

    let main_layout = container(
        row![sidebar, content_col]
            .spacing(24)
            .width(Length::Fill)
            .height(Length::Fill),
    )
    .padding(18)
    .width(Length::Fill)
    .height(Length::Fill)
    .style(|_| container::Style {
        background: Some(Background::Color(ThemeTokens::SURFACE)),
        ..container::Style::default()
    });

    let mut layers = Stack::new().push(main_layout);

    // Floating toast notification (top-right, orange selected RaisedSurface)
    if let Some(ref msg) = state.toast {
        let toast_box = neu_raised_strong(
            row![
                text(msg.as_str())
                    .size(14)
                    .color(ThemeTokens::TEXT)
                    .width(Length::Fill),
                neu_btn("×", false, true, false, Some(Message::DismissToast)),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
        )
        .radius(ThemeTokens::CONTROL_RADIUS)
        .padding(Padding::from([11, 13]))
        .focused(true)
        .width(Length::Fixed(460.0));

        let positioned = container(toast_box)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(iced::alignment::Horizontal::Right)
            .align_y(iced::alignment::Vertical::Top)
            .padding(Padding {
                top: 24.0,
                right: 24.0,
                bottom: 0.0,
                left: 0.0,
            });
        layers = layers.push(positioned);
    }

    // Modal confirmation popup (`Main.qml` lines 300-353)
    if let Some((ref prompt, _)) = state.confirm_modal {
        let dialog = container(
            column![
                text("Conferma")
                    .size(18)
                    .font(FONT_BOLD)
                    .color(ThemeTokens::TEXT),
                text(prompt.as_str()).size(14).color(ThemeTokens::TEXT),
                row![
                    neu_btn("Annulla", false, false, false, Some(Message::ConfirmCancel)),
                    neu_btn("Conferma", true, false, false, Some(Message::ConfirmAccept)),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            ]
            .spacing(16)
            .align_x(Alignment::End)
            .width(Length::Fill),
        )
        .padding(20)
        .width(Length::Fixed(460.0))
        .style(styles::modal_box);

        let backdrop = container(dialog)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.55))),
                ..container::Style::default()
            });
        layers = layers.push(backdrop);
    }

    layers.width(Length::Fill).height(Length::Fill).into()
}

fn view_sidebar(state: &AppState) -> Element<'_, Message> {
    let logo_badge = neu_raised_soft(
        container(
            svg(state.brand_svg.clone())
                .width(Length::Fixed(23.0))
                .height(Length::Fixed(23.0)),
        )
        .width(Length::Fixed(34.0))
        .height(Length::Fixed(40.0))
        .center_x(Length::Fixed(34.0))
        .center_y(Length::Fixed(40.0)),
    )
    .radius(13.0);

    let brand_header = row![
        logo_badge,
        column![
            text("UltraTranscribr")
                .size(15)
                .font(FONT_BOLD)
                .color(ThemeTokens::TEXT),
            help_text(format!("v{}", AppMeta::VERSION)),
        ]
        .spacing(2)
        .width(Length::Fill),
    ]
    .spacing(11)
    .align_y(Alignment::Center)
    .padding(Padding::from([0, 5]));

    let nav_items = [
        (NavView::Live, "Live"),
        (NavView::File, "File"),
        (NavView::Meeting, "Riunione"),
        (NavView::History, "Cronologia"),
        (NavView::Settings, "Impostazioni"),
        (NavView::Logs, "Log"),
    ];
    let mut nav_col = Column::new().spacing(9).width(Length::Fill);
    for (view_id, label) in nav_items {
        nav_col = nav_col.push(neu_btn(
            label,
            state.view == view_id,
            false,
            true,
            Some(Message::SelectView(view_id)),
        ));
    }

    let backend_label = state.controller.backend_status_label();
    let backend_pill = neu_inset(
        row![
            status_dot(backend_label != "Standby"),
            column![
                help_text("Backend"),
                text(backend_label)
                    .size(12)
                    .font(FONT_BOLD)
                    .color(ThemeTokens::TEXT),
            ]
            .spacing(2),
        ]
        .spacing(9)
        .align_y(Alignment::Center)
        .padding(Padding::from([12, 12]))
        .width(Length::Fill),
    )
    .radius(ThemeTokens::CONTROL_RADIUS)
    .width(Length::Fill)
    .height(Length::Fixed(56.0));

    let inner = column![
        brand_header,
        nav_col,
        container(text("")).height(Length::Fill),
        backend_pill,
    ]
    .spacing(20)
    .width(Length::Fill)
    .height(Length::Fill);

    neu_raised_strong(inner)
        .radius(ThemeTokens::PANEL_RADIUS)
        .padding(Padding::from([18, 14]))
        .width(Length::Fixed(210.0))
        .height(Length::Fill)
        .into()
}
