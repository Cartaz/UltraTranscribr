//! Pixel-faithful Dark Neumorphism widget builders matching UltraTranscribr's QML components
//! (`Card.qml`, `CardHead.qml`, `NeuButton.qml`, `NeuToggle.qml`, `NeuProgress.qml`,
//! `NeuField.qml`, `NeuCombo.qml`, `Metric.qml`, `EmptyState.qml`).

use iced::widget::{
    Column, Row, button, column, container, pick_list, row, slider, text, text_editor, text_input,
};
use iced::{Alignment, Background, Border, Color, Element, Font, Length, Padding, Shadow};
use suite_ui::{NeuKind, NeuSurface, ThemeTokens, neu_inset, neu_raised_strong, styles};

pub const COLOR_MUTED_DARK: Color = Color::from_rgb(90.0 / 255.0, 90.0 / 255.0, 90.0 / 255.0);
pub const COLOR_SEG_BG: Color = Color::from_rgb(27.0 / 255.0, 27.0 / 255.0, 27.0 / 255.0);
pub const COLOR_SEG_ACTIVE: Color = Color::from_rgb(41.0 / 255.0, 32.0 / 255.0, 24.0 / 255.0);
pub const COLOR_COMPACT_BTN: Color = Color::from_rgb(82.0 / 255.0, 82.0 / 255.0, 82.0 / 255.0);

const COLOR_EDITOR_FOCUS: Color = Color::from_rgb(37.0 / 255.0, 37.0 / 255.0, 37.0 / 255.0);

pub const FONT_BOLD: Font = Font {
    weight: iced::font::Weight::Bold,
    ..Font::DEFAULT
};

pub const FONT_MONO: Font = Font::MONOSPACE;

/// Brand waveform SVG matching `Main.qml` lines 63-87 (`#ff6600`, 6 vertical rounded bars).
pub const BRAND_WAVEFORM_SVG: &[u8] =
    br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
  <g stroke="#ff6600" stroke-width="1.8" stroke-linecap="round">
    <line x1="4" y1="12" x2="6" y2="12"/>
    <line x1="8" y1="7" x2="8" y2="17"/>
    <line x1="11" y1="4" x2="11" y2="20"/>
    <line x1="14" y1="8" x2="14" y2="16"/>
    <line x1="17" y1="10" x2="17" y2="14"/>
    <line x1="20" y1="12" x2="21" y2="12"/>
  </g>
</svg>"##;

pub const APP_ICON_SVG: &[u8] = include_bytes!("../../../assets/icons/ultratranscribr.svg");

/// Standard raised neumorphic card (`Card.qml`: padding 14, radius 22, spacing 9).
pub fn card<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> NeuSurface<'a, M> {
    neu_raised_strong(content)
        .radius(ThemeTokens::CARD_RADIUS)
        .padding(Padding::from([14, 14]))
        .width(Length::Fill)
}

/// Exact `CardHead.qml`: optional orange uppercase kicker + bold 18px title + right toolbar.
pub fn card_head<'a, M: 'a>(
    kicker: Option<&'a str>,
    title: impl Into<String>,
    actions: Vec<Element<'a, M>>,
) -> Element<'a, M> {
    let mut title_col = Column::new().spacing(4).width(Length::Fill);
    if let Some(k) = kicker
        && !k.is_empty()
    {
        title_col = title_col.push(text(k).size(10).font(FONT_BOLD).color(ThemeTokens::ACCENT));
    }
    title_col = title_col.push(
        text(title.into())
            .size(18)
            .font(FONT_BOLD)
            .color(ThemeTokens::TEXT),
    );

    let mut bar = Row::new().spacing(9).align_y(Alignment::Center);
    for act in actions {
        bar = bar.push(act);
    }

    row![title_col, bar]
        .spacing(14)
        .align_y(Alignment::Start)
        .width(Length::Fill)
        .into()
}

/// Exact `NeuButton.qml`: RaisedSoft when unselected, Inset + `#ff6600` accent border when selected.
pub fn neu_btn<'a, M: Clone + 'a>(
    label: impl Into<String>,
    selected: bool,
    compact: bool,
    align_left: bool,
    on_press: Option<M>,
) -> Element<'a, M> {
    let enabled = on_press.is_some();
    let txt_color = if !enabled {
        let mut c = if selected {
            ThemeTokens::ACCENT
        } else {
            ThemeTokens::MUTED
        };
        c.a = 0.42;
        c
    } else if selected {
        ThemeTokens::ACCENT
    } else {
        ThemeTokens::TEXT
    };

    let h = if compact { 30.0 } else { 36.0 };
    let pad_x = if compact { 10 } else { 14 };
    let mut lbl = text(label.into())
        .size(if compact { 13 } else { 14 })
        .color(txt_color);
    if align_left {
        lbl = lbl.width(Length::Fill);
    }
    let btn_content = container(lbl)
        .width(if align_left {
            Length::Fill
        } else {
            Length::Shrink
        })
        .height(Length::Fill)
        .align_x(if align_left {
            iced::alignment::Horizontal::Left
        } else {
            iced::alignment::Horizontal::Center
        })
        .align_y(iced::alignment::Vertical::Center)
        .padding(Padding::from([0, pad_x]));

    let mut b = button(btn_content)
        .width(if align_left {
            Length::Fill
        } else {
            Length::Shrink
        })
        .height(Length::Fixed(h))
        .padding(0)
        .style(move |_theme, status| {
            let mut color = if selected {
                ThemeTokens::ACCENT
            } else if matches!(status, button::Status::Hovered) && enabled {
                ThemeTokens::TEXT
            } else {
                ThemeTokens::MUTED
            };
            if !enabled {
                color.a = 0.42;
            }
            button::Style {
                background: None,
                text_color: color,
                border: Border::default(),
                shadow: Shadow::default(),
            }
        });
    if let Some(msg) = on_press {
        b = b.on_press(msg);
    }

    let kind = if selected {
        NeuKind::Inset
    } else {
        NeuKind::RaisedSoft
    };
    let mut surf = NeuSurface::new(b, kind)
        .radius(ThemeTokens::CONTROL_RADIUS)
        .focused(selected)
        .opacity(if enabled { 1.0 } else { 0.48 });
    if align_left {
        surf = surf.width(Length::Fill);
    }
    surf.into()
}

/// Full-width centered segmented tab button (used in Settings Normali/Avanzate bar).
pub fn neu_tab_btn<'a, M: Clone + 'a>(
    label: &'a str,
    selected: bool,
    on_press: M,
) -> Element<'a, M> {
    let txt_color = if selected {
        ThemeTokens::ACCENT
    } else {
        ThemeTokens::TEXT
    };
    let content = container(text(label).size(14).color(txt_color))
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill);

    let b = button(content)
        .width(Length::Fill)
        .height(Length::Fixed(34.0))
        .padding(0)
        .on_press(on_press)
        .style(move |_theme, status| {
            let color = if selected {
                ThemeTokens::ACCENT
            } else if matches!(status, button::Status::Hovered) {
                ThemeTokens::TEXT
            } else {
                ThemeTokens::MUTED
            };
            button::Style {
                background: None,
                text_color: color,
                border: Border::default(),
                shadow: Shadow::default(),
            }
        });

    let kind = if selected {
        NeuKind::Inset
    } else {
        NeuKind::RaisedSoft
    };
    NeuSurface::new(b, kind)
        .radius(ThemeTokens::CONTROL_RADIUS)
        .focused(selected)
        .width(Length::Fill)
        .into()
}

/// Compact pill action matching `CompactAction.qml` (used in Review card & timestamps).
pub fn compact_action<'a, M: Clone + 'a>(
    label: impl Into<String>,
    on_press: Option<M>,
) -> Element<'a, M> {
    let enabled = on_press.is_some();
    let mut b = button(text(label.into()).size(12).color(if enabled {
        ThemeTokens::TEXT
    } else {
        ThemeTokens::MUTED
    }))
    .padding(Padding::from([4, 10]))
    .style(move |_theme, status| {
        let mut bg = COLOR_COMPACT_BTN;
        if matches!(status, button::Status::Hovered) && enabled {
            bg = Color::from_rgb(0.4, 0.4, 0.4);
        }
        if !enabled {
            bg.a = 0.4;
        }
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: ThemeTokens::TEXT,
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: 4.0.into(),
            },
            shadow: Shadow::default(),
        }
    });
    if let Some(msg) = on_press {
        b = b.on_press(msg);
    }
    b.into()
}

/// Exact `NeuField.qml`: InsetSurface wrapping a transparent `text_input`.
pub fn neu_field<'a, M: Clone + 'a>(
    placeholder: &str,
    value: &str,
    on_input: Option<impl Fn(String) -> M + 'a>,
) -> Element<'a, M> {
    let mut inp = text_input(placeholder, value)
        .size(14)
        .padding(Padding::from([8, 12]))
        .style(styles::neu_text_input)
        .width(Length::Fill);
    if let Some(cb) = on_input {
        inp = inp.on_input(cb);
    }
    neu_inset(inp)
        .radius(ThemeTokens::CONTROL_RADIUS)
        .width(Length::Fill)
        .into()
}

/// Read-only / locked field matching `SettingField.qml` with `locked: true`.
pub fn locked_field<'a, M: 'a>(value: &str) -> Element<'a, M> {
    neu_inset(
        container(text(value.to_string()).size(14).color(COLOR_MUTED_DARK))
            .padding(Padding::from([9, 12]))
            .width(Length::Fill),
    )
    .radius(ThemeTokens::CONTROL_RADIUS)
    .width(Length::Fill)
    .into()
}

/// Exact `NeuCombo.qml`: InsetSurface wrapping a styled `pick_list`.
pub fn neu_combo<'a, T, M>(
    options: Vec<T>,
    selected: Option<T>,
    on_select: impl Fn(T) -> M + 'a,
) -> Element<'a, M>
where
    T: ToString + PartialEq + Clone + 'a,
    M: Clone + 'a,
{
    let pl = pick_list(options, selected, on_select)
        .text_size(14)
        .padding(Padding::from([8, 12]))
        .width(Length::Fill)
        .style(styles::neu_pick_list)
        .menu_style(styles::neu_pick_list_menu);
    neu_inset(pl)
        .radius(ThemeTokens::CONTROL_RADIUS)
        .width(Length::Fill)
        .into()
}

/// Exact `NeuToggle.qml`: InsetSurface with bold label, optional muted description, and right switch pill.
pub fn neu_toggle<'a, M: Clone + 'a>(
    label: &'a str,
    description: Option<&'a str>,
    checked: bool,
    on_toggle: Option<M>,
) -> Element<'a, M> {
    let enabled = on_toggle.is_some();
    let mut text_col = column![
        text(label)
            .size(13)
            .font(FONT_BOLD)
            .color(ThemeTokens::TEXT)
    ]
    .spacing(2)
    .width(Length::Fill);
    if let Some(desc) = description
        && !desc.is_empty()
    {
        text_col = text_col.push(text(desc).size(11).color(COLOR_MUTED_DARK));
    }

    let knob = container(text(""))
        .width(Length::Fixed(14.0))
        .height(Length::Fixed(14.0))
        .style(move |_| container::Style {
            background: Some(Background::Color(if checked {
                ThemeTokens::ACCENT
            } else {
                COLOR_MUTED_DARK
            })),
            border: Border {
                radius: 7.0.into(),
                ..Border::default()
            },
            ..container::Style::default()
        });

    let switch_track = neu_inset(
        container(knob)
            .width(Length::Fixed(40.0))
            .height(Length::Fixed(22.0))
            .padding(Padding::from([4, 4]))
            .align_x(if checked {
                iced::alignment::Horizontal::Right
            } else {
                iced::alignment::Horizontal::Left
            })
            .align_y(iced::alignment::Vertical::Center),
    )
    .radius(11.0)
    .focused(checked);

    let inner = row![text_col, switch_track]
        .spacing(12)
        .align_y(Alignment::Center)
        .padding(Padding::from([10, 13]))
        .width(Length::Fill);

    let mut btn = button(inner)
        .padding(0)
        .width(Length::Fill)
        .style(|_, _| button::Style {
            background: None,
            text_color: ThemeTokens::TEXT,
            border: Border::default(),
            shadow: Shadow::default(),
        });
    if let Some(msg) = on_toggle {
        btn = btn.on_press(msg);
    }

    neu_inset(btn)
        .radius(ThemeTokens::CONTROL_RADIUS)
        .width(Length::Fill)
        .opacity(if enabled { 1.0 } else { 0.42 })
        .into()
}

/// Exact `NeuProgress.qml`: thin inset bar with orange accent fill (0..=100).
pub fn neu_progress<'a, M: 'a>(percent: u32) -> Element<'a, M> {
    let pct = percent.min(100);
    let fill_portion = pct.max(1) as u16;
    let rem_portion = (100 - pct) as u16;

    let bar_row = if pct == 0 {
        row![
            container(text(""))
                .width(Length::Fill)
                .height(Length::Fixed(6.0))
        ]
    } else if pct >= 100 {
        row![
            container(text(""))
                .width(Length::Fill)
                .height(Length::Fixed(6.0))
                .style(|_| container::Style {
                    background: Some(Background::Color(ThemeTokens::ACCENT)),
                    border: Border {
                        radius: 3.0.into(),
                        ..Border::default()
                    },
                    ..container::Style::default()
                })
        ]
    } else {
        row![
            container(text(""))
                .width(Length::FillPortion(fill_portion))
                .height(Length::Fixed(6.0))
                .style(|_| container::Style {
                    background: Some(Background::Color(ThemeTokens::ACCENT)),
                    border: Border {
                        radius: 3.0.into(),
                        ..Border::default()
                    },
                    ..container::Style::default()
                }),
            container(text(""))
                .width(Length::FillPortion(rem_portion))
                .height(Length::Fixed(6.0)),
        ]
    };

    neu_inset(container(bar_row).padding(Padding::from([1, 1])))
        .radius(4.0)
        .width(Length::Fill)
        .height(Length::Fixed(8.0))
        .into()
}

pub fn field_label<'a, M: 'a>(label: &'a str) -> Element<'a, M> {
    text(label)
        .size(12)
        .font(FONT_BOLD)
        .color(ThemeTokens::MUTED)
        .into()
}

pub fn help_text<'a, M: 'a>(label: impl Into<String>) -> Element<'a, M> {
    text(label.into()).size(12).color(ThemeTokens::MUTED).into()
}

pub fn accent_help<'a, M: 'a>(label: impl Into<String>) -> Element<'a, M> {
    text(label.into())
        .size(12)
        .color(ThemeTokens::ACCENT)
        .into()
}

pub fn metric_row<'a, M: 'a>(label: &'a str, value: impl Into<String>) -> Element<'a, M> {
    row![
        text(label)
            .size(12)
            .color(ThemeTokens::MUTED)
            .width(Length::Fill),
        text(value.into())
            .size(12)
            .font(FONT_BOLD)
            .color(ThemeTokens::TEXT),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .width(Length::Fill)
    .into()
}

pub fn empty_state<'a, M: 'a>(msg: &'a str, min_height: f32) -> Element<'a, M> {
    neu_inset(
        container(text(msg).size(13).color(COLOR_MUTED_DARK))
            .width(Length::Fill)
            .height(Length::Fixed(min_height))
            .padding(Padding::from([14, 16]))
            .align_y(iced::alignment::Vertical::Top),
    )
    .radius(ThemeTokens::CONTROL_RADIUS)
    .width(Length::Fill)
    .into()
}

pub fn status_dot<'a, M: 'a>(active: bool) -> Element<'a, M> {
    container(text(""))
        .width(Length::Fixed(9.0))
        .height(Length::Fixed(9.0))
        .style(move |_| container::Style {
            background: Some(Background::Color(if active {
                ThemeTokens::ACCENT
            } else {
                COLOR_MUTED_DARK
            })),
            border: Border {
                radius: 4.5.into(),
                ..Border::default()
            },
            ..container::Style::default()
        })
        .into()
}

pub fn neu_slider(_theme: &iced::Theme, status: slider::Status) -> slider::Style {
    let hovered = !matches!(status, slider::Status::Active);
    slider::Style {
        rail: slider::Rail {
            backgrounds: (
                Background::Color(ThemeTokens::TEXT),
                Background::Color(COLOR_COMPACT_BTN),
            ),
            width: 4.0,
            border: Border {
                radius: 2.0.into(),
                ..Border::default()
            },
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Circle { radius: 6.0 },
            background: Background::Color(if hovered {
                ThemeTokens::ACCENT
            } else {
                ThemeTokens::TEXT
            }),
            border_width: 0.0,
            border_color: Color::TRANSPARENT,
        },
    }
}

/// Borderless editor that only shows a background while it has the focus.
pub fn segment_editor(_theme: &iced::Theme, status: text_editor::Status) -> text_editor::Style {
    let focused = matches!(status, text_editor::Status::Focused);
    text_editor::Style {
        background: Background::Color(if focused {
            COLOR_EDITOR_FOCUS
        } else {
            Color::TRANSPARENT
        }),
        border: Border {
            radius: 5.0.into(),
            ..Border::default()
        },
        icon: ThemeTokens::MUTED,
        placeholder: ThemeTokens::MUTED,
        value: ThemeTokens::TEXT,
        selection: Color {
            a: 0.35,
            ..ThemeTokens::ACCENT
        },
    }
}
