//! Native Linux PulseAudio/PipeWire enumeration, isolated stream routing,
//! direct PCM capture (zero PortAudio, zero PULSE_SOURCE env races, zero pactl forks!),
//! FFmpeg media normalization, and Symphonia + PulseAudio audio playback for ReviewEditor.

use std::collections::HashMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use libpulse_binding::callbacks::ListResult;
use libpulse_binding::context::{Context, FlagSet as ContextFlagSet, State as ContextState};
use libpulse_binding::mainloop::standard::{IterateResult, Mainloop};
use libpulse_binding::sample::{Format, Spec};
use libpulse_binding::stream::Direction;
use libpulse_simple_binding::Simple;
use serde_json::{Value, json};
use suite_platform::atomic_write_bytes;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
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

    let unloaded = with_pulse_context(|ml, ctx| {
        let mut intro = ctx.introspect();
        let inv_default = Arc::new(Mutex::new(String::new()));
        {
            let d = Arc::clone(&inv_default);
            let op = intro.get_server_info(move |info| {
                if let Some(s) = &info.default_sink_name {
                    *d.lock().unwrap() = s.to_string();
                }
            });
            drive_op(ml, op);
        }
        let default_sink = inv_default.lock().unwrap().clone();

        // Restore any sink-inputs still pointing at stale virtual sinks
        for route in &saved_routes {
            if let Some(orig_map) = route.get("original_sinks").and_then(Value::as_object) {
                for (raw_id, target_val) in orig_map {
                    if let Ok(stream_id) = raw_id.parse::<u32>() {
                        let target = target_val
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&default_sink);
                        if !target.is_empty() {
                            let op = intro.move_sink_input_by_name(stream_id, target, None);
                            drive_op(ml, op);
                        }
                    }
                }
            }
        }

        // Unload every module-null-sink whose args reference `ultratranscribr_capture_`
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
    })
    .unwrap_or(0);

    let _ = fs::remove_file(state_path);
    unloaded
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
            let op_move = intro.move_sink_input_by_name(selected.id, &sink_name, None);
            drive_op(ml, op_move);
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
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.watcher.take() {
            let _ = h.join();
        }
        let origs = self
            .original_sinks
            .lock()
            .map(|m| m.clone())
            .unwrap_or_default();
        let _ = with_pulse_context(|ml, ctx| {
            let mut intro = ctx.introspect();
            for (sid, target) in origs {
                if !target.is_empty() {
                    let op = intro.move_sink_input_by_name(sid, &target, None);
                    drive_op(ml, op);
                }
            }
            let op = intro.unload_module(self.module_id, |_| {});
            drive_op(ml, op);
            Ok(())
        });
        let _ = fs::remove_file(&self.state_path);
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
    let payload = json!({
        "routes": [{
            "module_id": module_id,
            "sink_name": sink_name,
            "monitor_name": monitor_name,
            "selected_stream_id": selected_id,
            "active_stream_id": selected_id,
            "original_sinks": orig_map,
        }]
    });
    if let Ok(bytes) = serde_json::to_vec_pretty(&payload) {
        let _ = atomic_write_bytes(state_path, &bytes, 0o600);
    }
}

/// Captures mono `f32` PCM directly from a named PulseAudio/PipeWire source
/// (or default source when `source_name` is `None`), resampling to `target_sr`.
pub struct PulseCaptureHandle {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl PulseCaptureHandle {
    pub fn spawn(
        source_name: Option<String>,
        capture_sr: u32,
        target_sr: u32,
        mut on_samples: impl FnMut(Vec<f32>) + Send + 'static,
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
                let simple = match Simple::new(
                    None,
                    "UltraTranscribr",
                    Direction::Record,
                    source_name.as_deref(),
                    "AudioCapture",
                    &spec,
                    None,
                    None,
                ) {
                    Ok(s) => s,
                    Err(e) => {
                        tracing::error!("Apertura cattura PulseAudio fallita: {e:?}");
                        return;
                    }
                };
                let mut resampler = StreamingLinearResampler::new(capture_sr, target_sr).ok();
                // ~64 ms blocks
                let block_samples = ((capture_sr as usize) / 16).max(256);
                let mut byte_buf = vec![0u8; block_samples * 4];
                while !stop_t.load(Ordering::Relaxed) {
                    if simple.read(&mut byte_buf).is_err() {
                        break;
                    }
                    let (chunks, _) = byte_buf.as_chunks::<4>();
                    let raw: Vec<f32> = chunks.iter().map(|&b| f32::from_le_bytes(b)).collect();
                    let samples = if let Some(ref mut r) = resampler {
                        r.process(&raw, false)
                    } else {
                        raw
                    };
                    if !samples.is_empty() {
                        on_samples(samples);
                    }
                }
                if let Some(ref mut r) = resampler {
                    let tail = r.flush();
                    if !tail.is_empty() {
                        on_samples(tail);
                    }
                }
            })
            .map_err(|e| format!("Spawn cattura audio fallito: {e}"))?;

        Ok(Self {
            stop,
            handle: Some(handle),
        })
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for PulseCaptureHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Normalizes any audio/video media file to canonical 16 kHz mono FLAC via `ffmpeg` (§5.7 #4).
pub fn normalize_media_to_flac(input: &Path, output: &Path) -> Result<PathBuf, String> {
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = output.with_extension("flac.tmp");
    let status = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-y",
            "-i",
            &input.to_string_lossy(),
            "-vn",
            "-af",
            "aresample=async=1:first_pts=0",
            "-ar",
            &ProcessDefaults::SAMPLE_RATE.to_string(),
            "-ac",
            "1",
            "-c:a",
            "flac",
            &tmp.to_string_lossy(),
        ])
        .status()
        .map_err(|e| format!("ffmpeg non disponibile: {e}"))?;
    if !status.success() {
        let _ = fs::remove_file(&tmp);
        return Err(format!("ffmpeg normalizzazione FLAC fallita ({status})"));
    }
    fs::rename(&tmp, output).map_err(|e| e.to_string())?;
    Ok(output.to_path_buf())
}

/// Decodes any audio/video file to 16 kHz mono PCM16 LE bytes via `ffmpeg` for chunked Whisper.
pub fn decode_media_to_pcm16_16k(input: &Path) -> Result<Vec<u8>, String> {
    let out = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-i",
            &input.to_string_lossy(),
            "-vn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-f",
            "s16le",
            "-acodec",
            "pcm_s16le",
            "pipe:1",
        ])
        .output()
        .map_err(|e| format!("ffmpeg non disponibile: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("Decodifica audio fallita: {stderr}"));
    }
    Ok(out.stdout)
}

/// Lightweight native audio player for ReviewEditor (Symphonia + libpulse-simple, zero QtMultimedia!).
pub struct NativeAudioPlayer {
    playing: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    position_ms: Arc<AtomicU64>,
    duration_ms: Arc<AtomicU64>,
    seek_target_ms: Arc<Mutex<Option<u64>>>,
    source_path: Mutex<Option<PathBuf>>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}

impl Default for NativeAudioPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeAudioPlayer {
    pub fn new() -> Self {
        Self {
            playing: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
            position_ms: Arc::new(AtomicU64::new(0)),
            duration_ms: Arc::new(AtomicU64::new(0)),
            seek_target_ms: Arc::new(Mutex::new(None)),
            source_path: Mutex::new(None),
            worker: Mutex::new(None),
        }
    }

    pub fn load(&self, path: Option<PathBuf>) {
        self.stop_worker();
        self.position_ms.store(0, Ordering::Relaxed);
        self.duration_ms.store(0, Ordering::Relaxed);
        self.playing.store(false, Ordering::Relaxed);
        if let Some(ref p) = path
            && let Ok(dur) = probe_duration_ms(p)
        {
            self.duration_ms.store(dur, Ordering::Relaxed);
        }
        if let Ok(mut sp) = self.source_path.lock() {
            *sp = path;
        }
    }

    pub fn play(&self) {
        if self.playing.load(Ordering::Relaxed) {
            return;
        }
        let path = match self.source_path.lock().ok().and_then(|g| g.clone()) {
            Some(p) if p.is_file() => p,
            _ => return,
        };
        let has_worker = self
            .worker
            .lock()
            .ok()
            .is_some_and(|g| g.as_ref().is_some_and(|h| !h.is_finished()));
        self.playing.store(true, Ordering::SeqCst);
        if has_worker {
            return;
        }

        self.stop.store(false, Ordering::SeqCst);
        let playing = Arc::clone(&self.playing);
        let stop = Arc::clone(&self.stop);
        let pos_ms = Arc::clone(&self.position_ms);
        let dur_ms = Arc::clone(&self.duration_ms);
        let seek_req = Arc::clone(&self.seek_target_ms);

        let handle = thread::Builder::new()
            .name("ut-audio-player".to_string())
            .spawn(move || {
                let Ok((samples, sr)) = decode_file_to_f32_mono(&path) else {
                    playing.store(false, Ordering::SeqCst);
                    return;
                };
                if samples.is_empty() || sr == 0 {
                    playing.store(false, Ordering::SeqCst);
                    return;
                }
                let total_ms = (samples.len() as u64 * 1000) / sr as u64;
                dur_ms.store(total_ms, Ordering::Relaxed);

                let spec = Spec {
                    format: Format::F32le,
                    channels: 1,
                    rate: sr,
                };
                let Ok(simple) = Simple::new(
                    None,
                    "UltraTranscribr",
                    Direction::Playback,
                    None,
                    "ReviewPlayback",
                    &spec,
                    None,
                    None,
                ) else {
                    playing.store(false, Ordering::SeqCst);
                    return;
                };

                let mut cursor = ((pos_ms.load(Ordering::Relaxed) as usize * sr as usize) / 1000)
                    .min(samples.len());
                let chunk_len = ((sr as usize) / 20).max(256); // 50 ms
                let mut out_bytes = Vec::with_capacity(chunk_len * 4);

                while !stop.load(Ordering::Relaxed) {
                    if let Ok(mut s) = seek_req.lock()
                        && let Some(target_ms) = s.take()
                    {
                        cursor = ((target_ms as usize * sr as usize) / 1000).min(samples.len());
                        pos_ms.store(target_ms.min(total_ms), Ordering::Relaxed);
                    }
                    if !playing.load(Ordering::Relaxed) {
                        thread::sleep(Duration::from_millis(25));
                        continue;
                    }
                    if cursor >= samples.len() {
                        playing.store(false, Ordering::SeqCst);
                        pos_ms.store(total_ms, Ordering::Relaxed);
                        continue;
                    }
                    let end = (cursor + chunk_len).min(samples.len());
                    out_bytes.clear();
                    for &s in &samples[cursor..end] {
                        out_bytes.extend_from_slice(&s.to_le_bytes());
                    }
                    if simple.write(&out_bytes).is_err() {
                        break;
                    }
                    cursor = end;
                    pos_ms.store((cursor as u64 * 1000) / sr as u64, Ordering::Relaxed);
                }
            })
            .ok();

        if let Ok(mut w) = self.worker.lock() {
            *w = handle;
        }
    }

    pub fn pause(&self) {
        self.playing.store(false, Ordering::SeqCst);
    }

    pub fn toggle(&self) {
        if self.is_playing() {
            self.pause();
        } else {
            self.play();
        }
    }

    pub fn seek_seconds(&self, seconds: f64) {
        let ms = (seconds.max(0.0) * 1000.0).round() as u64;
        self.position_ms.store(ms, Ordering::Relaxed);
        if let Ok(mut s) = self.seek_target_ms.lock() {
            *s = Some(ms);
        }
    }

    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Relaxed)
    }

    pub fn position_seconds(&self) -> f64 {
        self.position_ms.load(Ordering::Relaxed) as f64 / 1000.0
    }

    pub fn duration_seconds(&self) -> f64 {
        self.duration_ms.load(Ordering::Relaxed) as f64 / 1000.0
    }

    pub fn stop_worker(&self) {
        self.playing.store(false, Ordering::SeqCst);
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(mut w) = self.worker.lock()
            && let Some(h) = w.take()
        {
            let _ = h.join();
        }
    }
}

impl Drop for NativeAudioPlayer {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

fn probe_duration_ms(path: &Path) -> Result<u64, String> {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("flac"))
        && let Ok(r) = claxon::FlacReader::open(path)
    {
        let info = r.streaminfo();
        if let Some(samples) = info.samples
            && info.sample_rate > 0
        {
            return Ok(samples * 1000 / info.sample_rate as u64);
        }
    }
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| e.to_string())?;
    let track = probed
        .format
        .default_track()
        .ok_or_else(|| "nessuna traccia audio".to_string())?;
    let sr = track.codec_params.sample_rate.unwrap_or(16_000) as u64;
    let frames = track.codec_params.n_frames.unwrap_or(0);
    Ok(frames * 1000 / sr.max(1))
}

fn decode_file_to_f32_mono(path: &Path) -> Result<(Vec<f32>, u32), String> {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("flac"))
        && let Ok(res) = crate::recorder::decode_flac_f32(path)
    {
        return Ok(res);
    }
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| e.to_string())?;
    let track = probed
        .format
        .default_track()
        .ok_or_else(|| "nessuna traccia audio".to_string())?;
    let track_id = track.id;
    let sr = track.codec_params.sample_rate.unwrap_or(48_000);
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    while let Ok(packet) = probed.format.next_packet() {
        if packet.track_id() != track_id {
            continue;
        }
        let Ok(decoded) = decoder.decode(&packet) else {
            continue;
        };
        let spec = *decoded.spec();
        let channels = spec.channels.count().max(1);
        let buf = sample_buf
            .get_or_insert_with(|| SampleBuffer::<f32>::new(decoded.capacity() as u64, spec));
        buf.copy_interleaved_ref(decoded);
        let samples = buf.samples();
        if channels == 1 {
            out.extend_from_slice(samples);
        } else {
            for frame in samples.chunks_exact(channels) {
                let sum: f32 = frame.iter().sum();
                out.push(sum / channels as f32);
            }
        }
    }
    Ok((out, sr))
}
