//! Pixel-faithful Dark Neumorphism widget builders matching UltraTranscribr's QML components
//! (`Card.qml`, `CardHead.qml`, `NeuButton.qml`, `NeuToggle.qml`, `NeuProgress.qml`,
//! `NeuField.qml`, `NeuCombo.qml`, `Metric.qml`, `EmptyState.qml`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::time::{Duration, Instant};

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer;
use iced::advanced::text::{self as adv_text, Paragraph as _};
use iced::advanced::widget::{Tree, tree};
use iced::advanced::{Clipboard, Shell, Widget};
use iced::widget::{
    Column, Row, button, column, container, pick_list, row, slider, text, text_editor, text_input,
};
use iced::{
    Alignment, Background, Border, Color, Element, Event, Font, Length, Padding, Pixels, Point,
    Rectangle, Size, alignment, mouse,
};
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

pub const APP_ICON_SVG: &[u8] = include_bytes!("../../../assets/icons/ultratranscribr.svg");

/// Crisp GPU-rendered brand waveform icon matching `Main.qml` lines 63-87 (`#ff6600`, 6 rounded bars)
/// without invoking `resvg`/`fontdb::load_system_fonts()` at startup.
struct BrandWaveform {
    size: f32,
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for BrandWaveform {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(self.size), Length::Fixed(self.size))
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.resolve(
            Length::Fixed(self.size),
            Length::Fixed(self.size),
            Size::new(self.size, self.size),
        ))
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        // Exact line coordinates in the 24x24 viewBox with stroke-width 1.8 and round caps.
        const BARS: [(f32, f32, f32, f32); 6] = [
            (4.0, 12.0, 6.0, 12.0),
            (8.0, 7.0, 8.0, 17.0),
            (11.0, 4.0, 11.0, 20.0),
            (14.0, 8.0, 14.0, 16.0),
            (17.0, 10.0, 17.0, 14.0),
            (20.0, 12.0, 21.0, 12.0),
        ];
        let bounds = layout.bounds();
        let sx = bounds.width / 24.0;
        let sy = bounds.height / 24.0;
        let half_w = 0.9 * sx;
        let half_h = 0.9 * sy;
        let radius = half_w.min(half_h);
        for (x1, y1, x2, y2) in BARS {
            let left = bounds.x + x1.min(x2) * sx - half_w;
            let top = bounds.y + y1.min(y2) * sy - half_h;
            let right = bounds.x + x1.max(x2) * sx + half_w;
            let bottom = bounds.y + y1.max(y2) * sy + half_h;
            renderer.fill_quad(
                renderer::Quad {
                    bounds: Rectangle {
                        x: left,
                        y: top,
                        width: (right - left).max(1.0),
                        height: (bottom - top).max(1.0),
                    },
                    border: Border {
                        color: Color::TRANSPARENT,
                        width: 0.0,
                        radius: radius.into(),
                    },
                    shadow: iced::Shadow::default(),
                    snap: false,
                },
                Background::Color(ThemeTokens::ACCENT),
            );
        }
    }
}

pub fn brand_waveform_icon<'a, M: 'a>(size: f32) -> Element<'a, M> {
    Element::new(BrandWaveform { size })
}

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
                ..button::Style::default()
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
                ..button::Style::default()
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
            ..button::Style::default()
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
            ..button::Style::default()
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
    let focused = matches!(status, text_editor::Status::Focused { .. });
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
        placeholder: ThemeTokens::MUTED,
        value: ThemeTokens::TEXT,
        selection: Color {
            a: 0.35,
            ..ThemeTokens::ACCENT
        },
    }
}

// ---- Viewport-virtualized read-only text widget (bounded LRU paragraph cache) ----

type RenderParagraph = <iced::Renderer as adv_text::Renderer>::Paragraph;

/// Longest text shaped at once. A longer line is shaped window by window, each window cut where
/// its last visual line starts, so the text wraps exactly as one paragraph would.
const VIRTUAL_WINDOW_MAX_BYTES: usize = 1024;
/// Shaping time a frame may spend on chunks that turned visible.
const VIRTUAL_MEASURE_BUDGET: Duration = Duration::from_millis(4);
/// Shaped paragraphs kept; raised to twice the visible chunks so a tall viewport never thrashes.
const VIRTUAL_PARAGRAPH_LRU_MIN: usize = 96;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ChunkCacheKey {
    hash: u64,
    len: usize,
    width_px: u32,
    size_tenths: u16,
    mono: bool,
}

/// Shaped windows of the current text at the current geometry:
/// (hash, len, ends its line) -> (cut, height). A window that ends its line is never cut.
type ShapedWindows = HashMap<(u64, usize, bool), (usize, f32)>;

/// A piece of one line. `start..end` is drawn; `start..shape_end` is what gets shaped (longer
/// when the window was cut at its last visual line, which then begins the next chunk).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Chunk {
    start: usize,
    end: usize,
    shape_end: usize,
    line: usize,
    hash: u64,
    height: f32,
    exact: bool,
}

/// Layout of the text split into chunks. Heights start as estimates and become exact once a
/// chunk is shaped while visible; layout and drawing both use `offsets`, so they always agree.
struct VirtualTextState {
    content_hash: u64,
    content_len: usize,
    width: f32,
    width_px: u32,
    size: f32,
    size_tenths: u16,
    mono: bool,
    chunks: Vec<Chunk>,
    shaped: ShapedWindows,
    offsets: Vec<f32>,
    total_height: f32,
    cache: HashMap<ChunkCacheKey, (u64, RenderParagraph)>,
    capacity: usize,
    tick: u64,
    /// Part of the widget on screen at the last frame, relative to its top.
    view: Option<(f32, f32)>,
    /// End of the shaping budget the last layout started, shared with the frame that follows.
    layout_deadline: Option<Instant>,
}

impl Default for VirtualTextState {
    fn default() -> Self {
        Self {
            content_hash: 0,
            content_len: usize::MAX,
            width: 0.0,
            width_px: 0,
            size: 0.0,
            size_tenths: 0,
            mono: false,
            chunks: Vec::new(),
            shaped: HashMap::new(),
            offsets: vec![0.0],
            total_height: 0.0,
            cache: HashMap::new(),
            capacity: VIRTUAL_PARAGRAPH_LRU_MIN,
            tick: 0,
            view: None,
            layout_deadline: None,
        }
    }
}

/// Folded-multiply hash (wyhash family): the whole text is hashed at every layout, and this is
/// several times faster than SipHash on long texts. 64 well-mixed bits keep an accidental
/// collision (which would show stale text) out of reach; the text is the user's own, so nobody
/// crafts collisions.
fn hash_bytes(bytes: &[u8]) -> u64 {
    const P0: u64 = 0xa076_1d64_78bd_642f;
    const P1: u64 = 0xe703_7ed1_a0b4_28db;
    const P2: u64 = 0x8ebc_6af0_9c88_c6e3;
    fn fold(a: u64, b: u64) -> u64 {
        let product = u128::from(a) * u128::from(b);
        (product as u64) ^ ((product >> 64) as u64)
    }
    fn halves(block: &[u8; 16]) -> (u64, u64) {
        let (lo, hi) = block.split_at(8);
        (
            u64::from_le_bytes(lo.try_into().expect("8 bytes")),
            u64::from_le_bytes(hi.try_into().expect("8 bytes")),
        )
    }
    let len = bytes.len() as u64;
    let mut seed = P0 ^ len;
    let (blocks, tail) = bytes.as_chunks::<16>();
    for block in blocks {
        let (a, b) = halves(block);
        seed = fold(a ^ P1, b ^ seed);
    }
    let mut last = [0u8; 16];
    last[..tail.len()].copy_from_slice(tail);
    let (a, b) = halves(&last);
    fold(fold(a ^ P1, b ^ seed) ^ P2, len ^ P0)
}

/// Lines of `content` as byte ranges, without the line endings. Breaks where the text
/// renderer does: `\n`, `\r\n`, `\r` and `\n\r`; text ending with a break has a last empty line.
fn line_ranges(content: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let bytes = content.as_bytes();
    let mut start = Some(0);
    std::iter::from_fn(move || {
        let from = start?;
        let Some(at) = bytes[from..]
            .iter()
            .position(|b| matches!(b, b'\n' | b'\r'))
        else {
            start = None;
            return Some(from..bytes.len());
        };
        let end = from + at;
        let pair = matches!(bytes.get(end..end + 2), Some(b"\r\n" | b"\n\r"));
        start = Some(end + if pair { 2 } else { 1 });
        Some(from..end)
    })
}

/// End of the window that starts at `start` in a line ending at `line_end`: at most
/// `VIRTUAL_WINDOW_MAX_BYTES`, on a char boundary, after a space when there is one.
fn window_end(content: &str, start: usize, line_end: usize) -> usize {
    if line_end - start <= VIRTUAL_WINDOW_MAX_BYTES {
        return line_end;
    }
    let bytes = content.as_bytes();
    let mut split = start + VIRTUAL_WINDOW_MAX_BYTES;
    while split > start && !content.is_char_boundary(split) {
        split -= 1;
    }
    let floor = start + VIRTUAL_WINDOW_MAX_BYTES / 4;
    let mut ws = split;
    while ws > floor && bytes[ws - 1] != b' ' && bytes[ws - 1] != b'\t' {
        ws -= 1;
    }
    let mut cut = if ws > floor { ws } else { split };
    if cut == start {
        // A single character longer than the limit.
        cut = start + 1;
        while !content.is_char_boundary(cut) {
            cut += 1;
        }
    }
    cut
}

fn estimate_chunk_height(slice: &str, line_h: f32, chars_per_line: usize) -> f32 {
    let chars = if slice.is_ascii() {
        slice.len()
    } else {
        slice.chars().count()
    };
    chars.div_ceil(chars_per_line).max(1) as f32 * line_h
}

/// Splits one line into windows, taking the cut and height of windows already shaped from
/// `known` (and recording them in `used`).
fn split_line(
    content: &str,
    line: usize,
    range: Range<usize>,
    (line_h, chars_per_line): (f32, usize),
    known: &ShapedWindows,
    mut used: Option<&mut ShapedWindows>,
    out: &mut Vec<Chunk>,
) {
    let mut start = range.start;
    loop {
        let shape_end = window_end(content, start, range.end);
        let hash = hash_bytes(&content.as_bytes()[start..shape_end]);
        let len = shape_end - start;
        let key = (hash, len, shape_end == range.end);
        let (end, height, exact) = match known.get(&key) {
            Some(&(cut, height)) => {
                if let Some(used) = used.as_deref_mut() {
                    used.insert(key, (cut, height));
                }
                (start + if cut == 0 { len } else { cut }, height, true)
            }
            None => (
                shape_end,
                estimate_chunk_height(&content[start..shape_end], line_h, chars_per_line),
                false,
            ),
        };
        out.push(Chunk {
            start,
            end,
            shape_end,
            line,
            hash,
            height,
            exact,
        });
        start = end;
        if start >= range.end {
            break;
        }
    }
}

impl VirtualTextState {
    fn line_height(&self) -> f32 {
        self.size * 1.3
    }

    fn key(&self, chunk: &Chunk) -> ChunkCacheKey {
        ChunkCacheKey {
            hash: chunk.hash,
            len: chunk.shape_end - chunk.start,
            width_px: self.width_px,
            size_tenths: self.size_tenths,
            mono: self.mono,
        }
    }

    fn sync_layout(&mut self, content: &str, width: f32, size: f32, mono: bool) {
        let width_px = width.round().max(60.0) as u32;
        let size_tenths = (size * 10.0).round() as u16;
        let hash = hash_bytes(content.as_bytes());
        let same_geometry =
            self.width_px == width_px && self.size_tenths == size_tenths && self.mono == mono;
        if same_geometry && self.content_hash == hash && self.content_len == content.len() {
            return;
        }
        if !same_geometry {
            // Another width wraps differently.
            self.shaped.clear();
            self.cache.clear();
        }
        self.content_hash = hash;
        self.content_len = content.len();
        self.width = width;
        self.width_px = width_px;
        self.size = size;
        self.size_tenths = size_tenths;
        self.mono = mono;
        self.rebuild_chunks(content);
    }

    /// The height of `content` at `width`. New text or a new width is measured where the view
    /// was, so the frame that follows rarely has to lay the whole window out again.
    fn lay_out(
        &mut self,
        content: &str,
        (width, size): (f32, f32),
        font: Font,
        budget: Duration,
    ) -> f32 {
        self.sync_layout(content, width, size, font == FONT_MONO);
        if let Some((top, bottom)) = self.view {
            let deadline = Instant::now() + budget;
            self.layout_deadline = Some(deadline);
            self.measure(top, bottom, content, font, Some(deadline));
        }
        self.total_height
    }

    fn chars_per_line(&self) -> usize {
        let char_factor = if self.mono { 0.60 } else { 0.50 };
        (self.width / (self.size * char_factor)).floor().max(1.0) as usize
    }

    /// Splits the text again, reusing what was shaped (unchanged lines of an appended log).
    fn rebuild_chunks(&mut self, content: &str) {
        let known = std::mem::take(&mut self.shaped);
        let (line_h, chars_per_line) = (self.line_height(), self.chars_per_line());
        self.chunks.clear();
        for (line, range) in line_ranges(content).enumerate() {
            split_line(
                content,
                line,
                range,
                (line_h, chars_per_line),
                &known,
                Some(&mut self.shaped),
                &mut self.chunks,
            );
        }
        self.recompute_offsets();
    }

    /// Chunk `idx` was cut short: the rest of its line is split again from the cut.
    fn resplit_after(&mut self, idx: usize, content: &str) {
        let line = self.chunks[idx].line;
        let mut tail_end = idx + 1;
        while tail_end < self.chunks.len() && self.chunks[tail_end].line == line {
            tail_end += 1;
        }
        let line_end = self.chunks[tail_end - 1].shape_end;
        let mut tail = Vec::new();
        split_line(
            content,
            line,
            self.chunks[idx].end..line_end,
            (self.line_height(), self.chars_per_line()),
            &self.shaped,
            None,
            &mut tail,
        );
        self.chunks.splice(idx + 1..tail_end, tail);
        self.recompute_offsets();
    }

    fn recompute_offsets(&mut self) {
        self.offsets.clear();
        self.offsets.reserve(self.chunks.len() + 1);
        self.offsets.push(0.0);
        let mut y = 0.0_f32;
        for chunk in &self.chunks {
            y += chunk.height;
            self.offsets.push(y);
        }
        self.total_height = y.max(self.line_height());
    }

    /// Chunks overlapping `top..bottom`, relative to the widget.
    fn chunks_between(&self, top: f32, bottom: f32) -> Range<usize> {
        let count = self.chunks.len();
        if count == 0 {
            return 0..0;
        }
        let first = self
            .offsets
            .partition_point(|y| *y <= top)
            .saturating_sub(1)
            .min(count - 1);
        let last = self
            .offsets
            .partition_point(|y| *y < bottom)
            .clamp(first + 1, count);
        first..last
    }

    /// The next chunk to shape for `range` to be exact: a cut moves every later chunk of its
    /// line, so the earliest estimated chunk of that line comes first.
    fn next_to_shape(&self, range: Range<usize>) -> Option<usize> {
        let target = range.into_iter().find(|&i| !self.chunks[i].exact)?;
        let line = self.chunks[target].line;
        let mut first = target;
        while first > 0 && self.chunks[first - 1].line == line {
            first -= 1;
        }
        (first..=target).find(|&i| !self.chunks[i].exact)
    }

    /// Shapes the chunks visible in `top..bottom` and stores their exact layout, stopping at
    /// `deadline` (the rest waits for the next frame). Returns whether the layout moved and
    /// whether everything visible is exact.
    fn measure(
        &mut self,
        top: f32,
        bottom: f32,
        content: &str,
        font: Font,
        deadline: Option<Instant>,
    ) -> (bool, bool) {
        let line_h = self.line_height();
        let mut moved = false;
        // Bounded: each step makes one chunk exact.
        for _ in 0..content.len() / (VIRTUAL_WINDOW_MAX_BYTES / 4) + 64 {
            let range = self.chunks_between(top, bottom);
            self.capacity = VIRTUAL_PARAGRAPH_LRU_MIN.max(range.len() * 2);
            let Some(idx) = self.next_to_shape(range) else {
                return (moved, true);
            };
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return (moved, false);
            }
            let chunk = self.chunks[idx];
            let len = chunk.shape_end - chunk.start;
            let line_ends = content
                .as_bytes()
                .get(chunk.shape_end)
                .is_none_or(|b| matches!(b, b'\n' | b'\r'));
            let Some(para) = self.get_or_shape(idx, content, font) else {
                // Stale range (hash collision): keep the estimate.
                self.chunks[idx].exact = true;
                continue;
            };
            let lines = (para.min_bounds().height / line_h).round().max(1.0) as usize;
            let cut = (!line_ends && lines > 1)
                .then(|| {
                    para.hit_test(Point::new(0.0, (lines as f32 - 0.5) * line_h))
                        .map(adv_text::Hit::cursor)
                })
                .flatten()
                .filter(|&cut| cut > 0 && cut < len && content.is_char_boundary(chunk.start + cut));
            let (cut, height) = match cut {
                Some(cut) => (cut, (lines - 1) as f32 * line_h),
                None => (len, para.min_bounds().height.max(line_h)),
            };
            self.shaped
                .insert((chunk.hash, len, line_ends), (cut, height));
            let entry = &mut self.chunks[idx];
            entry.exact = true;
            if chunk.start + cut != chunk.end {
                // The line continues from the cut: its later chunks are split again.
                entry.end = chunk.start + cut;
                entry.height = height;
                self.resplit_after(idx, content);
                moved = true;
            } else if (height - entry.height).abs() > 0.5 {
                entry.height = height;
                moved = true;
                self.recompute_offsets();
            }
        }
        (moved, false)
    }

    fn get_or_shape(&mut self, idx: usize, content: &str, font: Font) -> Option<&RenderParagraph> {
        let chunk = self.chunks[idx];
        // A stale range (hash collision) is skipped rather than sliced.
        let slice = content.get(chunk.start..chunk.shape_end)?;
        let key = self.key(&chunk);
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        if self.cache.contains_key(&key) {
            let entry = self.cache.get_mut(&key)?;
            entry.0 = tick;
            return Some(&entry.1);
        }
        while self.cache.len() >= self.capacity {
            let Some(oldest) = self
                .cache
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| *k)
            else {
                break;
            };
            self.cache.remove(&oldest);
        }
        let para = RenderParagraph::with_text(adv_text::Text {
            content: slice,
            bounds: Size::new(self.width, f32::INFINITY),
            size: Pixels(self.size),
            line_height: adv_text::LineHeight::default(),
            font,
            align_x: adv_text::Alignment::Left,
            align_y: alignment::Vertical::Top,
            shaping: adv_text::Shaping::Auto,
            wrapping: adv_text::Wrapping::Word,
        });
        Some(&self.cache.entry(key).or_insert((tick, para)).1)
    }
}

/// Read-only viewport-virtualized text widget that shapes only the chunks visible inside its
/// parent `scrollable` viewport, keeping layout O(lines) and memory bounded via an LRU cache.
pub struct VirtualText<'a> {
    content: &'a str,
    size: f32,
    font: Font,
    color: Color,
}

impl<'a> VirtualText<'a> {
    pub fn new(content: &'a str, size: f32, font: Font, color: Color) -> Self {
        Self {
            content,
            size,
            font,
            color,
        }
    }
}

impl<'a, Message> Widget<Message, iced::Theme, iced::Renderer> for VirtualText<'a> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<RefCell<VirtualTextState>>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(RefCell::new(VirtualTextState::default()))
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Shrink)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let max_w = limits.max().width.max(60.0);
        let state_cell = tree.state.downcast_ref::<RefCell<VirtualTextState>>();
        let total_h = state_cell.borrow_mut().lay_out(
            self.content,
            (max_w, self.size),
            self.font,
            VIRTUAL_MEASURE_BUDGET,
        );
        layout::Node::new(limits.resolve(Length::Fill, Length::Shrink, Size::new(max_w, total_h)))
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        // Runs before every frame: the chunks about to be drawn get their exact layout, and the
        // layout is redone in the same frame when an estimate was wrong.
        if !matches!(
            event,
            Event::Window(iced::window::Event::RedrawRequested(_))
        ) {
            return;
        }
        let bounds = layout.bounds();
        let top = viewport.y - bounds.y;
        let bottom = top + viewport.height;
        if bottom <= 0.0 || top >= bounds.height {
            return;
        }
        let state_cell = tree.state.downcast_ref::<RefCell<VirtualTextState>>();
        let mut st = state_cell.borrow_mut();
        let top = top.max(0.0);
        st.view = Some((top, bottom));
        let now = Instant::now();
        let deadline = match st.layout_deadline.take() {
            // A layout of this same frame already spent part of the budget.
            Some(end) if end + VIRTUAL_MEASURE_BUDGET > now => end.max(now),
            _ => now + VIRTUAL_MEASURE_BUDGET,
        };
        let (moved, done) = st.measure(top, bottom, self.content, self.font, Some(deadline));
        if moved {
            shell.invalidate_layout();
        }
        if moved || !done {
            // What moved into view, or did not fit in this frame, is measured on the next one.
            shell.request_redraw();
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::text::Renderer as TextRenderer;

        let bounds = layout.bounds();
        let state_cell = tree.state.downcast_ref::<RefCell<VirtualTextState>>();
        let mut st = state_cell.borrow_mut();
        let top = (viewport.y - bounds.y).max(0.0);
        let bottom = viewport.y + viewport.height - bounds.y;
        if bottom <= 0.0 {
            return;
        }
        for idx in st.chunks_between(top, bottom) {
            let y = bounds.y + st.offsets[idx];
            // A cut chunk shows its window without the last line, which starts the next chunk.
            let clip = Rectangle {
                x: bounds.x,
                y,
                width: bounds.width,
                height: st.chunks[idx].height,
            };
            let Some(clip) = clip.intersection(viewport) else {
                continue;
            };
            // Shaping is left to `update`, within its frame budget: a chunk it did not reach
            // yet shows on the next frame.
            let chunk = st.chunks[idx];
            if !chunk.exact && !st.cache.contains_key(&st.key(&chunk)) {
                continue;
            }
            if let Some(para) = st.get_or_shape(idx, self.content, self.font) {
                renderer.fill_paragraph(para, Point::new(bounds.x, y), self.color, clip);
            }
        }
    }
}

impl<'a, Message: 'a> From<VirtualText<'a>> for Element<'a, Message> {
    fn from(widget: VirtualText<'a>) -> Self {
        Element::new(widget)
    }
}

pub fn virtual_text<'a>(content: &'a str, size: f32, font: Font, color: Color) -> VirtualText<'a> {
    VirtualText::new(content, size, font, color)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn laid_out(content: &str, width: f32) -> VirtualTextState {
        let mut st = VirtualTextState::default();
        st.sync_layout(content, width, 13.0, false);
        st
    }

    fn assert_contiguous(st: &VirtualTextState, content: &str) {
        let mut lines = line_ranges(content).peekable();
        let mut expected = lines.next().unwrap().start;
        for (i, chunk) in st.chunks.iter().enumerate() {
            assert_eq!(
                chunk.start, expected,
                "chunk {i} starts where the last one ended"
            );
            assert!(content.is_char_boundary(chunk.end));
            expected = chunk.end;
            let next_line = st.chunks.get(i + 1).is_none_or(|c| c.line != chunk.line);
            if next_line && let Some(range) = lines.next() {
                expected = range.start;
            }
        }
    }

    #[test]
    fn every_one_byte_edit_changes_the_hash() {
        let text = "Una riga di trascrizione, abbastanza lunga da coprire più blocchi.".repeat(3);
        let base = hash_bytes(text.as_bytes());
        let mut seen = std::collections::HashSet::from([base]);
        for at in 0..text.len() {
            let mut edited = text.clone().into_bytes();
            edited[at] ^= 1;
            assert!(
                seen.insert(hash_bytes(&edited)),
                "collision editing byte {at}"
            );
        }
        for len in 0..text.len() {
            assert!(
                seen.insert(hash_bytes(&text.as_bytes()[..len])),
                "prefix {len}"
            );
        }
        assert_ne!(hash_bytes(b"a"), hash_bytes(b"a\0"));
    }

    #[test]
    fn lines_break_on_every_line_ending() {
        let text = "uno\r\ndue\rtre\nquattro\n\rcinque\n";
        let lines: Vec<&str> = line_ranges(text).map(|r| &text[r]).collect();
        assert_eq!(lines, ["uno", "due", "tre", "quattro", "cinque", ""]);
        assert_eq!(line_ranges("").count(), 1);
    }

    #[test]
    fn a_line_ending_in_crlf_is_not_cut() {
        let text = format!("{}\r\nseconda riga", "parola ".repeat(100));
        let mut st = laid_out(&text, 480.0);
        st.measure(0.0, 10_000.0, &text, Font::DEFAULT, None);
        assert_eq!(st.chunks.iter().filter(|c| c.line == 0).count(), 1);
        assert_contiguous(&st, &text);
    }

    #[test]
    fn windows_cover_every_line_on_char_boundaries() {
        let content = format!("uno\n\n{}\nfine\n", "è parola ".repeat(300));
        let st = laid_out(&content, 500.0);
        assert_contiguous(&st, &content);
        assert_eq!(st.chunks.last().unwrap().start, content.len());
        assert!(
            st.chunks
                .iter()
                .all(|c| c.shape_end - c.start <= VIRTUAL_WINDOW_MAX_BYTES)
        );
        let single = "€".repeat(VIRTUAL_WINDOW_MAX_BYTES);
        let st = laid_out(&single, 500.0);
        assert_contiguous(&st, &single);
        assert!(st.chunks.iter().all(|c| c.end > c.start));
    }

    #[test]
    fn a_long_line_wraps_exactly_like_one_paragraph() {
        let line = "La pipeline locale conserva le bozze di modifica su disco. ".repeat(120);
        let width = 480.0;
        let mut st = laid_out(&line, width);
        assert!(st.chunks.len() > 3);
        let total = st.total_height + 1.0;
        assert_eq!(
            st.measure(0.0, total * 4.0, &line, Font::DEFAULT, None),
            (true, true)
        );
        assert!(st.chunks.iter().all(|c| c.exact));
        assert_contiguous(&st, &line);
        let whole = RenderParagraph::with_text(adv_text::Text {
            content: line.as_str(),
            bounds: Size::new(width, f32::INFINITY),
            size: Pixels(13.0),
            line_height: adv_text::LineHeight::default(),
            font: Font::DEFAULT,
            align_x: adv_text::Alignment::Left,
            align_y: alignment::Vertical::Top,
            shaping: adv_text::Shaping::Auto,
            wrapping: adv_text::Wrapping::Word,
        });
        assert!((st.total_height - whole.min_bounds().height).abs() < 0.5);
    }

    #[test]
    fn new_text_is_measured_by_the_layout_where_the_view_was() {
        let first = "Prima versione del testo generato dal profilo. ".repeat(80);
        let lay_out = |st: &mut VirtualTextState, text: &str, width: f32| {
            st.lay_out(text, (width, 13.0), Font::DEFAULT, Duration::from_secs(60))
        };
        let mut st = VirtualTextState::default();
        lay_out(&mut st, &first, 480.0);
        st.view = Some((0.0, 300.0));
        let second = "Seconda versione, riscritta dal post-processing. ".repeat(90);
        let height = lay_out(&mut st, &second, 480.0);
        let visible = st.chunks_between(0.0, 300.0);
        assert!(st.chunks[visible].iter().all(|c| c.exact));
        assert_eq!(
            st.measure(0.0, 300.0, &second, Font::DEFAULT, None),
            (false, true),
            "the frame after the layout has nothing left to move"
        );
        assert_eq!(st.total_height, height);
        let narrower = lay_out(&mut st, &second, 360.0);
        assert!(narrower > height);
        let visible = st.chunks_between(0.0, 300.0);
        assert!(
            st.chunks[visible].iter().all(|c| c.exact),
            "a new width too"
        );
    }

    #[test]
    fn shaping_that_does_not_fit_in_a_frame_continues_on_the_next() {
        let line = "Il sistema sincronizza gli interventi dei diversi interlocutori. ".repeat(60);
        let mut st = laid_out(&line, 480.0);
        let past = Instant::now();
        assert_eq!(
            st.measure(0.0, 10_000.0, &line, Font::DEFAULT, Some(past)),
            (false, false)
        );
        assert!(st.chunks.iter().all(|c| !c.exact));
        assert_eq!(
            st.measure(0.0, 10_000.0, &line, Font::DEFAULT, None),
            (true, true)
        );
        assert_contiguous(&st, &line);
    }

    #[test]
    fn a_window_that_ended_its_line_is_cut_once_the_line_grows() {
        // The last window (~600 bytes after the first cut) ends with a space; text without
        // spaces (it breaks at hyphens) appended later makes the same bytes a mid-line window.
        let base = "parola ".repeat(230);
        let mut st = laid_out(&base, 300.0);
        assert!(st.measure(0.0, 100_000.0, &base, Font::DEFAULT, None).1);
        let grown = format!("{base}{}", "abc-".repeat(275));
        st.sync_layout(&grown, 300.0, 13.0, false);
        let reused = &st.chunks[1];
        assert_eq!(reused.shape_end, base.len(), "same bytes, now mid-line");
        assert!(!reused.exact, "its uncut layout does not apply mid-line");
        assert!(st.measure(0.0, 100_000.0, &grown, Font::DEFAULT, None).1);
        assert_contiguous(&st, &grown);
        let whole = RenderParagraph::with_text(adv_text::Text {
            content: grown.as_str(),
            bounds: Size::new(300.0, f32::INFINITY),
            size: Pixels(13.0),
            line_height: adv_text::LineHeight::default(),
            font: Font::DEFAULT,
            align_x: adv_text::Alignment::Left,
            align_y: alignment::Vertical::Top,
            shaping: adv_text::Shaping::Auto,
            wrapping: adv_text::Wrapping::Word,
        });
        assert!((st.total_height - whole.min_bounds().height).abs() < 0.5);
    }

    #[test]
    fn appended_lines_keep_what_was_shaped() {
        let mut st = laid_out("riga uno\nriga due", 400.0);
        assert_eq!(
            st.measure(0.0, 100.0, "riga uno\nriga due", Font::DEFAULT, None),
            (false, true)
        );
        assert!(st.chunks.iter().all(|c| c.exact));
        st.sync_layout("riga uno\nriga due\nriga tre", 400.0, 13.0, false);
        assert!(st.chunks[0].exact && st.chunks[1].exact);
        assert!(!st.chunks[2].exact);
        assert_eq!(st.shaped.len(), 2);
        assert!(
            st.shaped.keys().all(|k| k.2),
            "short lines end where they are shaped"
        );
        // Another width wraps differently: everything is estimated again.
        st.sync_layout("riga uno\nriga due\nriga tre", 300.0, 13.0, false);
        assert!(st.chunks.iter().all(|c| !c.exact));
        assert!(st.shaped.is_empty());
    }

    #[test]
    fn the_visible_range_follows_the_offsets() {
        let mut st = VirtualTextState::default();
        st.sync_layout(&"riga\n".repeat(100), 400.0, 10.0, true);
        let line = 13.0;
        assert_eq!(st.chunks.len(), 101);
        assert_eq!(st.chunks_between(0.0, line * 3.0), 0..3);
        assert_eq!(st.chunks_between(line * 10.5, line * 12.0), 10..12);
        assert_eq!(st.chunks_between(line * 500.0, line * 600.0), 100..101);
    }
}
