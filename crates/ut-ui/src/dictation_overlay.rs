//! Native Wayland `zwlr_layer_shell_v1` DictationOverlay pill (`460×76`)
//! using `smithay-client-toolkit` + `tiny-skia`.
//!
//! Genuinely non-focus-stealing (`KeyboardInteractivity::None`) and click-through
//! (empty `wl_region` input region). Spawned ONLY while dictation is active and
//! torn down on release -> 0 bytes RAM at rest!

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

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
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_output, wl_shm, wl_surface};
use wayland_client::{Connection, QueueHandle};

const PILL_W: u32 = 460;
const PILL_H: u32 = 76;

pub struct DictationOverlayHandle {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl DictationOverlayHandle {
    pub fn show() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("ut-dictation-overlay".to_string())
            .spawn(move || {
                if let Err(e) = run_overlay_loop(stop_t) {
                    tracing::debug!("DictationOverlay SCTK non disponibile: {e}");
                }
            })
            .ok();
        Self { stop, thread }
    }

    pub fn hide(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for DictationOverlayHandle {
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
            render_dictation_pill(&mut pixmap, elapsed);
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

/// Renders the exact `DictationOverlay.qml` Dark Neumorphism pill:
/// `#141414` rounded rect (radius 16) with `#ff6600` 1px border, orange indicator dot,
/// and 5 animated vertical accent bars.
fn render_dictation_pill(pixmap: &mut Pixmap, elapsed_s: f32) {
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

    // 5 animated accent equalizer bars on the right side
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

fn run_overlay_loop(stop: Arc<AtomicBool>) -> Result<(), String> {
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
    layer.set_anchor(Anchor::TOP);
    layer.set_margin(28, 0, 0, 0);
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
