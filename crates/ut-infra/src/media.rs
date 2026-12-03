//! Memory-bounded FFmpeg media helpers: 16 kHz normalization, PCM decoding, lossless FLAC
//! encoding of PCM16 journals and time-aligned multi-track mixing. Every function blocks and
//! must run outside the async executor (`tokio::task::spawn_blocking`).

use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use ut_core::models::RecordingInfo;

const MIX_BLOCK_FRAMES: usize = 65_536;
const STDERR_CHARS: usize = 800;

/// Duration in seconds reported by `ffprobe` (0 when unknown).
pub fn probe_duration_s(path: &Path) -> f64 {
    ffprobe(path, "format=duration")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|d| d.is_finite())
        .unwrap_or(0.0)
}

/// Native sample rate of the first audio stream.
pub fn probe_sample_rate(path: &Path) -> Option<u32> {
    ffprobe(path, "stream=sample_rate").and_then(|v| v.parse().ok())
}

fn ffprobe(path: &Path, entries: &str) -> Option<String> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "a:0", "-show_entries"])
        .arg(entries)
        .args(["-of", "default=noprint_wrappers=1:nokey=1"])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

pub fn recording_info(path: &Path) -> Result<RecordingInfo, String> {
    let size_bytes = fs::metadata(path).map_err(|e| e.to_string())?.len();
    Ok(RecordingInfo {
        path: path.to_string_lossy().into_owned(),
        duration_s: probe_duration_s(path),
        size_bytes,
        sample_rate: probe_sample_rate(path).unwrap_or(0),
        channels: 1,
        format: "flac".to_string(),
    })
}

fn ffmpeg() -> Command {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]);
    cmd
}

/// Drains stderr on a thread so a chatty FFmpeg can never block on a full pipe.
fn stderr_collector(child: &mut Child) -> Option<thread::JoinHandle<String>> {
    let mut stderr = child.stderr.take()?;
    thread::Builder::new()
        .name("ut-ffmpeg-stderr".to_string())
        .spawn(move || {
            let mut raw = Vec::new();
            let _ = stderr.read_to_end(&mut raw);
            let text = String::from_utf8_lossy(&raw).trim().to_string();
            let skip = text.chars().count().saturating_sub(STDERR_CHARS);
            text.chars().skip(skip).collect()
        })
        .ok()
}

fn joined(handle: Option<thread::JoinHandle<String>>) -> String {
    handle.and_then(|h| h.join().ok()).unwrap_or_default()
}

fn run_to_end(cmd: &mut Command, what: &str, cancel: &CancellationToken) -> Result<(), String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ffmpeg non disponibile: {e}"))?;
    let stderr = stderr_collector(&mut child);
    let status = loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = joined(stderr);
            return Err(format!("{what} interrotta"));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("{what} fallita: {e}")),
        }
    };
    let detail = joined(stderr);
    if status.success() {
        Ok(())
    } else {
        Err(format!("{what} fallita ({status}): {detail}"))
    }
}

/// Temporary sibling used for atomic replacement; removed unless committed.
struct TempOutput {
    path: PathBuf,
    target: PathBuf,
    committed: bool,
}

impl TempOutput {
    fn new(target: &Path) -> Result<Self, String> {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let name = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("audio");
        Ok(Self {
            path: target.with_file_name(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple())),
            target: target.to_path_buf(),
            committed: false,
        })
    }

    fn commit(mut self) -> Result<(), String> {
        let file = File::open(&self.path).map_err(|e| e.to_string())?;
        if file.metadata().map_err(|e| e.to_string())?.len() == 0 {
            return Err("file audio prodotto vuoto".to_string());
        }
        file.sync_all().map_err(|e| e.to_string())?;
        fs::rename(&self.path, &self.target).map_err(|e| e.to_string())?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for TempOutput {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Normalizes any audio/video media file to canonical 16 kHz mono FLAC.
pub fn normalize_media_to_flac(
    input: &Path,
    output: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let tmp = TempOutput::new(output)?;
    run_to_end(
        ffmpeg()
            .arg("-i")
            .arg(input)
            .args(["-vn", "-af", "aresample=async=1:first_pts=0"])
            .args(["-ar", "16000", "-ac", "1", "-c:a", "flac", "-f", "flac"])
            .arg(&tmp.path),
        "Normalizzazione audio",
        cancel,
    )?;
    if probe_duration_s(&tmp.path) <= 0.0 {
        return Err("L'audio normalizzato è vuoto".to_string());
    }
    tmp.commit()
}

/// Converts any media file to a canonical WAV readable by soundfile (used before Demucs).
pub fn convert_media_to_wav(
    input: &Path,
    output: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let tmp = TempOutput::new(output)?;
    run_to_end(
        ffmpeg()
            .arg("-i")
            .arg(input)
            .args([
                "-vn",
                "-ar",
                "44100",
                "-ac",
                "2",
                "-c:a",
                "pcm_s16le",
                "-f",
                "wav",
            ])
            .arg(&tmp.path),
        "Conversione audio",
        cancel,
    )?;
    tmp.commit()
}

/// Decodes any media file to raw 16 kHz mono PCM16 LE on disk; returns the sample count.
pub fn decode_media_to_pcm16_file(
    input: &Path,
    output: &Path,
    cancel: &CancellationToken,
) -> Result<u64, String> {
    run_to_end(
        ffmpeg()
            .arg("-i")
            .arg(input)
            .args(["-vn", "-af", "aresample=async=1:first_pts=0"])
            .args([
                "-ar",
                "16000",
                "-ac",
                "1",
                "-c:a",
                "pcm_s16le",
                "-f",
                "s16le",
            ])
            .arg(output),
        "Conversione audio",
        cancel,
    )?;
    let samples = fs::metadata(output).map_err(|e| e.to_string())?.len() / 2;
    if samples == 0 {
        return Err("File audio vuoto".to_string());
    }
    Ok(samples)
}

/// Encodes a raw mono PCM16 LE file into FLAC atomically.
pub fn encode_pcm16_file_to_flac(
    input: &Path,
    sample_rate: u32,
    output: &Path,
) -> Result<(), String> {
    let tmp = TempOutput::new(output)?;
    run_to_end(
        ffmpeg()
            .args([
                "-f",
                "s16le",
                "-ar",
                &sample_rate.to_string(),
                "-ac",
                "1",
                "-i",
            ])
            .arg(input)
            .args(["-c:a", "flac", "-f", "flac"])
            .arg(&tmp.path),
        "Codifica FLAC",
        &CancellationToken::new(),
    )?;
    tmp.commit()
}

struct TrackReader {
    child: Child,
    reader: BufReader<std::process::ChildStdout>,
    stderr: Option<thread::JoinHandle<String>>,
    start: u64,
    finished: bool,
}

impl TrackReader {
    fn open(path: &Path, offset_s: f64, sample_rate: u32) -> Result<Self, String> {
        let mut child = ffmpeg()
            .arg("-i")
            .arg(path)
            .args(["-vn", "-ac", "1", "-ar", &sample_rate.to_string()])
            .args(["-f", "f32le", "-c:a", "pcm_f32le", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("ffmpeg non disponibile: {e}"))?;
        let stderr = stderr_collector(&mut child);
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "ffmpeg senza output".to_string())?;
        Ok(Self {
            child,
            reader: BufReader::with_capacity(MIX_BLOCK_FRAMES * 4, stdout),
            stderr,
            start: (offset_s.max(0.0) * sample_rate as f64).round() as u64,
            finished: false,
        })
    }

    /// Adds this track's contribution for `[block_start, block_start + sum.len())`.
    fn add_block(
        &mut self,
        block_start: u64,
        sum: &mut [f32],
        active: &mut [u16],
        scratch: &mut Vec<u8>,
    ) -> Result<usize, String> {
        let block_end = block_start + sum.len() as u64;
        if self.finished || self.start >= block_end {
            return Ok(0);
        }
        let skip = self.start.saturating_sub(block_start) as usize;
        let wanted = sum.len() - skip;
        scratch.clear();
        (&mut self.reader)
            .take((wanted * 4) as u64)
            .read_to_end(scratch)
            .map_err(|e| format!("Lettura traccia fallita: {e}"))?;
        let (samples, _) = scratch.as_chunks::<4>();
        for (i, raw) in samples.iter().enumerate() {
            sum[skip + i] += f32::from_le_bytes(*raw);
            active[skip + i] = active[skip + i].saturating_add(1);
        }
        if samples.len() < wanted {
            self.finished = true;
            let status = self.child.wait().map_err(|e| e.to_string())?;
            if !status.success() {
                return Err(format!(
                    "Decodifica traccia fallita: {}",
                    joined(self.stderr.take())
                ));
            }
        }
        Ok(if samples.is_empty() {
            0
        } else {
            skip + samples.len()
        })
    }
}

impl Drop for TrackReader {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Mixes `(path, offset_s)` tracks by averaging the contributors active at each sample, one
/// bounded block at a time, so memory does not grow with the meeting length.
pub fn mix_recordings(
    tracks: &[(PathBuf, f64)],
    output: &Path,
    sample_rate: u32,
    cancel: &CancellationToken,
) -> Result<(), String> {
    if tracks.is_empty() {
        return Err("nessuna traccia da mixare".to_string());
    }
    let mut readers = tracks
        .iter()
        .map(|(path, offset)| TrackReader::open(path, *offset, sample_rate))
        .collect::<Result<Vec<_>, _>>()?;
    let tmp = TempOutput::new(output)?;
    let mut cmd = Command::new("ffmpeg");
    let mut encoder = cmd
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "s16le",
            "-ar",
            &sample_rate.to_string(),
            "-ac",
            "1",
            "-i",
            "pipe:0",
        ])
        .args(["-c:a", "flac", "-f", "flac"])
        .arg(&tmp.path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ffmpeg non disponibile: {e}"))?;
    let stderr = stderr_collector(&mut encoder);
    let mut sink = encoder
        .stdin
        .take()
        .ok_or_else(|| "ffmpeg senza input".to_string())?;

    let mut sum = vec![0.0f32; MIX_BLOCK_FRAMES];
    let mut active = vec![0u16; MIX_BLOCK_FRAMES];
    let mut scratch = Vec::new();
    let mut bytes = Vec::with_capacity(MIX_BLOCK_FRAMES * 2);
    let mut position = 0u64;
    let mut failure = None;
    while failure.is_none() && readers.iter().any(|r| !r.finished) {
        if cancel.is_cancelled() {
            failure = Some("Mix delle tracce interrotto".to_string());
            break;
        }
        sum.fill(0.0);
        active.fill(0);
        let mut used = 0usize;
        for reader in &mut readers {
            match reader.add_block(position, &mut sum, &mut active, &mut scratch) {
                Ok(n) => used = used.max(n),
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        // A block before every remaining track starts is real silence, not the end.
        if readers.iter().any(|r| !r.finished) {
            used = MIX_BLOCK_FRAMES;
        }
        bytes.clear();
        for i in 0..used {
            let mixed = if active[i] > 0 {
                (sum[i] / active[i] as f32).clamp(-1.0, 1.0)
            } else {
                0.0
            };
            bytes.extend_from_slice(&((mixed * 32767.0).round() as i16).to_le_bytes());
        }
        if failure.is_none()
            && let Err(e) = sink.write_all(&bytes)
        {
            failure = Some(format!("Scrittura mix fallita: {e}"));
        }
        position += MIX_BLOCK_FRAMES as u64;
    }
    drop(sink);
    if failure.is_some() {
        let _ = encoder.kill();
    }
    let status = encoder.wait().map_err(|e| e.to_string())?;
    let detail = joined(stderr);
    if let Some(e) = failure {
        return Err(e);
    }
    if !status.success() {
        return Err(format!("Mix delle tracce fallito ({status}): {detail}"));
    }
    tmp.commit()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_pcm(path: &Path, value: i16, count: usize) {
        let bytes: Vec<u8> = std::iter::repeat_n(value.to_le_bytes(), count)
            .flatten()
            .collect();
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn normalizes_into_flac_and_rejects_invalid_input() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("in.wav");
        let pcm: Vec<u8> = (0..48_000i32)
            .flat_map(|i| (((i % 200) * 100) as i16).to_le_bytes())
            .collect();
        fs::write(&wav, crate::whisper::encode_pcm16_to_wav(&pcm, 48_000)).unwrap();
        let out = dir.path().join("out.flac");
        normalize_media_to_flac(&wav, &out, &CancellationToken::new()).unwrap();
        let info = recording_info(&out).unwrap();
        assert_eq!(info.sample_rate, 16_000);
        assert!((info.duration_s - 1.0).abs() < 0.05);

        let bad = dir.path().join("bad.mp4");
        fs::write(&bad, b"not media").unwrap();
        let err = normalize_media_to_flac(&bad, &out, &CancellationToken::new()).unwrap_err();
        assert!(err.contains("Normalizzazione audio fallita"), "{err}");
        let leftovers = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftovers, 0);
    }

    #[test]
    fn mix_averages_contributors_and_keeps_offsets() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.pcm"), dir.path().join("b.pcm"));
        write_pcm(&a, 16_000, 16_000);
        write_pcm(&b, 4_000, 16_000);
        let (fa, fb) = (dir.path().join("a.flac"), dir.path().join("b.flac"));
        encode_pcm16_file_to_flac(&a, 16_000, &fa).unwrap();
        encode_pcm16_file_to_flac(&b, 16_000, &fb).unwrap();
        let mix = dir.path().join("mix.flac");
        mix_recordings(
            &[(fa, 0.0), (fb, 0.5)],
            &mix,
            16_000,
            &CancellationToken::new(),
        )
        .unwrap();
        let raw = dir.path().join("mix.pcm");
        let n = decode_media_to_pcm16_file(&mix, &raw, &CancellationToken::new()).unwrap();
        assert_eq!(n, 24_000);
        let bytes = fs::read(raw).unwrap();
        let at = |i: usize| i16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]);
        assert!((at(1_000) - 16_000).abs() < 20);
        assert!((at(12_000) - 10_000).abs() < 20);
        assert!((at(20_000) - 4_000).abs() < 20);
    }

    #[test]
    fn cancelled_conversion_stops_and_leaves_no_output() {
        let dir = tempfile::tempdir().unwrap();
        let pcm = dir.path().join("a.pcm");
        write_pcm(&pcm, 10, 1_600);
        let flac = dir.path().join("a.flac");
        encode_pcm16_file_to_flac(&pcm, 16_000, &flac).unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let out = dir.path().join("out.flac");
        assert!(normalize_media_to_flac(&flac, &out, &cancel).is_err());
        assert!(!out.exists());
    }
}
