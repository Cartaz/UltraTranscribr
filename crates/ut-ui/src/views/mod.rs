//! Application shell and pages.

pub mod file;
pub mod history;
pub mod live;
pub mod logs;
pub mod meeting;
pub mod player;
pub mod review;
pub mod settings;

use iced::widget::{Column, Stack, column, container, opaque, row, space, svg, text};
use iced::{Alignment, Background, Color, Element, Length, Padding, Shadow};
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

    let main_layout = container(
        row![sidebar, content(state.view, page, state.settings_dirty)]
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

    // Always a layer: a toast that expires must not rebuild the dialog above it.
    let toast: Element<'_, Message> = if let Some(ref toast) = state.toast {
        let toast_box = neu_raised_strong(
            row![
                text(toast.text.as_str())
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

        container(toast_box)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(iced::alignment::Horizontal::Right)
            .align_y(iced::alignment::Vertical::Top)
            .padding(Padding {
                top: 24.0,
                right: 24.0,
                bottom: 0.0,
                left: 0.0,
            })
            .into()
    } else {
        space().into()
    };
    let mut layers = Stack::new().push(main_layout).push(toast);

    if let Some((ref prompt, _)) = state.confirm {
        layers = layers.push(modal(
            column![
                text("Conferma")
                    .size(18)
                    .font(FONT_BOLD)
                    .color(ThemeTokens::TEXT)
                    .width(Length::Fill),
                text(prompt.as_str())
                    .size(14)
                    .color(ThemeTokens::TEXT)
                    .width(Length::Fill),
                row![
                    neu_btn("Annulla", false, false, false, Some(Message::Escape)),
                    neu_btn("Conferma", true, false, false, Some(Message::ConfirmAccept)),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            ]
            .spacing(16)
            .align_x(Alignment::End)
            .width(Length::Fill)
            .into(),
        ));
    }

    if state.closing {
        layers = layers.push(modal(
            column![
                text("Chiusura in corso…")
                    .size(18)
                    .font(FONT_BOLD)
                    .color(ThemeTokens::TEXT),
                help_text("Salvo le registrazioni e fermo i motori."),
            ]
            .spacing(8)
            .into(),
        ));
    }

    layers.width(Length::Fill).height(Length::Fill).into()
}

/// Content above everything else; the page behind it cannot be used.
fn modal(content: Element<'_, Message>) -> Element<'_, Message> {
    let dialog = container(content)
        .padding(20)
        .width(Length::Fixed(460.0))
        // tiny-skia paints shadows outside the damaged area, so a partial redraw behind the
        // dialog would darken it a little more every time.
        .style(|theme| container::Style {
            shadow: Shadow::default(),
            ..styles::modal_box(theme)
        });
    opaque(
        container(dialog)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.55))),
                ..container::Style::default()
            }),
    )
}

fn content<'a>(
    view: NavView,
    page: Element<'a, Message>,
    settings_dirty: bool,
) -> Element<'a, Message> {
    // Every page has its own place in the widget tree, or it would inherit the scroll position
    // of another one.
    let mut page = Some(page);
    let pages = Column::with_children(NavView::ALL.map(|slot| {
        page.take_if(|_| slot == view)
            .unwrap_or_else(|| space().into())
    }))
    .width(Length::Fill)
    .height(Length::Fill);
    // Below the page: a widget appearing before it would take its place in the tree, and the
    // first character typed in the settings would cost the field its focus.
    let mut content_col = column![pages]
        .spacing(8)
        .width(Length::Fill)
        .height(Length::Fill);
    if settings_dirty {
        content_col = content_col.push(
            text("Impostazioni modificate: salvale prima di avviare nuove trascrizioni.")
                .size(12)
                .color(ThemeTokens::ACCENT),
        );
    }
    content_col.into()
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

#[cfg(test)]
mod tests {
    use iced::Renderer;
    use iced::advanced::text::Renderer as TextRenderer;
    use iced::advanced::widget::Tree;
    use iced::widget::text_input;

    use super::*;

    type FieldState = text_input::State<<Renderer as TextRenderer>::Paragraph>;

    fn page(view: NavView, settings_dirty: bool) -> Element<'static, Message> {
        content(view, text_input("", "").into(), settings_dirty)
    }

    fn field(tree: &mut Tree, view: NavView) -> &mut FieldState {
        let slot = NavView::ALL.iter().position(|v| *v == view).unwrap();
        tree.children[0].children[slot].state.downcast_mut()
    }

    #[test]
    fn the_first_change_to_the_settings_keeps_the_focus() {
        let mut tree = Tree::new(page(NavView::Settings, false).as_widget());
        field(&mut tree, NavView::Settings).focus();
        tree.diff(page(NavView::Settings, true).as_widget());
        assert!(field(&mut tree, NavView::Settings).is_focused());
        tree.diff(page(NavView::Settings, false).as_widget());
        assert!(field(&mut tree, NavView::Settings).is_focused());
    }

    #[test]
    fn a_page_inherits_nothing_from_the_previous_one() {
        let mut tree = Tree::new(page(NavView::Meeting, false).as_widget());
        field(&mut tree, NavView::Meeting).focus();
        tree.diff(page(NavView::Settings, false).as_widget());
        assert!(!field(&mut tree, NavView::Settings).is_focused());
    }
}
