//! Native Linux PulseAudio/PipeWire enumeration, isolated stream routing and direct PCM capture.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use libpulse_binding::callbacks::ListResult;
use libpulse_binding::context::introspect::Introspector;
use libpulse_binding::context::{Context, FlagSet as ContextFlagSet, State as ContextState};
use libpulse_binding::def::BufferAttr;
use libpulse_binding::mainloop::standard::{IterateResult, Mainloop};
use libpulse_binding::sample::{Format, Spec};
use libpulse_binding::stream::Direction;
use libpulse_simple_binding::Simple;
use serde_json::{Map, Value, json};
use suite_platform::atomic_write_bytes;
use ut_core::audio_math::StreamingLinearResampler;
use ut_core::audio_routing::{
    PlaybackStream, ROUTE_PREFIX, ReplacementOutcome, find_replacement_stream,
};
use ut_core::constants::ProcessDefaults;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDeviceInfo {
    pub name: String,
    pub description: String,
    pub is_monitor: bool,
    pub sample_rate: u32,
}

#[derive(Debug, Clone, Default)]
pub struct AudioInventory {
    pub default_sink: String,
    pub default_source: String,
    pub monitors: Vec<AudioDeviceInfo>,
    pub microphones: Vec<AudioDeviceInfo>,
    pub streams: Vec<PlaybackStream>,
}

/// Runs a short-lived synchronous PulseAudio introspection session (no forks!).
fn with_pulse_context<T, F>(f: F) -> Result<T, String>
where
    F: FnOnce(&mut Mainloop, &mut Context) -> Result<T, String>,
{
    let mut mainloop = Mainloop::new()
        .ok_or_else(|| "Impossibile inizializzare PulseAudio mainloop".to_string())?;
    let mut context = Context::new(&mainloop, "UltraTranscribr")
        .ok_or_else(|| "Impossibile creare contesto PulseAudio".to_string())?;
    context
        .connect(None, ContextFlagSet::NOFLAGS, None)
        .map_err(|e| format!("Connessione PulseAudio fallita: {e:?}"))?;

    for _ in 0..200 {
        match mainloop.iterate(false) {
            IterateResult::Quit(_) | IterateResult::Err(_) => {
                return Err("Errore loop PulseAudio".to_string());
            }
            IterateResult::Success(_) => {}
        }
        match context.get_state() {
            ContextState::Ready => break,
            ContextState::Failed | ContextState::Terminated => {
                return Err("Contesto PulseAudio non disponibile".to_string());
            }
            _ => thread::sleep(Duration::from_millis(5)),
        }
    }
    if context.get_state() != ContextState::Ready {
        return Err("Timeout connessione PulseAudio".to_string());
    }
    let result = f(&mut mainloop, &mut context);
    context.disconnect();
    result
}

fn drive_op<T: ?Sized>(mainloop: &mut Mainloop, op: libpulse_binding::operation::Operation<T>) {
    for _ in 0..400 {
        if op.get_state() != libpulse_binding::operation::State::Running {
            break;
        }
        match mainloop.iterate(false) {
            IterateResult::Success(_) => {}
            _ => break,
        }
        thread::sleep(Duration::from_millis(2));
    }
}

/// Enumerates sinks, monitors, microphones, and playback sink-inputs natively via libpulse.
pub fn query_audio_inventory() -> Result<AudioInventory, String> {
    with_pulse_context(|ml, ctx| {
        let intro = ctx.introspect();

        let default_sink = Arc::new(Mutex::new(String::new()));
        let default_source = Arc::new(Mutex::new(String::new()));
        {
            let ds = Arc::clone(&default_sink);
            let dsrc = Arc::clone(&default_source);
            let op = intro.get_server_info(move |info| {
                if let Some(s) = &info.default_sink_name {
                    *ds.lock().unwrap() = s.to_string();
                }
                if let Some(s) = &info.default_source_name {
                    *dsrc.lock().unwrap() = s.to_string();
                }
            });
            drive_op(ml, op);
        }

        let sink_map = Arc::new(Mutex::new(HashMap::<u32, String>::new()));
        {
            let sm = Arc::clone(&sink_map);
            let op = intro.get_sink_info_list(move |res| {
                if let ListResult::Item(sink) = res
                    && let Some(name) = &sink.name
                {
                    sm.lock().unwrap().insert(sink.index, name.to_string());
                }
            });
            drive_op(ml, op);
        }

        let monitors = Arc::new(Mutex::new(Vec::<AudioDeviceInfo>::new()));
        let microphones = Arc::new(Mutex::new(Vec::<AudioDeviceInfo>::new()));
        {
            let mons = Arc::clone(&monitors);
            let mics = Arc::clone(&microphones);
            let op = intro.get_source_info_list(move |res| {
                if let ListResult::Item(src) = res
                    && let Some(name) = &src.name
                {
                    let name_s = name.to_string();
                    if name_s.starts_with(ROUTE_PREFIX) {
                        return;
                    }
                    let desc = src
                        .description
                        .as_ref()
                        .map(|d| d.to_string())
                        .unwrap_or_else(|| name_s.clone());
                    let is_monitor = src.monitor_of_sink.is_some() || name_s.ends_with(".monitor");
                    let info = AudioDeviceInfo {
                        name: name_s,
                        description: desc,
                        is_monitor,
                        sample_rate: src.sample_spec.rate.max(8000),
                    };
                    if is_monitor {
                        mons.lock().unwrap().push(info);
                    } else {
                        mics.lock().unwrap().push(info);
                    }
                }
            });
            drive_op(ml, op);
        }

        let streams = Arc::new(Mutex::new(Vec::<PlaybackStream>::new()));
        {
            let st = Arc::clone(&streams);
            let sm = Arc::clone(&sink_map);
            let op = intro.get_sink_input_info_list(move |res| {
                if let ListResult::Item(inp) = res {
                    let sink_name = sm
                        .lock()
                        .unwrap()
                        .get(&inp.sink)
                        .cloned()
                        .unwrap_or_else(|| inp.sink.to_string());
                    let prop = |k: &str| inp.proplist.get_str(k).unwrap_or_default();
                    let pid = prop("application.process.id").trim().parse::<u32>().ok();
                    st.lock().unwrap().push(PlaybackStream {
                        id: inp.index,
                        sink_index: inp.sink as i64,
                        sink_name,
                        application_name: prop("application.name"),
                        media_name: prop("media.name"),
                        process_id: pid,
                        process_binary: prop("application.process.binary"),
                        node_name: prop("node.name"),
                        corked: inp.corked,
                    });
                }
            });
            drive_op(ml, op);
        }

        let mut streams_vec = streams.lock().unwrap().clone();
        streams_vec.sort_by_key(|s| s.id);
        Ok(AudioInventory {
            default_sink: default_sink.lock().unwrap().clone(),
            default_source: default_source.lock().unwrap().clone(),
            monitors: monitors.lock().unwrap().clone(),
            microphones: microphones.lock().unwrap().clone(),
            streams: streams_vec,
        })
    })
}

/// Formats a complete PipeWire/PulseAudio diagnostic report for LogsPage.
pub fn run_audio_diagnostics() -> String {
    match query_audio_inventory() {
        Ok(inv) => {
            let mut lines = Vec::new();
            lines.push(format!("Output predefinito: {}", inv.default_sink));
            lines.push(format!("Ingresso predefinito: {}", inv.default_source));
            lines.push(String::new());
            lines.push(format!("Monitor ({}):", inv.monitors.len()));
            for m in &inv.monitors {
                lines.push(format!(
                    "  - {} ({}) [{} Hz]",
                    m.description, m.name, m.sample_rate
                ));
            }
            lines.push(String::new());
            lines.push(format!("Microfoni ({}):", inv.microphones.len()));
            for m in &inv.microphones {
                lines.push(format!(
                    "  - {} ({}) [{} Hz]",
                    m.description, m.name, m.sample_rate
                ));
            }
            lines.push(String::new());
            lines.push(format!("Stream applicazione ({}):", inv.streams.len()));
            for s in &inv.streams {
                lines.push(format!(
                    "  - #{}: {} [{}] -> {}",
                    s.id,
                    s.display_name(),
                    s.state(),
                    s.sink_name
                ));
            }
            lines.join("\n")
        }
        Err(e) => format!("Diagnostica audio non disponibile: {e}"),
    }
}

/// Cleans up stale `ultratranscribr_capture_*` null sinks from previous crashes (§5.7 #4).
pub fn cleanup_stale_routes(state_path: &Path) -> usize {
    let saved_routes: Vec<Value> = fs::read_to_string(state_path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("routes").and_then(Value::as_array).cloned())
        .unwrap_or_default();

    let cleaned = query_audio_inventory().and_then(|inventory| {
        let moves = stale_route_moves(&saved_routes, &inventory);
        with_pulse_context(|ml, ctx| {
            let mut intro = ctx.introspect();
            for (stream_id, target) in &moves {
                let op = intro.move_sink_input_by_name(*stream_id, target, None);
                drive_op(ml, op);
            }
            unload_stale_sinks(ml, &mut intro)
        })
    });
    match cleaned {
        Ok(count) => {
            let _ = fs::remove_file(state_path);
            count
        }
        // The state stays for the next start.
        Err(e) => {
            tracing::warn!("Pulizia delle sorgenti isolate non riuscita: {e}");
            0
        }
    }
}

/// Streams still on one of our sinks, with the output to give back. A saved id may meanwhile
/// belong to another application.
fn stale_route_moves(routes: &[Value], inventory: &AudioInventory) -> Vec<(u32, String)> {
    let mut moves = Vec::new();
    for route in routes {
        let sink = route.get("sink_name").and_then(Value::as_str);
        let originals = route.get("original_sinks").and_then(Value::as_object);
        for (raw_id, target) in originals.into_iter().flatten() {
            let Some(stream) = inventory
                .streams
                .iter()
                .find(|s| raw_id.parse() == Ok(s.id) && Some(s.sink_name.as_str()) == sink)
            else {
                continue;
            };
            let target = target
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(&inventory.default_sink);
            if !target.is_empty() {
                moves.push((stream.id, target.to_string()));
            }
        }
    }
    moves
}

/// Unloads every module-null-sink whose arguments name one of our routes.
fn unload_stale_sinks(ml: &mut Mainloop, intro: &mut Introspector) -> Result<usize, String> {
    let stale_modules = Arc::new(Mutex::new(Vec::<u32>::new()));
    {
        let sm = Arc::clone(&stale_modules);
        let op = intro.get_module_info_list(move |res| {
            if let ListResult::Item(m) = res {
                let name = m.name.as_deref().unwrap_or("");
                let args = m.argument.as_deref().unwrap_or("");
                if name == "module-null-sink" && args.contains(ROUTE_PREFIX) {
                    sm.lock().unwrap().push(m.index);
                }
            }
        });
        drive_op(ml, op);
    }

    let ids = stale_modules.lock().unwrap().clone();
    let mut count = 0usize;
    for id in ids {
        let op = intro.unload_module(id, |_| {});
        drive_op(ml, op);
        count += 1;
    }
    Ok(count)
}

/// Active isolated stream route lease (moves one app stream into a dedicated null-sink monitor).
pub struct StreamRouteLease {
    pub module_id: u32,
    pub sink_name: String,
    pub monitor_name: String,
    pub selected: PlaybackStream,
    state_path: PathBuf,
    original_sinks: Arc<Mutex<HashMap<u32, String>>>,
    stop_flag: Arc<AtomicBool>,
    watcher: Option<thread::JoinHandle<()>>,
}

impl StreamRouteLease {
    pub fn isolate(stream_id: u32, state_path: PathBuf) -> Result<Self, String> {
        let inv = query_audio_inventory()?;
        let selected = inv
            .streams
            .into_iter()
            .find(|s| s.id == stream_id)
            .ok_or_else(|| {
                format!(
                    "Stream audio #{stream_id} non più disponibile. Aggiorna l'elenco e riprova."
                )
            })?;

        let sink_name = format!(
            "{}{}_{}",
            ROUTE_PREFIX,
            std::process::id(),
            &Uuid::new_v4().simple().to_string()[..8]
        );
        let args = format!(
            "sink_name={sink_name} sink_properties=device.description=UltraTranscribr_Isolated"
        );
        let original_sink = if selected.sink_name.is_empty() {
            selected.sink_index.to_string()
        } else {
            selected.sink_name.clone()
        };

        let module_id = with_pulse_context(|ml, ctx| {
            let mut intro = ctx.introspect();
            let loaded = Arc::new(Mutex::new(None::<u32>));
            {
                let l = Arc::clone(&loaded);
                let op = intro.load_module("module-null-sink", &args, move |idx| {
                    *l.lock().unwrap() = Some(idx);
                });
                drive_op(ml, op);
            }
            let mid = loaded
                .lock()
                .unwrap()
                .ok_or_else(|| "load-module module-null-sink fallito".to_string())?;
            if mid == u32::MAX {
                return Err("load-module module-null-sink fallito".to_string());
            }
            let moved = Arc::new(AtomicBool::new(false));
            let m = Arc::clone(&moved);
            let op = intro.move_sink_input_by_name(
                selected.id,
                &sink_name,
                Some(Box::new(move |ok| m.store(ok, Ordering::SeqCst))),
            );
            drive_op(ml, op);
            if !moved.load(Ordering::SeqCst) {
                let op = intro.unload_module(mid, |_| {});
                drive_op(ml, op);
                return Err(format!(
                    "Impossibile isolare lo stream audio #{}. Aggiorna l'elenco e riprova.",
                    selected.id
                ));
            }
            Ok(mid)
        })?;

        let monitor_name = format!("{sink_name}.monitor");
        let original_sinks = Arc::new(Mutex::new(HashMap::from([(selected.id, original_sink)])));
        persist_route_state(
            &state_path,
            module_id,
            &sink_name,
            &monitor_name,
            selected.id,
            &original_sinks,
        );
        let (state_w, monitor_w) = (state_path.clone(), monitor_name.clone());

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_w = Arc::clone(&stop_flag);
        let sel_w = selected.clone();
        let sink_w = sink_name.clone();
        let orig_w = Arc::clone(&original_sinks);
        let watcher = thread::Builder::new()
            .name(format!("audio-route-watch-{}", selected.id))
            .spawn(move || {
                let mut active_id = sel_w.id;
                while !stop_w.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_secs(1));
                    if stop_w.load(Ordering::Relaxed) {
                        break;
                    }
                    let Ok(inv) = query_audio_inventory() else {
                        continue;
                    };
                    if let Some(cur) = inv.streams.iter().find(|s| s.id == active_id) {
                        if cur.sink_name != sink_w {
                            let _ = move_stream_to_sink(cur.id, &sink_w);
                        }
                        continue;
                    }
                    if let ReplacementOutcome::Matched(rep) =
                        find_replacement_stream(&sel_w, &sink_w, &inv.streams)
                        && move_stream_to_sink(rep.id, &sink_w).is_ok()
                    {
                        if let Ok(mut map) = orig_w.lock() {
                            map.insert(rep.id, rep.sink_name.clone());
                        }
                        active_id = rep.id;
                        persist_route_state(
                            &state_w, module_id, &sink_w, &monitor_w, active_id, &orig_w,
                        );
                    }
                }
            })
            .ok();

        Ok(Self {
            module_id,
            sink_name,
            monitor_name,
            selected,
            state_path,
            original_sinks,
            stop_flag,
            watcher,
        })
    }

    pub fn close(mut self) {
        self.cleanup();
    }

    fn cleanup(&mut self) {
        if self.stop_flag.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(h) = self.watcher.take() {
            let _ = h.join();
        }
        let origs = self
            .original_sinks
            .lock()
            .map(|m| m.clone())
            .unwrap_or_default();
        let originals: Map<String, Value> = origs
            .into_iter()
            .map(|(id, sink)| (id.to_string(), Value::String(sink)))
            .collect();
        let route = json!({"sink_name": self.sink_name, "original_sinks": originals});
        let moves = query_audio_inventory()
            .map(|inventory| stale_route_moves(&[route], &inventory))
            .unwrap_or_default();
        let _ = with_pulse_context(|ml, ctx| {
            let mut intro = ctx.introspect();
            for (stream_id, target) in moves {
                let op = intro.move_sink_input_by_name(stream_id, &target, None);
                drive_op(ml, op);
            }
            let op = intro.unload_module(self.module_id, |_| {});
            drive_op(ml, op);
            Ok(())
        });
        update_route_state(&self.state_path, &self.sink_name, None);
    }
}

impl Drop for StreamRouteLease {
    fn drop(&mut self) {
        self.cleanup();
    }
}

fn move_stream_to_sink(stream_id: u32, sink_name: &str) -> Result<(), String> {
    with_pulse_context(|ml, ctx| {
        let mut intro = ctx.introspect();
        let op = intro.move_sink_input_by_name(stream_id, sink_name, None);
        drive_op(ml, op);
        Ok(())
    })
}

fn persist_route_state(
    state_path: &Path,
    module_id: u32,
    sink_name: &str,
    monitor_name: &str,
    selected_id: u32,
    original_sinks: &Arc<Mutex<HashMap<u32, String>>>,
) {
    let orig_map: serde_json::Map<String, Value> = original_sinks
        .lock()
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.to_string(), Value::String(v.clone())))
                .collect()
        })
        .unwrap_or_default();
    let route = json!({
        "module_id": module_id,
        "sink_name": sink_name,
        "monitor_name": monitor_name,
        "selected_stream_id": selected_id,
        "active_stream_id": selected_id,
        "original_sinks": orig_map,
    });
    update_route_state(state_path, sink_name, Some(route));
}

static ROUTE_STATE_LOCK: Mutex<()> = Mutex::new(());

/// Replaces (or removes) only the route owned by `sink_name`, keeping the other active leases.
fn update_route_state(state_path: &Path, sink_name: &str, route: Option<Value>) {
    let _guard = ROUTE_STATE_LOCK.lock();
    let mut routes: Vec<Value> = fs::read_to_string(state_path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("routes").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    routes.retain(|r| r.get("sink_name").and_then(Value::as_str) != Some(sink_name));
    routes.extend(route);
    if routes.is_empty() {
        let _ = fs::remove_file(state_path);
    } else if let Ok(bytes) = serde_json::to_vec_pretty(&json!({ "routes": routes })) {
        let _ = atomic_write_bytes(state_path, &bytes, 0o600);
    }
}

/// Resolves a capture selection to a PulseAudio source name, honouring the advanced settings:
/// `forced` (`sink_name`) wins over discovery, `keyword` filters automatic microphone choice.
pub fn resolve_source(
    inventory: &AudioInventory,
    source: &str,
    selected: &str,
    forced: Option<&str>,
    keyword: &str,
) -> Result<Option<String>, String> {
    if !selected.trim().is_empty() {
        return Ok(Some(selected.trim().to_string()));
    }
    let forced = forced.map(str::trim).filter(|s| !s.is_empty());
    if source == "system" {
        if let Some(name) = forced.filter(|n| n.ends_with(".monitor")) {
            return Ok(Some(name.to_string()));
        }
        if inventory.default_sink.is_empty() {
            return Err(
                "Impossibile trovare l'audio di sistema: verifica che PipeWire abbia un'uscita predefinita o scegli un monitor."
                    .to_string(),
            );
        }
        return Ok(Some(format!("{}.monitor", inventory.default_sink)));
    }
    if let Some(name) = forced.filter(|n| !n.ends_with(".monitor")) {
        return Ok(Some(name.to_string()));
    }
    let needle = keyword.trim().to_lowercase();
    if !needle.is_empty()
        && let Some(mic) = inventory.microphones.iter().find(|m| {
            m.name.to_lowercase().contains(&needle)
                || m.description.to_lowercase().contains(&needle)
        })
    {
        return Ok(Some(mic.name.clone()));
    }
    Ok(None)
}

/// Measures the time lost between a dropped stream and its successor.
#[derive(Default)]
struct CaptureClock {
    last: Option<Instant>,
    interrupted: bool,
}

impl CaptureClock {
    fn block_received(&mut self, now: Instant, block: Duration) -> Duration {
        let resumed = std::mem::take(&mut self.interrupted);
        match self.last.replace(now) {
            Some(last) if resumed => (now - last).saturating_sub(block),
            _ => Duration::ZERO,
        }
    }
}

/// Captures mono `f32` PCM directly from a named PulseAudio/PipeWire source (default source when
/// `None`), resampling to `target_sr`. A dropped stream is reopened a bounded number of times;
/// `on_fatal` fires only when every attempt failed.
pub struct PulseCaptureHandle {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl PulseCaptureHandle {
    pub fn spawn(
        source_name: Option<String>,
        capture_sr: u32,
        target_sr: u32,
        mut on_samples: impl FnMut(&[f32]) + Send + 'static,
        on_fatal: impl FnOnce(String) + Send + 'static,
    ) -> Result<Self, String> {
        let spec = Spec {
            format: Format::F32le,
            channels: 1,
            rate: capture_sr,
        };
        if !spec.is_valid() {
            return Err("Specifica audio non valida".to_string());
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("ut-pulse-capture".to_string())
            .spawn(move || {
                // ~64 ms blocks; an explicit fragment keeps the server from delivering 2 s bursts.
                let block_samples = ((capture_sr as usize) / 16).max(256);
                let mut byte_buf = vec![0u8; block_samples * 4];
                let attr = BufferAttr {
                    maxlength: u32::MAX,
                    tlength: u32::MAX,
                    prebuf: u32::MAX,
                    minreq: u32::MAX,
                    fragsize: byte_buf.len() as u32,
                };
                let mut attempt = 0usize;
                let mut clock = CaptureClock::default();
                while !stop_t.load(Ordering::Relaxed) {
                    let opened = Instant::now();
                    let mut live = false;
                    let error = match Simple::new(
                        None,
                        "UltraTranscribr",
                        Direction::Record,
                        source_name.as_deref(),
                        "AudioCapture",
                        &spec,
                        None,
                        Some(&attr),
                    ) {
                        Err(e) => format!("apertura cattura fallita: {e}"),
                        Ok(simple) => {
                            live = true;
                            let Ok(mut resampler) =
                                StreamingLinearResampler::new(capture_sr, target_sr)
                            else {
                                on_fatal("Frequenza di cattura non valida".to_string());
                                return;
                            };
                            let mut failure = None;
                            while !stop_t.load(Ordering::Relaxed) {
                                if let Err(e) = simple.read(&mut byte_buf) {
                                    failure = Some(format!("lettura audio interrotta: {e}"));
                                    break;
                                }
                                let lost = clock.block_received(
                                    Instant::now(),
                                    Duration::from_secs_f64(
                                        block_samples as f64 / capture_sr as f64,
                                    ),
                                );
                                // Silence for the lost time keeps the tracks of a meeting in step.
                                let mut missing = (lost.as_secs_f64() * target_sr as f64) as usize;
                                while missing > 0 {
                                    let n = missing.min(target_sr as usize);
                                    on_samples(&vec![0.0; n]);
                                    missing -= n;
                                }
                                let (chunks, _) = byte_buf.as_chunks::<4>();
                                let raw: Vec<f32> =
                                    chunks.iter().map(|&b| f32::from_le_bytes(b)).collect();
                                let samples = resampler.process(&raw, false);
                                if !samples.is_empty() {
                                    on_samples(&samples);
                                }
                            }
                            let tail = resampler.flush();
                            if !tail.is_empty() {
                                on_samples(&tail);
                            }
                            clock.interrupted = true;
                            match failure {
                                Some(e) => e,
                                None => return,
                            }
                        }
                    };
                    if live && opened.elapsed() >= Duration::from_secs(10) {
                        attempt = 0;
                    }
                    attempt += 1;
                    tracing::warn!(
                        "Errore stream audio ({attempt}/{}): {error}",
                        ProcessDefaults::MAX_RECONNECT_ATTEMPTS
                    );
                    if attempt >= ProcessDefaults::MAX_RECONNECT_ATTEMPTS {
                        on_fatal(format!(
                            "Cattura audio terminata dopo {attempt} tentativi: {error}"
                        ));
                        return;
                    }
                    let resume = Instant::now()
                        + Duration::from_secs_f64(ProcessDefaults::RECONNECT_DELAY_S);
                    while Instant::now() < resume && !stop_t.load(Ordering::Relaxed) {
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            })
            .map_err(|e| format!("Spawn cattura audio fallito: {e}"))?;

        Ok(Self {
            stop,
            handle: Some(handle),
        })
    }

    /// Stops and joins the capture thread; a read stuck on a vanished source is detached.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !h.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            if h.is_finished() {
                let _ = h.join();
            } else {
                tracing::warn!("Thread di cattura audio ancora bloccato dopo l'arresto");
            }
        }
    }
}

impl Drop for PulseCaptureHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_streams_still_on_our_sink_are_given_back() {
        let stream = |id, sink: &str| PlaybackStream {
            id,
            sink_index: 0,
            sink_name: sink.to_string(),
            application_name: String::new(),
            media_name: String::new(),
            process_id: None,
            process_binary: String::new(),
            node_name: String::new(),
            corked: false,
        };
        let inventory = AudioInventory {
            default_sink: "cuffie".into(),
            streams: vec![
                stream(57, "cuffie"),
                stream(58, "route"),
                stream(59, "route"),
            ],
            ..Default::default()
        };
        let routes = [serde_json::json!({
            "sink_name": "route",
            "original_sinks": {"57": "hdmi", "58": "hdmi", "59": "", "60": "hdmi"},
        })];
        assert_eq!(
            stale_route_moves(&routes, &inventory),
            [(58, "hdmi".to_string()), (59, "cuffie".to_string())]
        );
    }

    #[test]
    fn the_time_lost_in_a_reconnection_is_measured() {
        let (start, block) = (Instant::now(), Duration::from_millis(64));
        let at = |ms| start + Duration::from_millis(ms);
        let mut clock = CaptureClock::default();
        assert!(clock.block_received(at(64), block).is_zero());
        assert!(
            clock.block_received(at(5000), block).is_zero(),
            "a late read loses nothing"
        );
        clock.interrupted = true;
        assert_eq!(
            clock.block_received(at(11_064), block),
            Duration::from_secs(6)
        );
        assert!(clock.block_received(at(11_128), block).is_zero());
        let mut failed_first = CaptureClock {
            last: None,
            interrupted: true,
        };
        assert!(failed_first.block_received(at(0), block).is_zero());
    }

    #[test]
    fn route_state_keeps_other_leases() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("routes.json");
        let origs = Arc::new(Mutex::new(HashMap::from([(1u32, "sink".to_string())])));
        persist_route_state(&path, 1, "a", "a.monitor", 1, &origs);
        persist_route_state(&path, 2, "b", "b.monitor", 2, &origs);
        update_route_state(&path, "a", None);
        let raw: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let routes = raw["routes"].as_array().unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0]["sink_name"], "b");
        update_route_state(&path, "b", None);
        assert!(!path.exists());
    }

    #[test]
    fn source_resolution_honours_selection_forced_device_and_keyword() {
        let inv = AudioInventory {
            default_sink: "out".into(),
            microphones: vec![AudioDeviceInfo {
                name: "mic.usb".into(),
                description: "Yeti".into(),
                is_monitor: false,
                sample_rate: 48_000,
            }],
            ..Default::default()
        };
        let ok = |s: &str, sel: &str, f: Option<&str>, k: &str| {
            resolve_source(&inv, s, sel, f, k).unwrap()
        };
        assert_eq!(ok("system", "", None, ""), Some("out.monitor".into()));
        assert_eq!(
            ok("system", "x.monitor", None, ""),
            Some("x.monitor".into())
        );
        assert_eq!(ok("microphone", "", None, "yeti"), Some("mic.usb".into()));
        assert_eq!(
            ok("microphone", "", Some("forced"), "yeti"),
            Some("forced".into())
        );
        assert_eq!(ok("microphone", "", None, ""), None);
        assert!(resolve_source(&AudioInventory::default(), "system", "", None, "").is_err());
    }
}
