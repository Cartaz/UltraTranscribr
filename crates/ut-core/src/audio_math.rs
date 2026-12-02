//! Pure audio math: streaming & one-shot linear resampler, PCM16 conversion,
//! RMS calculation, and multi-track time-aligned mixing matching Python.

/// One-shot linear resampling preserving exact duration.
pub fn resample_oneshot(audio: &[f32], orig_sr: u32, target_sr: u32) -> Result<Vec<f32>, String> {
    if orig_sr == 0 || target_sr == 0 {
        return Err("sample rate deve essere positivo".to_string());
    }
    if audio.is_empty() || orig_sr == target_sr {
        return Ok(audio.to_vec());
    }
    let target_len =
        (((audio.len() as f64) * (target_sr as f64) / (orig_sr as f64)).round() as usize).max(1);
    let last_idx = (audio.len() - 1) as f64;
    let ratio = orig_sr as f64 / target_sr as f64;
    let mut out = Vec::with_capacity(target_len);
    for i in 0..target_len {
        let pos = (i as f64 * ratio).min(last_idx);
        let lo = pos.floor() as usize;
        let hi = (lo + 1).min(audio.len() - 1);
        let frac = (pos - lo as f64) as f32;
        out.push(audio[lo] + (audio[hi] - audio[lo]) * frac);
    }
    Ok(out)
}

/// Stateful streaming linear resampler preserving phase across blocks (zero drift).
#[derive(Debug, Clone)]
pub struct StreamingLinearResampler {
    orig_sr: u32,
    target_sr: u32,
    step: f64,
    buffer: Vec<f32>,
    next_pos: f64,
}

impl StreamingLinearResampler {
    pub fn new(orig_sr: u32, target_sr: u32) -> Result<Self, String> {
        if orig_sr == 0 || target_sr == 0 {
            return Err("sample rate deve essere positivo".to_string());
        }
        Ok(Self {
            orig_sr,
            target_sr,
            step: orig_sr as f64 / target_sr as f64,
            buffer: Vec::new(),
            next_pos: 0.0,
        })
    }

    pub fn process(&mut self, audio: &[f32], is_final: bool) -> Vec<f32> {
        if self.orig_sr == self.target_sr {
            return audio.to_vec();
        }
        if !audio.is_empty() {
            self.buffer.extend_from_slice(audio);
        }
        if self.buffer.is_empty() {
            return Vec::new();
        }
        let limit = if is_final {
            self.buffer.len()
        } else {
            self.buffer.len().saturating_sub(1)
        };
        if limit == 0 || self.next_pos > limit as f64 {
            return Vec::new();
        }

        let max_pos = (self.buffer.len() - 1) as f64;
        let end_bound = limit as f64 + if is_final { 1e-12 } else { 0.0 };
        let estimated = (((end_bound - self.next_pos) / self.step).max(0.0) as usize) + 2;
        let mut out = Vec::with_capacity(estimated);

        let mut pos = self.next_pos;
        let mut last_used_pos = None;
        while pos < end_bound && pos <= max_pos {
            let lo = pos.floor() as usize;
            let hi = (lo + 1).min(self.buffer.len() - 1);
            let frac = (pos - lo as f64) as f32;
            out.push(self.buffer[lo] + (self.buffer[hi] - self.buffer[lo]) * frac);
            last_used_pos = Some(pos);
            pos += self.step;
        }

        if let Some(last) = last_used_pos {
            let mut next_abs = last + self.step;
            let discard = (next_abs.floor() as usize).min(self.buffer.len().saturating_sub(1));
            if discard > 0 {
                self.buffer.drain(..discard);
                next_abs -= discard as f64;
            }
            self.next_pos = next_abs;
        }

        if is_final {
            self.buffer.clear();
            self.next_pos = 0.0;
        }
        out
    }

    pub fn flush(&mut self) -> Vec<f32> {
        self.process(&[], true)
    }
}

pub fn rms_f32(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

pub fn pcm_f32_to_i16_le(samples: &[f32], out: &mut Vec<u8>) {
    out.reserve(samples.len() * 2);
    for &s in samples {
        let clamped = s.clamp(-1.0, 1.0);
        let q = (clamped * 32767.0).round() as i16;
        out.extend_from_slice(&q.to_le_bytes());
    }
}

pub fn pcm_i16_le_to_f32(bytes: &[u8]) -> Vec<f32> {
    let (chunks, _) = bytes.as_chunks::<2>();
    let mut out = Vec::with_capacity(chunks.len());
    for &[lo, hi] in chunks {
        let v = i16::from_le_bytes([lo, hi]);
        out.push(v as f32 / 32768.0);
    }
    out
}

/// Mixes multiple time-aligned tracks (each `(samples, offset_s)`) by averaging
/// across active contributors at each sample and clipping to `[-1.0, 1.0]`.
pub fn mix_tracks_aligned(tracks: &[(&[f32], f64)], sample_rate: u32) -> Vec<f32> {
    if tracks.is_empty() || sample_rate == 0 {
        return Vec::new();
    }
    let offsets: Vec<usize> = tracks
        .iter()
        .map(|(_, off)| (off.max(0.0) * sample_rate as f64).round() as usize)
        .collect();
    let total_len = tracks
        .iter()
        .zip(offsets.iter())
        .map(|((samples, _), &off)| off + samples.len())
        .max()
        .unwrap_or(0);
    if total_len == 0 {
        return Vec::new();
    }

    let mut sum = vec![0.0f32; total_len];
    let mut active = vec![0u16; total_len];
    for ((samples, _), &off) in tracks.iter().zip(offsets.iter()) {
        for (i, &s) in samples.iter().enumerate() {
            sum[off + i] += s;
            active[off + i] = active[off + i].saturating_add(1);
        }
    }
    for i in 0..total_len {
        if active[i] > 0 {
            sum[i] = (sum[i] / active[i] as f32).clamp(-1.0, 1.0);
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_resampler_matches_expected_sample_count() {
        let mut r = StreamingLinearResampler::new(48_000, 16_000).unwrap();
        let mut out = Vec::new();
        for _ in 0..10 {
            let chunk = vec![0.25f32; 4_800];
            out.extend(r.process(&chunk, false));
        }
        out.extend(r.flush());
        assert_eq!(out.len(), 16_000);
    }

    #[test]
    fn mix_tracks_averages_active_contributors_only() {
        let t1 = vec![0.8f32, 0.8, 0.8, 0.8];
        let t2 = vec![0.2f32, 0.2];
        let mixed = mix_tracks_aligned(&[(&t1, 0.0), (&t2, 0.5)], 4);
        assert_eq!(mixed.len(), 4);
        assert!((mixed[0] - 0.8).abs() < 1e-6);
        assert!((mixed[1] - 0.8).abs() < 1e-6);
        assert!((mixed[2] - 0.5).abs() < 1e-6);
        assert!((mixed[3] - 0.5).abs() < 1e-6);
    }
}
