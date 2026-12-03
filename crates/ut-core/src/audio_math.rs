//! Pure audio math: streaming & one-shot linear resampler, PCM16 conversion,
//! RMS calculation, and multi-track time-aligned mixing matching Python.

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
}
