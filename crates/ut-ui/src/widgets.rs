//! Pixel-faithful Dark Neumorphism widget builders matching UltraTranscribr's QML components
//! (`Card.qml`, `CardHead.qml`, `NeuButton.qml`, `NeuToggle.qml`, `NeuProgress.qml`,
//! `NeuField.qml`, `NeuCombo.qml`, `Metric.qml`, `EmptyState.qml`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;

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

const VIRTUAL_CHUNK_MAX_BYTES: usize = 512;
const VIRTUAL_PARAGRAPH_LRU_MAX: usize = 96;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ChunkCacheKey {
    hash: u64,
    len: usize,
    width_px: u32,
    size_tenths: u16,
    mono: bool,
}

struct VirtualTextState {
    content_hash: u64,
    content_len: usize,
    width_px: u32,
    size_tenths: u16,
    mono: bool,
    chunks: Vec<Range<usize>>,
    chunk_hashes: Vec<u64>,
    offsets: Vec<f32>,
    total_height: f32,
    cache: HashMap<ChunkCacheKey, (u64, RenderParagraph)>,
    tick: u64,
}

impl Default for VirtualTextState {
    fn default() -> Self {
        Self {
            content_hash: 0,
            content_len: usize::MAX,
            width_px: 0,
            size_tenths: 0,
            mono: false,
            chunks: Vec::new(),
            chunk_hashes: Vec::new(),
            offsets: vec![0.0],
            total_height: 0.0,
            cache: HashMap::new(),
            tick: 0,
        }
    }
}

#[inline]
fn fast_hash_bytes(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut chunks = bytes.chunks_exact(8);
    for c in &mut chunks {
        let v = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        h ^= v;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    for &b in chunks.remainder() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^ (bytes.len() as u64)
}

fn split_virtual_chunks(content: &str) -> Vec<Range<usize>> {
    let bytes = content.as_bytes();
    let mut chunks = Vec::new();
    let mut start = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            push_wrapped_chunks(content, start..idx, &mut chunks);
            start = idx + 1;
        }
    }
    if start <= bytes.len() {
        push_wrapped_chunks(content, start..bytes.len(), &mut chunks);
    }
    chunks
}

fn push_wrapped_chunks(content: &str, range: Range<usize>, out: &mut Vec<Range<usize>>) {
    let mut start = range.start;
    let end = range.end;
    if end - start <= VIRTUAL_CHUNK_MAX_BYTES {
        out.push(start..end);
        return;
    }
    let bytes = content.as_bytes();
    while start < end {
        let max_end = (start + VIRTUAL_CHUNK_MAX_BYTES).min(end);
        if max_end == end {
            out.push(start..end);
            break;
        }
        // Walk back to a UTF-8 char boundary, then prefer a whitespace split.
        let mut split = max_end;
        while split > start && !content.is_char_boundary(split) {
            split -= 1;
        }
        let mut ws = split;
        while ws > start + 128 && bytes[ws - 1] != b' ' && bytes[ws - 1] != b'\t' {
            ws -= 1;
        }
        let cut = if ws > start + 128 { ws } else { split };
        let cut = cut.max(start + 1);
        out.push(start..cut);
        start = cut;
    }
}

impl VirtualTextState {
    fn sync_layout(&mut self, content: &str, width: f32, size: f32, mono: bool) {
        let width_px = width.round().max(60.0) as u32;
        let size_tenths = (size * 10.0).round() as u16;
        let hash = fast_hash_bytes(content.as_bytes());
        if self.content_hash == hash
            && self.content_len == content.len()
            && self.width_px == width_px
            && self.size_tenths == size_tenths
            && self.mono == mono
        {
            return;
        }
        if self.width_px != width_px || self.size_tenths != size_tenths || self.mono != mono {
            self.cache.clear();
        }
        self.content_hash = hash;
        self.content_len = content.len();
        self.width_px = width_px;
        self.size_tenths = size_tenths;
        self.mono = mono;

        self.chunks = split_virtual_chunks(content);
        self.chunk_hashes.clear();
        self.chunk_hashes.reserve(self.chunks.len());
        self.offsets.clear();
        self.offsets.reserve(self.chunks.len() + 1);
        self.offsets.push(0.0);

        let line_h = size * 1.3;
        let char_factor = if mono { 0.60 } else { 0.50 };
        let chars_per_line = (width / (size * char_factor)).floor().max(1.0) as usize;
        let mut y = 0.0_f32;
        for range in &self.chunks {
            let slice = &content[range.clone()];
            self.chunk_hashes.push(fast_hash_bytes(slice.as_bytes()));
            let mut lines: usize = 0;
            for raw_line in slice.split('\n') {
                let chars = if raw_line.is_ascii() {
                    raw_line.len()
                } else {
                    raw_line.chars().count()
                };
                lines += if chars == 0 {
                    1
                } else {
                    chars.div_ceil(chars_per_line)
                };
            }
            y += lines.max(1) as f32 * line_h;
            self.offsets.push(y);
        }
        self.total_height = y.max(line_h);
    }

    fn get_or_shape(
        &mut self,
        idx: usize,
        content: &str,
        width: f32,
        size: f32,
        font: Font,
    ) -> &RenderParagraph {
        let range = self.chunks[idx].clone();
        let slice = &content[range];
        let key = ChunkCacheKey {
            hash: self.chunk_hashes[idx],
            len: slice.len(),
            width_px: self.width_px,
            size_tenths: self.size_tenths,
            mono: self.mono,
        };
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        if self.cache.contains_key(&key) {
            let entry = self.cache.get_mut(&key).unwrap();
            entry.0 = tick;
            return &entry.1;
        }
        if self.cache.len() >= VIRTUAL_PARAGRAPH_LRU_MAX
            && let Some(oldest) = self
                .cache
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| *k)
        {
            self.cache.remove(&oldest);
        }
        let para = RenderParagraph::with_text(adv_text::Text {
            content: slice,
            bounds: Size::new(width, f32::INFINITY),
            size: Pixels(size),
            line_height: adv_text::LineHeight::default(),
            font,
            align_x: adv_text::Alignment::Left,
            align_y: alignment::Vertical::Top,
            shaping: adv_text::Shaping::Auto,
            wrapping: adv_text::Wrapping::Word,
        });
        self.cache.insert(key, (tick, para));
        &self.cache.get(&key).unwrap().1
    }
}

/// Read-only viewport-virtualized text widget that shapes only the lines visible inside its
/// parent `scrollable` viewport, keeping layout O(lines) and memory bounded via an LRU cache.
pub struct VirtualText<'a> {
    content: &'a str,
    size: f32,
    font: Font,
    color: Color,
    anchor_bottom: bool,
}

impl<'a> VirtualText<'a> {
    pub fn new(content: &'a str, size: f32, font: Font, color: Color) -> Self {
        Self {
            content,
            size,
            font,
            color,
            anchor_bottom: false,
        }
    }

    pub fn anchor_bottom(mut self, enabled: bool) -> Self {
        self.anchor_bottom = enabled;
        self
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
        let mono = self.font == FONT_MONO;
        let state_cell = tree.state.downcast_ref::<RefCell<VirtualTextState>>();
        let total_h = {
            let mut st = state_cell.borrow_mut();
            st.sync_layout(self.content, max_w, self.size, mono);
            st.total_height
        };
        layout::Node::new(limits.resolve(
            Length::Fill,
            Length::Shrink,
            Size::new(max_w, total_h),
        ))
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
        let count = st.chunks.len();
        if count == 0 {
            return;
        }
        let line_h = self.size * 1.3;
        let vis_top = (viewport.y - bounds.y).max(0.0);
        let vis_bot = (viewport.y + viewport.height - bounds.y).max(vis_top);

        if self.anchor_bottom && vis_bot >= bounds.height - 2.0 {
            let mut cur_y = bounds.y + bounds.height;
            for idx in (0..count).rev() {
                if cur_y < viewport.y - line_h {
                    break;
                }
                let para = st.get_or_shape(idx, self.content, bounds.width, self.size, self.font);
                let h = para.min_bounds().height.max(line_h);
                cur_y -= h;
                if cur_y + h >= viewport.y && cur_y <= viewport.y + viewport.height {
                    renderer.fill_paragraph(para, Point::new(bounds.x, cur_y), self.color, *viewport);
                }
            }
        } else {
            let first = st
                .offsets
                .partition_point(|y| *y <= vis_top)
                .saturating_sub(1)
                .min(count - 1);
            let mut cur_y = bounds.y + st.offsets[first];
            for idx in first..count {
                if cur_y > viewport.y + viewport.height + 2.0 {
                    break;
                }
                let para = st.get_or_shape(idx, self.content, bounds.width, self.size, self.font);
                let h = para.min_bounds().height.max(line_h);
                if cur_y + h >= viewport.y {
                    renderer.fill_paragraph(para, Point::new(bounds.x, cur_y), self.color, *viewport);
                }
                cur_y += h;
            }
        }
    }

    fn update(
        &mut self,
        _tree: &mut Tree,
        _event: &Event,
        _layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        _shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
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
