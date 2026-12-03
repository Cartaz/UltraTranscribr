//! Streaming review player: FFmpeg decodes (and time-stretches) into a PulseAudio stream, so
//! memory does not depend on the recording length and every container FFmpeg reads is playable.

use std::io::{BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use libpulse_binding::def::BufferAttr;
use libpulse_binding::sample::{Format, Spec};
use libpulse_binding::stream::Direction;
use libpulse_simple_binding::Simple;

use crate::media::probe_duration_s;

const RATE: u32 = 48_000;
const BLOCK_FRAMES: usize = 2_400; // 50 ms
const CLOSE_AFTER: Duration = Duration::from_millis(400);

#[derive(Default)]
struct Shared {
    playing: AtomicBool,
    stop: AtomicBool,
    muted: AtomicBool,
    position_ms: AtomicU64,
    duration_ms: AtomicU64,
    volume_pct: AtomicU32,
    speed_pct: AtomicU32,
    /// Pending position (ms) for which the decoder must be restarted.
    restart: Mutex<Option<u64>>,
}

pub struct NativeAudioPlayer {
    shared: Arc<Shared>,
    source: Mutex<Option<PathBuf>>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}

impl Default for NativeAudioPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeAudioPlayer {
    pub fn new() -> Self {
        let shared = Shared::default();
        shared.volume_pct.store(100, Ordering::Relaxed);
        shared.speed_pct.store(100, Ordering::Relaxed);
        Self {
            shared: Arc::new(shared),
            source: Mutex::new(None),
            worker: Mutex::new(None),
        }
    }

    pub fn load(&self, path: Option<PathBuf>) {
        self.stop_worker();
        let duration = path.as_deref().map(probe_duration_s).unwrap_or(0.0);
        self.shared.position_ms.store(0, Ordering::Relaxed);
        // A seek requested while paused belongs to the previous recording.
        if let Ok(mut restart) = self.shared.restart.lock() {
            *restart = None;
        }
        self.shared
            .duration_ms
            .store((duration * 1000.0) as u64, Ordering::Relaxed);
        if let Ok(mut source) = self.source.lock() {
            *source = path;
        }
    }

    pub fn source(&self) -> Option<PathBuf> {
        self.source.lock().ok().and_then(|s| s.clone())
    }

    pub fn play(&self) {
        if self.is_playing() {
            return;
        }
        let Some(path) = self.source().filter(|p| p.is_file()) else {
            return;
        };
        let duration = self.shared.duration_ms.load(Ordering::Relaxed);
        if duration > 0 && self.shared.position_ms.load(Ordering::Relaxed) + 50 >= duration {
            self.seek_seconds(0.0);
        }
        self.shared.playing.store(true, Ordering::SeqCst);
        let Ok(mut worker) = self.worker.lock() else {
            return;
        };
        if worker.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        self.shared.stop.store(false, Ordering::SeqCst);
        let shared = Arc::clone(&self.shared);
        *worker = thread::Builder::new()
            .name("ut-audio-player".to_string())
            .spawn(move || {
                if let Err(e) = playback_loop(&shared, &path) {
                    tracing::error!("Riproduzione audio fallita: {e}");
                }
                shared.playing.store(false, Ordering::SeqCst);
            })
            .ok();
    }

    pub fn pause(&self) {
        self.shared.playing.store(false, Ordering::SeqCst);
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
        self.shared.position_ms.store(ms, Ordering::Relaxed);
        self.request_restart();
    }

    pub fn set_volume(&self, volume: f32) {
        self.shared
            .volume_pct
            .store((volume.clamp(0.0, 1.0) * 100.0) as u32, Ordering::Relaxed);
    }

    pub fn volume(&self) -> f32 {
        self.shared.volume_pct.load(Ordering::Relaxed) as f32 / 100.0
    }

    pub fn toggle_mute(&self) {
        self.shared.muted.fetch_xor(true, Ordering::SeqCst);
    }

    pub fn is_muted(&self) -> bool {
        self.shared.muted.load(Ordering::Relaxed)
    }

    pub fn set_speed(&self, speed: f32) {
        let pct = (speed.clamp(0.5, 2.0) * 100.0).round() as u32;
        if self.shared.speed_pct.swap(pct, Ordering::SeqCst) != pct {
            self.request_restart();
        }
    }

    pub fn speed(&self) -> f32 {
        self.shared.speed_pct.load(Ordering::Relaxed) as f32 / 100.0
    }

    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Relaxed)
    }

    pub fn position_seconds(&self) -> f64 {
        self.shared.position_ms.load(Ordering::Relaxed) as f64 / 1000.0
    }

    pub fn duration_seconds(&self) -> f64 {
        self.shared.duration_ms.load(Ordering::Relaxed) as f64 / 1000.0
    }

    pub fn stop_worker(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.playing.store(false, Ordering::SeqCst);
        if let Ok(mut worker) = self.worker.lock()
            && let Some(handle) = worker.take()
        {
            let _ = handle.join();
        }
    }

    fn request_restart(&self) {
        if let Ok(mut restart) = self.shared.restart.lock() {
            *restart = Some(self.shared.position_ms.load(Ordering::Relaxed));
        }
    }
}

impl Drop for NativeAudioPlayer {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

struct Decoder {
    child: Child,
    reader: BufReader<ChildStdout>,
    start_ms: u64,
    frames: u64,
    speed: f64,
}

impl Decoder {
    fn open(path: &std::path::Path, start_ms: u64, speed_pct: u32) -> Result<Self, String> {
        let speed = speed_pct as f64 / 100.0;
        let mut child = Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-ss"])
            .arg(format!("{:.3}", start_ms as f64 / 1000.0))
            .arg("-i")
            .arg(path)
            .args(["-vn", "-af", &format!("atempo={speed}")])
            .args(["-ac", "1", "-ar", &RATE.to_string()])
            .args(["-f", "f32le", "-c:a", "pcm_f32le", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("ffmpeg non disponibile: {e}"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "ffmpeg senza output".to_string())?;
        Ok(Self {
            child,
            reader: BufReader::new(stdout),
            start_ms,
            frames: 0,
            speed,
        })
    }

    fn read(&mut self, out: &mut Vec<u8>) -> Result<usize, String> {
        out.clear();
        (&mut self.reader)
            .take((BLOCK_FRAMES * 4) as u64)
            .read_to_end(out)
            .map_err(|e| e.to_string())?;
        out.truncate(out.len() / 4 * 4);
        let frames = out.len() / 4;
        self.frames += frames as u64;
        Ok(frames)
    }

    fn position_ms(&self) -> u64 {
        self.start_ms + (self.frames as f64 * 1000.0 / RATE as f64 * self.speed) as u64
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn playback_loop(shared: &Shared, path: &std::path::Path) -> Result<(), String> {
    let spec = Spec {
        format: Format::F32le,
        channels: 1,
        rate: RATE,
    };
    let attr = BufferAttr {
        maxlength: u32::MAX,
        tlength: (BLOCK_FRAMES * 4 * 3) as u32,
        prebuf: u32::MAX,
        minreq: u32::MAX,
        fragsize: u32::MAX,
    };
    let open = || {
        Simple::new(
            None,
            "UltraTranscribr",
            Direction::Playback,
            None,
            "ReviewPlayback",
            &spec,
            None,
            Some(&attr),
        )
        .map_err(|e| format!("Riproduzione non disponibile: {e}"))
    };

    // Open only while playing: the desktop shows an open stream as audio being played.
    let mut output: Option<Simple> = None;
    let mut paused_at: Option<Instant> = None;
    let mut decoder: Option<Decoder> = None;
    let mut block = Vec::with_capacity(BLOCK_FRAMES * 4);
    while !shared.stop.load(Ordering::Relaxed) {
        if !shared.playing.load(Ordering::Relaxed) {
            // What is already buffered plays out; draining could block on a stalled sink.
            let since = *paused_at.get_or_insert_with(Instant::now);
            if since.elapsed() > CLOSE_AFTER {
                output = None;
            }
            thread::sleep(Duration::from_millis(25));
            continue;
        }
        paused_at = None;
        let simple = match &mut output {
            Some(open) => open,
            closed => closed.insert(open()?),
        };
        let restart = shared.restart.lock().ok().and_then(|mut r| r.take());
        if restart.is_some() || decoder.is_none() {
            let _ = simple.flush();
            let at = restart.unwrap_or_else(|| shared.position_ms.load(Ordering::Relaxed));
            decoder = Some(Decoder::open(
                path,
                at,
                shared.speed_pct.load(Ordering::Relaxed),
            )?);
        }
        let Some(current) = decoder.as_mut() else {
            continue;
        };
        if current.read(&mut block)? == 0 {
            let _ = simple.drain();
            output = None;
            decoder = None;
            if shared.restart.lock().is_ok_and(|r| r.is_some()) {
                continue;
            }
            shared.position_ms.store(
                shared.duration_ms.load(Ordering::Relaxed),
                Ordering::Relaxed,
            );
            shared.playing.store(false, Ordering::SeqCst);
            continue;
        }
        let gain = if shared.muted.load(Ordering::Relaxed) {
            0.0
        } else {
            shared.volume_pct.load(Ordering::Relaxed) as f32 / 100.0
        };
        if gain != 1.0 {
            let (chunks, _) = block.as_chunks_mut::<4>();
            for raw in chunks {
                *raw = (f32::from_le_bytes(*raw) * gain).to_le_bytes();
            }
        }
        simple
            .write(&block)
            .map_err(|e| format!("Riproduzione interrotta: {e}"))?;
        if shared.restart.lock().map(|r| r.is_none()).unwrap_or(true) {
            shared
                .position_ms
                .store(current.position_ms(), Ordering::Relaxed);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_recording_starts_from_its_beginning() {
        let player = NativeAudioPlayer::new();
        player.seek_seconds(2400.0);
        player.load(None);
        assert_eq!(player.position_seconds(), 0.0);
        assert_eq!(*player.shared.restart.lock().unwrap(), None);
    }
}
