//! Crash-resistant PCM16 append-only journal & pure-Rust streaming FLAC finalizer
//! matching `core/microphone_recording.py` and §5.7 invariants.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use flacenc::bitsink::ByteSink;
use flacenc::component::BitRepr;
use flacenc::config::Encoder as FlacConfig;
use flacenc::error::Verify;
use flacenc::source::MemSource;
use serde_json::json;
use suite_platform::FileLock;
use ut_core::audio_math::pcm_f32_to_i16_le;
use ut_core::constants::ProcessDefaults;
use ut_core::models::RecordingInfo;

struct RecorderState {
    handle: Option<File>,
    journal_lock: Option<FileLock>,
    samples: usize,
    samples_since_sync: usize,
    closed: bool,
}

pub struct MicrophoneRecorder {
    pub session_id: String,
    pub root: PathBuf,
    pub sample_rate: u32,
    pub part_path: PathBuf,
    pub final_path: PathBuf,
    state: Mutex<RecorderState>,
}

impl MicrophoneRecorder {
    pub fn new(session_id: impl Into<String>, root: PathBuf, sample_rate: u32) -> Self {
        let sid = session_id.into();
        let part_path = root.join(format!("{sid}.pcm.part"));
        let final_path = root.join(format!("{sid}.flac"));
        Self {
            session_id: sid,
            root,
            sample_rate,
            part_path,
            final_path,
            state: Mutex::new(RecorderState {
                handle: None,
                journal_lock: None,
                samples: 0,
                samples_since_sync: 0,
                closed: false,
            }),
        }
    }

    pub fn duration_s(&self) -> f64 {
        self.state
            .lock()
            .map(|s| s.samples as f64 / self.sample_rate as f64)
            .unwrap_or(0.0)
    }

    pub fn start(&self) -> Result<(), String> {
        let mut st = self.state.lock().map_err(|_| "lock poisoned".to_string())?;
        if st.handle.is_some() {
            return Ok(());
        }
        if st.closed {
            return Err("registrazione già chiusa".to_string());
        }
        fs::create_dir_all(&self.root).map_err(|e| e.to_string())?;
        let lock_path = journal_lock_path(&self.part_path);
        let jlock =
            FileLock::try_acquire(&lock_path).map_err(|e| format!("journal bloccato: {e}"))?;

        // Write `.format.json` BEFORE any PCM byte when rate != 16000 (invariant §5.7)
        if self.sample_rate != ProcessDefaults::SAMPLE_RATE {
            let meta_path = format_meta_path(&self.part_path);
            let mut mf = File::create(&meta_path).map_err(|e| e.to_string())?;
            let payload = json!({ "sample_rate": self.sample_rate }).to_string();
            mf.write_all(payload.as_bytes())
                .map_err(|e| e.to_string())?;
            mf.sync_all().map_err(|e| e.to_string())?;
        }

        let handle = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.part_path)
            .map_err(|e| e.to_string())?;
        let existing_bytes = fs::metadata(&self.part_path).map(|m| m.len()).unwrap_or(0);
        st.samples = (existing_bytes / 2) as usize;
        st.handle = Some(handle);
        st.journal_lock = Some(jlock);
        Ok(())
    }

    pub fn write(&self, samples: &[f32]) -> Result<(), String> {
        if samples.is_empty() {
            return Ok(());
        }
        let mut payload = Vec::with_capacity(samples.len() * 2);
        pcm_f32_to_i16_le(samples, &mut payload);

        let st = self.state.lock().map_err(|_| "lock poisoned".to_string())?;
        if st.closed {
            return Ok(());
        }
        drop(st);
        self.start()?;
        let mut st = self.state.lock().map_err(|_| "lock poisoned".to_string())?;
        if let Some(handle) = st.handle.as_mut() {
            handle.write_all(&payload).map_err(|e| e.to_string())?;
        } else {
            return Ok(());
        }
        let count = payload.len() / 2;
        st.samples += count;
        st.samples_since_sync += count;
        // fsync every ~5 seconds
        if st.samples_since_sync >= (self.sample_rate as usize) * 5 {
            if let Some(handle) = st.handle.as_mut() {
                handle.sync_all().map_err(|e| e.to_string())?;
            }
            st.samples_since_sync = 0;
        }
        Ok(())
    }

    pub fn finalize(&self) -> Result<Option<RecordingInfo>, String> {
        let (samples, _lock) = {
            let mut st = self.state.lock().map_err(|_| "lock poisoned".to_string())?;
            if st.closed {
                return if self.final_path.is_file() {
                    Ok(Some(info_from_flac(&self.final_path, self.sample_rate)?))
                } else {
                    Ok(None)
                };
            }
            if let Some(handle) = st.handle.take() {
                let _ = handle.sync_all();
            }
            st.closed = true;
            (st.samples, st.journal_lock.take())
        };

        if samples == 0 || !self.part_path.is_file() {
            let _ = fs::remove_file(&self.part_path);
            let _ = fs::remove_file(format_meta_path(&self.part_path));
            return Ok(None);
        }
        let info =
            finalize_partial_unlocked(&self.part_path, Some(&self.final_path), self.sample_rate)?;
        Ok(Some(info))
    }

    pub fn abandon(&self) {
        if let Ok(mut st) = self.state.lock() {
            if let Some(h) = st.handle.take() {
                let _ = h.sync_all();
            }
            st.closed = true;
            st.journal_lock = None;
        }
    }

    pub fn finalize_partial(
        part_path: &Path,
        final_path: Option<&Path>,
        sample_rate: u32,
    ) -> Result<RecordingInfo, String> {
        let _lock = FileLock::try_acquire(&journal_lock_path(part_path))
            .map_err(|e| format!("journal occupato: {e}"))?;
        finalize_partial_unlocked(part_path, final_path, sample_rate)
    }

    pub fn recover_orphaned(root: &Path) -> Vec<RecordingInfo> {
        let Ok(entries) = fs::read_dir(root) else {
            return Vec::new();
        };
        let mut parts: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".pcm.part"))
            })
            .collect();
        parts.sort();
        let mut recovered = Vec::new();
        for part in parts {
            if let Ok(info) = Self::finalize_partial(&part, None, ProcessDefaults::SAMPLE_RATE) {
                recovered.push(info);
            }
        }
        recovered
    }
}

fn journal_lock_path(part: &Path) -> PathBuf {
    let name = part.file_name().and_then(|n| n.to_str()).unwrap_or("part");
    part.with_file_name(format!(".{name}.lock"))
}

fn format_meta_path(part: &Path) -> PathBuf {
    let name = part.file_name().and_then(|n| n.to_str()).unwrap_or("part");
    part.with_file_name(format!("{name}.format.json"))
}

fn finalize_partial_unlocked(
    part: &Path,
    final_path: Option<&Path>,
    default_sr: u32,
) -> Result<RecordingInfo, String> {
    if !part.is_file() {
        return Err(format!("file mancante: {}", part.display()));
    }
    let meta_path = format_meta_path(part);
    let sample_rate = if meta_path.is_file() {
        let raw = fs::read_to_string(&meta_path).map_err(|e| e.to_string())?;
        let val: serde_json::Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let sr = val
            .get("sample_rate")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| "frequenza journal non valida".to_string())? as u32;
        if !(8_000..=192_000).contains(&sr) {
            return Err("frequenza journal non valida".to_string());
        }
        sr
    } else {
        default_sr
    };

    let size = fs::metadata(part).map_err(|e| e.to_string())?.len();
    if size < 2 {
        return Err("journal audio vuoto".to_string());
    }
    let usable_bytes = (size - (size % 2)) as usize;
    let total_samples = usable_bytes / 2;

    let target = match final_path {
        Some(p) => p.to_path_buf(),
        None => {
            let stem = part
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("recording")
                .strip_suffix(".pcm.part")
                .unwrap_or("recording");
            part.with_file_name(format!("{stem}.flac"))
        }
    };
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    // Read PCM16 samples and encode lossless FLAC via pure-Rust `flacenc`.
    let mut pcm_bytes = vec![0u8; usable_bytes];
    {
        let mut f = File::open(part).map_err(|e| e.to_string())?;
        f.read_exact(&mut pcm_bytes).map_err(|e| e.to_string())?;
    }
    let (chunks, _) = pcm_bytes.as_chunks::<2>();
    let samples_i32: Vec<i32> = chunks
        .iter()
        .map(|&[lo, hi]| i16::from_le_bytes([lo, hi]) as i32)
        .collect();

    encode_i32_mono_flac(&samples_i32, sample_rate, &target)?;

    let _ = fs::remove_file(part);
    let _ = fs::remove_file(meta_path);

    let flac_size = fs::metadata(&target).map_err(|e| e.to_string())?.len();
    Ok(RecordingInfo {
        path: target.to_string_lossy().into_owned(),
        duration_s: total_samples as f64 / sample_rate as f64,
        size_bytes: flac_size,
        sample_rate,
        channels: 1,
        format: "flac".to_string(),
    })
}

/// Encodes mono 16-bit PCM samples (`i32` in `-32768..=32767`) into a valid lossless FLAC file
/// atomically via `.tmp` + `fsync` + `rename`.
pub fn encode_i32_mono_flac(
    samples: &[i32],
    sample_rate: u32,
    target: &Path,
) -> Result<(), String> {
    let config = FlacConfig::default()
        .into_verified()
        .map_err(|(_, e)| format!("config FLAC non valida: {e:?}"))?;
    let source = MemSource::from_samples(samples, 1, 16, sample_rate as usize);
    let flac_stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .map_err(|e| format!("encoding FLAC fallito: {e:?}"))?;

    let mut sink = ByteSink::new();
    flac_stream
        .write(&mut sink)
        .map_err(|e| format!("serializzazione FLAC fallita: {e:?}"))?;
    suite_platform::atomic_write_bytes(target, sink.as_slice(), 0o644)
        .map_err(|e| format!("scrittura FLAC fallita: {e}"))
}

/// Decodes a mono FLAC file into `Vec<f32>` + sample rate via pure-Rust `claxon`.
pub fn decode_flac_f32(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let mut reader = claxon::FlacReader::open(path).map_err(|e| format!("lettura FLAC: {e}"))?;
    let info = reader.streaminfo();
    let sr = info.sample_rate;
    let channels = info.channels.max(1) as usize;
    let scale = (1u64 << (info.bits_per_sample.saturating_sub(1))) as f32;

    let mut out = Vec::with_capacity(info.samples.unwrap_or(0) as usize);
    if channels == 1 {
        for sample in reader.samples() {
            let s = sample.map_err(|e| format!("campione FLAC: {e}"))?;
            out.push((s as f32 / scale).clamp(-1.0, 1.0));
        }
    } else {
        let mut acc = 0.0f32;
        let mut ch = 0usize;
        for sample in reader.samples() {
            let s = sample.map_err(|e| format!("campione FLAC: {e}"))?;
            acc += s as f32 / scale;
            ch += 1;
            if ch == channels {
                out.push((acc / channels as f32).clamp(-1.0, 1.0));
                acc = 0.0;
                ch = 0;
            }
        }
    }
    Ok((out, sr))
}

fn info_from_flac(path: &Path, fallback_sr: u32) -> Result<RecordingInfo, String> {
    let size_bytes = fs::metadata(path).map_err(|e| e.to_string())?.len();
    let (duration_s, sr) = match claxon::FlacReader::open(path) {
        Ok(r) => {
            let i = r.streaminfo();
            let dur = i.samples.unwrap_or(0) as f64 / i.sample_rate.max(1) as f64;
            (dur, i.sample_rate)
        }
        Err(_) => (0.0, fallback_sr),
    };
    Ok(RecordingInfo {
        path: path.to_string_lossy().into_owned(),
        duration_s,
        size_bytes,
        sample_rate: sr,
        channels: 1,
        format: "flac".to_string(),
    })
}
