//! Thread-safe FIFO audio buffer with automatic disk spill matching `core/buffer_manager.py`.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use ut_core::constants::ProcessDefaults;

struct BufferInner {
    memory: VecDeque<Vec<f32>>,
    spool: File,
    spool_read_pos: u64,
    spooled_count: usize,
    spool_active: bool,
    pending_samples: usize,
    input_closed: bool,
}

pub struct BufferManager {
    warn_threshold: usize,
    max_memory_chunks: usize,
    inner: Mutex<BufferInner>,
    cvar: Condvar,
}

impl BufferManager {
    pub fn new(warn_threshold: usize, max_memory_chunks: usize) -> Result<Self, String> {
        if warn_threshold == 0 {
            return Err("warn_threshold deve essere > 0".to_string());
        }
        if max_memory_chunks == 0 {
            return Err("max_memory_chunks deve essere > 0".to_string());
        }
        let spool = tempfile::tempfile().map_err(|e| e.to_string())?;
        Ok(Self {
            warn_threshold,
            max_memory_chunks,
            inner: Mutex::new(BufferInner {
                memory: VecDeque::with_capacity(max_memory_chunks.min(64)),
                spool,
                spool_read_pos: 0,
                spooled_count: 0,
                spool_active: false,
                pending_samples: 0,
                input_closed: false,
            }),
            cvar: Condvar::new(),
        })
    }

    pub fn put(&self, chunk: Vec<f32>) -> Result<(), String> {
        if chunk.is_empty() {
            return Ok(());
        }
        let len = chunk.len();
        let mut guard = self.inner.lock().map_err(|_| "lock poisoned".to_string())?;
        if guard.spool_active || guard.memory.len() >= self.max_memory_chunks {
            write_spooled(&mut guard.spool, &chunk)?;
            guard.spooled_count += 1;
            guard.spool_active = true;
        } else {
            guard.memory.push_back(chunk);
        }
        guard.pending_samples += len;
        self.cvar.notify_one();
        Ok(())
    }

    pub fn get(&self, timeout: Option<Duration>) -> Result<Option<Vec<f32>>, String> {
        let deadline = timeout.map(|d| Instant::now() + d);
        let mut guard = self.inner.lock().map_err(|_| "lock poisoned".to_string())?;
        while guard.memory.is_empty() && guard.spooled_count == 0 {
            if guard.input_closed {
                return Ok(None);
            }
            match deadline {
                None => {
                    guard = self
                        .cvar
                        .wait(guard)
                        .map_err(|_| "lock poisoned".to_string())?;
                }
                Some(dl) => {
                    let now = Instant::now();
                    if now >= dl {
                        return Ok(None);
                    }
                    let (g, _) = self
                        .cvar
                        .wait_timeout(guard, dl - now)
                        .map_err(|_| "lock poisoned".to_string())?;
                    guard = g;
                }
            }
        }

        let chunk = if let Some(mem) = guard.memory.pop_front() {
            mem
        } else {
            let mut read_pos = guard.spool_read_pos;
            let data = read_spooled(&mut guard.spool, &mut read_pos)?;
            guard.spool_read_pos = read_pos;
            guard.spooled_count -= 1;
            if guard.spooled_count == 0 {
                let _ = guard.spool.seek(SeekFrom::Start(0));
                let _ = guard.spool.set_len(0);
                guard.spool_read_pos = 0;
                guard.spool_active = false;
            }
            data
        };
        guard.pending_samples = guard.pending_samples.saturating_sub(chunk.len());
        Ok(Some(chunk))
    }

    pub fn close_input(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.input_closed = true;
            self.cvar.notify_all();
        }
    }

    pub fn is_input_closed(&self) -> bool {
        self.inner.lock().map(|g| g.input_closed).unwrap_or(true)
    }

    pub fn qsize(&self) -> usize {
        self.inner
            .lock()
            .map(|g| g.memory.len() + g.spooled_count)
            .unwrap_or(0)
    }

    pub fn spooled_chunks(&self) -> usize {
        self.inner.lock().map(|g| g.spooled_count).unwrap_or(0)
    }

    pub fn buffer_level(&self) -> u32 {
        ((self.qsize() as f64 / self.warn_threshold as f64) * 100.0) as u32
    }

    pub fn pending_seconds(&self) -> f64 {
        self.inner
            .lock()
            .map(|g| g.pending_samples as f64 / ProcessDefaults::SAMPLE_RATE as f64)
            .unwrap_or(0.0)
    }

    pub fn clear(&self) -> usize {
        if let Ok(mut guard) = self.inner.lock() {
            let count = guard.memory.len() + guard.spooled_count;
            guard.memory.clear();
            guard.pending_samples = 0;
            let _ = guard.spool.seek(SeekFrom::Start(0));
            let _ = guard.spool.set_len(0);
            guard.spool_read_pos = 0;
            guard.spooled_count = 0;
            guard.spool_active = false;
            guard.input_closed = false;
            count
        } else {
            0
        }
    }
}

fn write_spooled(file: &mut File, samples: &[f32]) -> Result<(), String> {
    file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    let count = samples.len() as u64;
    file.write_all(&count.to_le_bytes())
        .map_err(|e| e.to_string())?;
    let mut raw = Vec::with_capacity(samples.len() * 4);
    for &s in samples {
        raw.extend_from_slice(&s.to_le_bytes());
    }
    file.write_all(&raw).map_err(|e| e.to_string())?;
    file.flush().map_err(|e| e.to_string())
}

fn read_spooled(file: &mut File, read_pos: &mut u64) -> Result<Vec<f32>, String> {
    file.seek(SeekFrom::Start(*read_pos))
        .map_err(|e| e.to_string())?;
    let mut header = [0u8; 8];
    file.read_exact(&mut header)
        .map_err(|_| "spool audio corrotto: header incompleto".to_string())?;
    let count = u64::from_le_bytes(header) as usize;
    let mut raw = vec![0u8; count * 4];
    file.read_exact(&mut raw)
        .map_err(|_| "spool audio corrotto: payload incompleto".to_string())?;
    *read_pos = file.stream_position().map_err(|e| e.to_string())?;
    let (chunks, _) = raw.as_chunks::<4>();
    let mut out = Vec::with_capacity(count);
    for &b in chunks {
        out.push(f32::from_le_bytes(b));
    }
    Ok(out)
}
