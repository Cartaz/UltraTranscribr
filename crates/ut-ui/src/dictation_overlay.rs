//! Dictation pill on a layer-shell surface: it never takes the focus and clicks pass through it.
//! Alive only while dictation is.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, Weight, Wrap};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, Region};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{
    delegate_compositor, delegate_layer, delegate_output, delegate_registry, delegate_shm,
    registry_handlers,
};
use tiny_skia::{
    Color, FillRule, Paint, PathBuilder, Pixmap, PixmapPaint, Rect, Stroke, Transform,
};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_output, wl_shm, wl_surface};
use wayland_client::{Connection, QueueHandle};

const PILL_W: u32 = 460;
const PILL_H: u32 = 76;
const ACCENT: cosmic_text::Color = cosmic_text::Color::rgb(255, 102, 0);
const PRIMARY: cosmic_text::Color = cosmic_text::Color::rgb(225, 225, 225);
const BOTTOM_MARGIN: i32 = 48;
const TEXT_X: f32 = 52.0;
const TEXT_W: f32 = 330.0;

/// Second line of the pill.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OverlayText {
    line: String,
    error: bool,
}

impl OverlayText {
    pub fn status(line: &str) -> Self {
        Self {
            line: line.to_string(),
            error: false,
        }
    }

    /// The last words heard, which are the ones still changing.
    pub fn preview(text: &str) -> Self {
        Self {
            line: tail(text, 46),
            error: false,
        }
    }

    pub fn error(message: &str) -> Self {
        Self {
            line: message.to_string(),
            error: true,
        }
    }
}

fn tail(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let kept: String = text.chars().skip(count - max_chars).collect();
    // Start at a word boundary.
    let start = kept.find(' ').map_or(0, |i| i + 1);
    format!("…{}", &kept[start..])
}

pub struct DictationOverlay {
    stop: Arc<AtomicBool>,
    text: Arc<Mutex<OverlayText>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl DictationOverlay {
    pub fn show() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let text = Arc::new(Mutex::new(OverlayText::default()));
        let (stop_t, text_t) = (Arc::clone(&stop), Arc::clone(&text));
        let thread = thread::Builder::new()
            .name("ut-dictation-overlay".to_string())
            .spawn(move || {
                if let Err(e) = run_overlay_loop(&stop_t, text_t) {
                    tracing::debug!("Overlay dettatura non disponibile: {e}");
                }
            })
            .ok();
        Self { stop, text, thread }
    }

    pub fn set_text(&self, text: OverlayText) {
        if let Ok(mut current) = self.text.lock() {
            *current = text;
        }
    }

    pub fn is_error(&self) -> bool {
        self.text.lock().is_ok_and(|t| t.error)
    }
}

impl Drop for DictationOverlay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

struct OverlayState {
    registry_state: RegistryState,
    output_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    layer: LayerSurface,
    configured: bool,
    closed: bool,
    started_at: Instant,
    text: Arc<Mutex<OverlayText>>,
    renderer: TextRenderer,
}

impl CompositorHandler for OverlayState {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.draw(qh);
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for OverlayState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for OverlayState {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.closed = true;
    }

    fn configure(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &LayerSurface,
        _configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        self.configured = true;
        self.draw(qh);
    }
}

impl ShmHandler for OverlayState {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for OverlayState {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState];
}

delegate_compositor!(OverlayState);
delegate_output!(OverlayState);
delegate_shm!(OverlayState);
delegate_layer!(OverlayState);
delegate_registry!(OverlayState);

impl OverlayState {
    fn draw(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured || self.closed {
            return;
        }
        let stride = PILL_W as i32 * 4;
        let Ok((buffer, canvas)) = self.pool.create_buffer(
            PILL_W as i32,
            PILL_H as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) else {
            return;
        };

        let elapsed = self.started_at.elapsed().as_secs_f32();
        if let Some(mut pixmap) = Pixmap::new(PILL_W, PILL_H) {
            let text = self.text.lock().map(|t| t.clone()).unwrap_or_default();
            render_pill(&mut pixmap, elapsed, text.error);
            self.renderer.draw(&mut pixmap, &text);
            // Convert RGBA premultiplied to Wayland ARGB8888 (little-endian BGRA bytes)
            let src = pixmap.data();
            for (dst_px, src_px) in canvas
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<4>().0)
            {
                dst_px[0] = src_px[2]; // B
                dst_px[1] = src_px[1]; // G
                dst_px[2] = src_px[0]; // R
                dst_px[3] = src_px[3]; // A
            }
        }

        let surf = self.layer.wl_surface();
        surf.damage_buffer(0, 0, PILL_W as i32, PILL_H as i32);
        surf.frame(qh, surf.clone());
        let _ = buffer.attach_to(surf);
        surf.commit();
    }
}

/// Draws the two lines of the pill. The layer is rendered again only when the text changes.
struct TextRenderer {
    fonts: FontSystem,
    glyphs: SwashCache,
    drawn: Option<(OverlayText, Pixmap)>,
}

impl TextRenderer {
    fn new() -> Self {
        Self {
            fonts: FontSystem::new(),
            glyphs: SwashCache::new(),
            drawn: None,
        }
    }

    fn draw(&mut self, pixmap: &mut Pixmap, text: &OverlayText) {
        if self.drawn.as_ref().is_none_or(|(t, _)| t != text) {
            let Some(mut layer) = Pixmap::new(PILL_W, PILL_H) else {
                return;
            };
            self.line(&mut layer, "Dettatura", 13.0, 18.0, Weight::BOLD, ACCENT);
            self.line(&mut layer, &text.line, 12.0, 38.0, Weight::NORMAL, PRIMARY);
            self.drawn = Some((text.clone(), layer));
        }
        if let Some((_, layer)) = &self.drawn {
            pixmap.draw_pixmap(
                0,
                0,
                layer.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
        }
    }

    fn line(
        &mut self,
        layer: &mut Pixmap,
        content: &str,
        size: f32,
        top: f32,
        weight: Weight,
        color: cosmic_text::Color,
    ) {
        let mut buffer = Buffer::new(&mut self.fonts, Metrics::new(size, size * 1.4));
        buffer.set_wrap(&mut self.fonts, Wrap::None);
        buffer.set_size(&mut self.fonts, Some(TEXT_W), Some(size * 1.4));
        let attrs = Attrs::new().family(Family::SansSerif).weight(weight);
        buffer.set_text(&mut self.fonts, content, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.fonts, false);
        buffer.draw(&mut self.fonts, &mut self.glyphs, color, |x, y, w, h, c| {
            let (x, y) = (x as f32 + TEXT_X, y as f32 + top);
            if c.a() == 0 || x + w as f32 > TEXT_X + TEXT_W {
                return;
            }
            let mut paint = Paint::default();
            paint.set_color(Color::from_rgba8(c.r(), c.g(), c.b(), c.a()));
            if let Some(rect) = Rect::from_xywh(x, y, w as f32, h as f32) {
                layer.fill_rect(rect, &paint, Transform::identity(), None);
            }
        });
    }
}

/// Dark rounded pill with the listening dot and, unless it shows an error, animated bars.
fn render_pill(pixmap: &mut Pixmap, elapsed_s: f32, error: bool) {
    let margin = 10.0f32;
    let x = margin;
    let y = margin;
    let w = PILL_W as f32 - margin * 2.0;
    let h = PILL_H as f32 - margin * 2.0;
    let r = 16.0f32;

    if let Some(path) = rounded_rect_path(x, y, w, h, r) {
        let mut bg = Paint::default();
        bg.set_color(Color::from_rgba8(20, 20, 20, 245));
        bg.anti_alias = true;
        pixmap.fill_path(&path, &bg, FillRule::Winding, Transform::identity(), None);

        let mut border = Paint::default();
        border.set_color(Color::from_rgba8(255, 102, 0, 255));
        border.anti_alias = true;
        let stroke = Stroke {
            width: 1.5,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &border, &stroke, Transform::identity(), None);
    }

    // Orange listening indicator dot (x=28, cy=38, radius=5)
    let mut accent = Paint::default();
    accent.set_color(Color::from_rgba8(255, 102, 0, 255));
    accent.anti_alias = true;
    if let Some(dot) = PathBuilder::from_circle(33.0, PILL_H as f32 * 0.5, 5.0) {
        pixmap.fill_path(
            &dot,
            &accent,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    if error {
        return;
    }
    for i in 0..5usize {
        let phase = elapsed_s * (3.8 + i as f32 * 0.45) + i as f32 * 0.9;
        let bar_h = 7.0 + ((phase.sin() * 0.5 + 0.5) * 15.0);
        let bx = 396.0 + (i as f32) * 7.0;
        let by = (PILL_H as f32 - bar_h) * 0.5;
        if let Some(rect) = Rect::from_xywh(bx, by, 3.0, bar_h) {
            pixmap.fill_rect(rect, &accent, Transform::identity(), None);
        }
    }
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w * 0.5).min(h * 0.5);
    let k = r * 0.552_284_8;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

fn run_overlay_loop(stop: &AtomicBool, text: Arc<Mutex<OverlayText>>) -> Result<(), String> {
    let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
    let (globals, mut event_queue) = registry_queue_init(&conn).map_err(|e| e.to_string())?;
    let qh = event_queue.handle();

    let compositor = CompositorState::bind(&globals, &qh).map_err(|e| e.to_string())?;
    let layer_shell = LayerShell::bind(&globals, &qh).map_err(|e| e.to_string())?;
    let shm = Shm::bind(&globals, &qh).map_err(|e| e.to_string())?;

    let surface = compositor.create_surface(&qh);
    // Empty input region -> 100% click-through on Wayland!
    if let Ok(empty_region) = Region::new(&compositor) {
        surface.set_input_region(Some(empty_region.wl_region()));
    }

    let layer = layer_shell.create_layer_surface(
        &qh,
        surface,
        Layer::Overlay,
        Some("ultratranscribr-dictation"),
        None,
    );
    layer.set_anchor(Anchor::BOTTOM);
    layer.set_margin(0, 0, BOTTOM_MARGIN, 0);
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer.set_size(PILL_W, PILL_H);
    layer.commit();

    let pool =
        SlotPool::new((PILL_W * PILL_H * 4 * 2) as usize, &shm).map_err(|e| e.to_string())?;
    let mut state = OverlayState {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        shm,
        pool,
        layer,
        configured: false,
        closed: false,
        started_at: Instant::now(),
        text,
        renderer: TextRenderer::new(),
    };

    while !stop.load(Ordering::Relaxed) && !state.closed {
        let _ = event_queue.dispatch_pending(&mut state);
        let _ = conn.flush();
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        thread::sleep(Duration::from_millis(33));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_keeps_the_last_words() {
        assert_eq!(tail("breve", 10), "breve");
        assert_eq!(tail("una frase piuttosto lunga", 12), "…lunga");
        assert_eq!(tail("parolalunghissima", 5), "…ssima");
    }

    #[test]
    fn the_pill_draws_text_inside_its_bounds() {
        let mut pixmap = Pixmap::new(PILL_W, PILL_H).unwrap();
        TextRenderer::new().draw(&mut pixmap, &OverlayText::status(&"W".repeat(200)));
        let lit = |x: u32| (0..PILL_H).any(|y| pixmap.pixel(x, y).unwrap().alpha() > 0);
        assert!((TEXT_X as u32..PILL_W).any(lit));
        assert!(!((TEXT_X + TEXT_W) as u32 + 1..PILL_W).any(lit));
    }
}
