//! Whisper SYCL server pool (`suite-process`), cancellable `reqwest` `/inference` client,
//! and resumable HuggingFace GGUF model manager matching `core/whisper_backend.py` & `whisper_models.py`.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::multipart::{Form, Part};
use serde_json::Value;
use sha2::{Digest, Sha256};
use suite_process::{
    OwnedProcess, ProcessSpawner, SpawnSpec, build_sycl_env, prepare_log_start_offset,
    read_log_tail_from_offset,
};
use tokio_util::sync::CancellationToken;
use ut_core::constants::{SyclDefaults, WhisperServerDefaults};
use ut_core::models::hex_lower;
use ut_core::settings::Settings;

const LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;
const ASR_REPOS: &[&str] = &[
    WhisperServerDefaults::MODEL_REPO_ID,
    WhisperServerDefaults::MODEL_REPO_FALLBACK,
];
const VAD_REPOS: &[&str] = &[WhisperServerDefaults::VAD_REPO_ID];

#[derive(Debug, Clone)]
pub struct WhisperModelInfo {
    pub model: String,
    pub filename: String,
    pub path: PathBuf,
    pub installed: bool,
    pub size_bytes: u64,
    pub partial_bytes: u64,
    pub min_bytes: u64,
    pub verified: bool,
}

pub struct WhisperModelManager {
    models_dir: PathBuf,
}

impl WhisperModelManager {
    pub fn new(models_dir: PathBuf) -> Self {
        Self { models_dir }
    }

    pub fn models_dir(&self) -> &Path {
        &self.models_dir
    }

    pub fn model_filename(model_size: &str) -> Result<&'static str, String> {
        match model_size {
            "tiny" => Ok("ggml-tiny.bin"),
            "tiny.en" => Ok("ggml-tiny.en.bin"),
            "base" => Ok("ggml-base.bin"),
            "base.en" => Ok("ggml-base.en.bin"),
            "small" => Ok("ggml-small.bin"),
            "small.en" => Ok("ggml-small.en.bin"),
            "medium" => Ok("ggml-medium.bin"),
            "medium.en" => Ok("ggml-medium.en.bin"),
            "large-v3" => Ok("ggml-large-v3.bin"),
            "large-v3-turbo" => Ok("ggml-large-v3-turbo.bin"),
            _ => Err(format!("modello non valido: {model_size}")),
        }
    }

    pub fn min_model_bytes(model_size: &str) -> u64 {
        match model_size {
            "tiny" | "tiny.en" => 50_000_000,
            "base" | "base.en" => 100_000_000,
            "small" | "small.en" => 300_000_000,
            "medium" | "medium.en" => 900_000_000,
            "large-v3" => 1_000_000_000,
            "large-v3-turbo" => 500_000_000,
            _ => 100_000_000,
        }
    }

    pub fn get_model_info(&self, model_size: &str) -> Result<WhisperModelInfo, String> {
        let filename = Self::model_filename(model_size)?;
        let target = self.models_dir.join(filename);
        let part = self.models_dir.join(format!("{filename}.part"));
        let sha_path = self.models_dir.join(format!("{filename}.sha256"));
        let min_bytes = Self::min_model_bytes(model_size);
        let size_bytes = fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
        let partial_bytes = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        let installed = target.is_file() && size_bytes >= min_bytes;
        Ok(WhisperModelInfo {
            model: model_size.to_string(),
            filename: filename.to_string(),
            path: target,
            installed,
            size_bytes,
            partial_bytes,
            min_bytes,
            verified: installed && sha_path.is_file(),
        })
    }

    pub fn list_ui_models(&self) -> Vec<WhisperModelInfo> {
        // UI displays Whisper Large v3 as primary managed model
        ["large-v3"]
            .into_iter()
            .filter_map(|m| self.get_model_info(m).ok())
            .collect()
    }

    pub fn cached_model_path(&self, model_size: &str) -> Option<PathBuf> {
        let info = self.get_model_info(model_size).ok()?;
        if info.installed {
            Some(info.path)
        } else {
            None
        }
    }

    pub fn cached_vad_path(&self) -> Option<PathBuf> {
        let target = self
            .models_dir
            .join(WhisperServerDefaults::VAD_MODEL_FILENAME);
        let size = fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
        if target.is_file() && size >= 100_000 {
            Some(target)
        } else {
            None
        }
    }

    pub fn delete_model(&self, model_size: &str) -> Result<bool, String> {
        let filename = Self::model_filename(model_size)?;
        let mut removed = false;
        for name in [
            filename.to_string(),
            format!("{filename}.sha256"),
            format!("{filename}.part"),
        ] {
            let p = self.models_dir.join(name);
            if p.is_file() {
                fs::remove_file(&p)
                    .map_err(|e| format!("Impossibile eliminare {}: {e}", p.display()))?;
                removed = true;
            }
        }
        Ok(removed)
    }

    pub async fn download_model(
        &self,
        model_size: &str,
        cancel: CancellationToken,
        on_progress: impl Fn(u64, Option<u64>) + Send + Sync,
    ) -> Result<PathBuf, String> {
        let filename = Self::model_filename(model_size)?;
        let target = self.models_dir.join(filename);
        let min_bytes = Self::min_model_bytes(model_size);
        if self.is_valid_cached(&target, min_bytes) {
            let size = fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
            on_progress(size, Some(size));
            return Ok(target);
        }
        self.download_from_repos(ASR_REPOS, filename, &target, min_bytes, cancel, on_progress)
            .await
    }

    pub async fn ensure_vad_model(&self, cancel: CancellationToken) -> Result<PathBuf, String> {
        let filename = WhisperServerDefaults::VAD_MODEL_FILENAME;
        let target = self.models_dir.join(filename);
        if self.is_valid_cached(&target, 100_000) {
            return Ok(target);
        }
        self.download_from_repos(VAD_REPOS, filename, &target, 100_000, cancel, |_, _| {})
            .await
    }

    fn is_valid_cached(&self, target: &Path, min_bytes: u64) -> bool {
        let Ok(meta) = fs::metadata(target) else {
            return false;
        };
        if !meta.is_file() || meta.len() < min_bytes {
            return false;
        }
        let sha_path = target.with_file_name(format!(
            "{}.sha256",
            target.file_name().and_then(|n| n.to_str()).unwrap_or("")
        ));
        if sha_path.is_file()
            && let Ok(expected_raw) = fs::read_to_string(&sha_path)
            && let Some(expected) = expected_raw.split_whitespace().next()
            && let Ok(actual) = sha256_file(target)
        {
            return actual == expected;
        }
        true
    }

    async fn download_from_repos(
        &self,
        repos: &[&str],
        filename: &str,
        target: &Path,
        min_bytes: u64,
        cancel: CancellationToken,
        on_progress: impl Fn(u64, Option<u64>) + Send + Sync,
    ) -> Result<PathBuf, String> {
        fs::create_dir_all(&self.models_dir).map_err(|e| e.to_string())?;
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| e.to_string())?;
        let part = target.with_file_name(format!("{filename}.part"));
        let mut errors = Vec::new();

        for repo in repos {
            if cancel.is_cancelled() {
                return Err("Download annullato".to_string());
            }
            let url = format!("https://huggingface.co/{repo}/resolve/main/{filename}");
            let existing = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            let mut req = client.get(&url);
            if existing > 0 {
                req = req.header("Range", format!("bytes={existing}-"));
            }
            let resp = match req.send().await {
                Ok(r) if r.status().is_success() || r.status().as_u16() == 206 => r,
                Ok(r) => {
                    errors.push(format!("HTTP {} su {url}", r.status()));
                    continue;
                }
                Err(e) => {
                    errors.push(format!("HTTP {url}: {e}"));
                    continue;
                }
            };

            let partial = resp.status().as_u16() == 206 && existing > 0;
            let start_offset = if partial { existing } else { 0 };
            let expected_total = resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.rsplit('/').next())
                .and_then(|n| n.parse::<u64>().ok())
                .or_else(|| resp.content_length().map(|cl| start_offset + cl));

            let mut file = OpenOptions::new()
                .create(true)
                .write(true)
                .append(partial)
                .truncate(!partial)
                .open(&part)
                .map_err(|e| e.to_string())?;

            let mut downloaded = start_offset;
            on_progress(downloaded, expected_total);
            let mut stream = resp.bytes_stream();
            let mut aborted = false;
            while let Some(item) = tokio::select! {
                _ = cancel.cancelled() => { aborted = true; None }
                chunk = stream.next() => chunk
            } {
                match item {
                    Ok(bytes) => {
                        file.write_all(&bytes).map_err(|e| e.to_string())?;
                        downloaded += bytes.len() as u64;
                        on_progress(downloaded, expected_total);
                    }
                    Err(e) => {
                        errors.push(format!("Stream {url}: {e}"));
                        aborted = true;
                        break;
                    }
                }
            }
            let _ = file.sync_all();
            if cancel.is_cancelled() {
                return Err("Download annullato".to_string());
            }
            if aborted {
                continue;
            }
            let actual = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            if expected_total.is_some_and(|exp| actual != exp) {
                errors.push(format!("download troncato: {actual}/{expected_total:?}"));
                continue;
            }
            if actual < min_bytes {
                errors.push(format!("file troppo piccolo: {actual} byte"));
                continue;
            }
            fs::rename(&part, target).map_err(|e| e.to_string())?;
            if let Ok(digest) = sha256_file(target) {
                let sha_path = target.with_file_name(format!("{filename}.sha256"));
                let _ = suite_platform::atomic_write_bytes(
                    &sha_path,
                    format!("{digest}\n").as_bytes(),
                    0o644,
                );
            }
            on_progress(actual, Some(actual));
            return Ok(target.to_path_buf());
        }

        Err(format!(
            "Download modello fallito ({filename}): {}",
            errors.join("; ")
        ))
    }
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 4 * 1024 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

pub fn find_whisper_server(project_root: &Path) -> Option<PathBuf> {
    let mut candidates = vec![
        project_root.join(".venv/bin/whisper-server"),
        project_root.join("bin/whisper-server"),
    ];
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        candidates.push(home.join("Programmi/UltraTranscribr/.venv/bin/whisper-server"));
        candidates.push(home.join(".local/share/ultratranscribr/bin/whisper-server"));
        candidates.push(home.join(".local/bin/whisper-server"));
    }
    for c in candidates {
        if c.is_file() {
            return Some(c);
        }
    }
    // Check PATH
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(WhisperServerDefaults::SERVER_BINARY_NAME);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn verify_sycl_binary(binary: &Path, project_root: &Path) -> bool {
    let extra_libs = vec![project_root.join(".venv/lib"), project_root.join("lib")];
    let env = build_sycl_env(None, &extra_libs, true);
    let Ok(out) = Command::new("ldd").arg(binary).envs(&env).output() else {
        return false;
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    stdout.contains("libggml-sycl") || stdout.contains("libsycl")
}

struct ServerInstance {
    port: u16,
    process: OwnedProcess,
    log_path: PathBuf,
    log_start_offset: u64,
    vad_enabled: bool,
}

/// Manages one or more SYCL `whisper-server` processes via `suite-process`.
pub struct WhisperBackend {
    project_root: PathBuf,
    logs_dir: PathBuf,
    settings: Mutex<Settings>,
    instances: Mutex<Vec<ServerInstance>>,
    active_users: Mutex<usize>,
    http: reqwest::Client,
}

impl WhisperBackend {
    pub fn new(project_root: PathBuf, logs_dir: PathBuf, settings: Settings) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_default();
        Self {
            project_root,
            logs_dir,
            settings: Mutex::new(settings),
            instances: Mutex::new(Vec::new()),
            active_users: Mutex::new(0),
            http,
        }
    }

    pub fn is_running(&self) -> bool {
        let Ok(mut guard) = self.instances.lock() else {
            return false;
        };
        if guard.is_empty() {
            return false;
        }
        guard
            .iter_mut()
            .all(|inst| matches!(inst.process.try_wait(), Ok(None)))
    }

    pub fn acquire_user(&self) {
        if let Ok(mut u) = self.active_users.lock() {
            *u += 1;
        }
    }

    pub fn release_user(&self) -> usize {
        if let Ok(mut u) = self.active_users.lock() {
            *u = u.saturating_sub(1);
            *u
        } else {
            0
        }
    }

    pub fn active_users(&self) -> usize {
        self.active_users.lock().map(|u| *u).unwrap_or(0)
    }

    pub fn reconfigure(&self, new_settings: Settings) -> Result<(), String> {
        if self.is_running() {
            return Err("Ferma whisper-server prima di riconfigurarlo".to_string());
        }
        if let Ok(mut s) = self.settings.lock() {
            *s = new_settings;
        }
        Ok(())
    }

    pub async fn start(
        &self,
        model_path: &Path,
        vad_model_path: Option<&Path>,
        cancel: CancellationToken,
    ) -> Result<(), String> {
        self.stop();
        let cfg = self
            .settings
            .lock()
            .map_err(|_| "lock poisoned".to_string())?
            .clone();
        let binary = find_whisper_server(&self.project_root)
            .ok_or_else(|| "whisper-server non trovato. Eseguire install.sh.".to_string())?;
        if !verify_sycl_binary(&binary, &self.project_root) {
            return Err(format!(
                "whisper-server non compilato con SYCL: {}",
                binary.display()
            ));
        }

        let use_vad = cfg.vad_filter && vad_model_path.is_some();
        let extra_libs = vec![
            self.project_root.join(".venv/lib"),
            self.project_root.join("lib"),
        ];
        let sycl_env = build_sycl_env(None, &extra_libs, true);
        let count = cfg.backend_instances.clamp(1, 4) as u16;
        let mut spawned = Vec::with_capacity(count as usize);

        for idx in 0..count {
            let port = cfg.server_port + idx;
            let log_path = self.logs_dir.join(if idx == 0 {
                "whisper-server.log".to_string()
            } else {
                format!("whisper-server-{}.log", idx + 1)
            });
            let log_offset = prepare_log_start_offset(&log_path, LOG_MAX_BYTES).unwrap_or(0);

            let mut args = vec![
                "--host".to_string(),
                SyclDefaults::HOST.to_string(),
                "--port".to_string(),
                port.to_string(),
                "-m".to_string(),
                model_path.to_string_lossy().into_owned(),
                "-bs".to_string(),
                cfg.beam_size.to_string(),
                "--convert".to_string(),
            ];
            if use_vad && let Some(vp) = vad_model_path {
                args.push("--vad".to_string());
                args.push("--vad-model".to_string());
                args.push(vp.to_string_lossy().into_owned());
                args.push("--vad-threshold".to_string());
                args.push(format!("{}", SyclDefaults::VAD_THRESHOLD));
                args.push("--vad-min-silence-duration-ms".to_string());
                args.push(cfg.vad_min_silence_ms.to_string());
            }

            let spec = SpawnSpec::new(&binary, args)
                .with_env(sycl_env.clone())
                .with_stdout_log(&log_path);
            let proc = ProcessSpawner::global()
                .spawn(spec)
                .map_err(|e| format!("Avvio whisper-server fallito: {e}"))?;
            spawned.push(ServerInstance {
                port,
                process: proc,
                log_path,
                log_start_offset: log_offset,
                vad_enabled: use_vad,
            });
        }

        // Wait for /health or root on all instances
        let deadline = Instant::now() + Duration::from_secs_f64(SyclDefaults::HEALTH_TIMEOUT_S);
        for inst in &mut spawned {
            let url = format!("http://{}:{}/", SyclDefaults::HOST, inst.port);
            loop {
                if cancel.is_cancelled() {
                    for s in &mut spawned {
                        s.process.stop_and_reap(Duration::from_secs(3));
                    }
                    return Err("Avvio whisper-server annullato".to_string());
                }
                if let Ok(Some(status)) = inst.process.try_wait() {
                    let tail =
                        read_log_tail_from_offset(&inst.log_path, inst.log_start_offset, 2000);
                    for s in &mut spawned {
                        s.process.stop_and_reap(Duration::from_secs(2));
                    }
                    return Err(format!(
                        "whisper-server terminato durante avvio ({status}): {tail}"
                    ));
                }
                if let Ok(resp) = self
                    .http
                    .get(&url)
                    .timeout(Duration::from_secs(2))
                    .send()
                    .await
                    && (resp.status().is_success() || resp.status().as_u16() == 404)
                {
                    break;
                }
                if Instant::now() >= deadline {
                    for s in &mut spawned {
                        s.process.stop_and_reap(Duration::from_secs(3));
                    }
                    return Err("Timeout avvio whisper-server".to_string());
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }

        if let Ok(mut guard) = self.instances.lock() {
            *guard = spawned;
        }
        Ok(())
    }

    pub fn stop(&self) {
        if let Ok(mut guard) = self.instances.lock() {
            for inst in guard.iter_mut() {
                inst.process.stop_and_reap(Duration::from_secs(5));
            }
            guard.clear();
        }
    }

    /// Stops whisper-server ONLY if no other subsystem (e.g. Dictation) is holding a lease (§5.7 #6).
    pub fn stop_if_unused(&self) {
        if self.active_users() == 0 {
            self.stop();
        }
    }

    pub fn server_vad_enabled(&self) -> bool {
        self.instances
            .lock()
            .ok()
            .and_then(|g| g.first().map(|i| i.vad_enabled))
            .unwrap_or(false)
    }

    /// Cancellable `/inference` POST via `reqwest` (never kills server unnecessarily on cancel).
    pub async fn transcribe_wav(
        &self,
        wav_bytes: Vec<u8>,
        language: Option<&str>,
        prompt: Option<&str>,
        verbose: bool,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        let (port, cfg_lang) = {
            let guard = self
                .instances
                .lock()
                .map_err(|_| "lock poisoned".to_string())?;
            let inst = guard
                .first()
                .ok_or_else(|| "whisper-server non in esecuzione".to_string())?;
            let s = self
                .settings
                .lock()
                .map_err(|_| "lock poisoned".to_string())?;
            (inst.port, s.language.clone())
        };

        let lang = language.unwrap_or(&cfg_lang).to_string();
        let mut form = Form::new()
            .part(
                "file",
                Part::bytes(wav_bytes)
                    .file_name("audio.wav")
                    .mime_str("audio/wav")
                    .map_err(|e| e.to_string())?,
            )
            .text("temperature", "0.0")
            .text(
                "response_format",
                if verbose { "verbose_json" } else { "json" },
            )
            .text("language", lang);

        if verbose {
            form = form.text("word_timestamps", "true");
        }
        if let Some(p) = prompt.filter(|s| !s.trim().is_empty()) {
            form = form.text("prompt", p.to_string());
        }

        let url = format!("http://{}:{}/inference", SyclDefaults::HOST, port);
        let req = self.http.post(&url).timeout(timeout).multipart(form).send();

        let resp = tokio::select! {
            _ = cancel.cancelled() => return Err("Trascrizione annullata".to_string()),
            res = req => res.map_err(|e| self.diagnose_failure(e.to_string()))?,
        };
        if !resp.status().is_success() {
            let code = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(format!(
                "Trascrizione fallita: HTTP {code} su /inference: {body}"
            ));
        }
        let body = tokio::select! {
            _ = cancel.cancelled() => return Err("Trascrizione annullata".to_string()),
            res = resp.json::<Value>() => res.map_err(|e| format!("JSON risposta non valido: {e}"))?,
        };
        Ok(body)
    }

    fn diagnose_failure(&self, err: String) -> String {
        if let Ok(mut guard) = self.instances.lock()
            && let Some(inst) = guard.first_mut()
        {
            let tail = read_log_tail_from_offset(&inst.log_path, inst.log_start_offset, 2000);
            let stopped = matches!(inst.process.try_wait(), Ok(Some(_)));
            if stopped
                || tail.contains("UR_RESULT_ERROR")
                || tail.contains("ZE_RESULT_ERROR")
                || tail.contains("Error OP GET_ROWS")
            {
                return format!("Trascrizione fallita: il motore Whisper si è arrestato. {tail}");
            }
        }
        format!("Trascrizione fallita su /inference: {err}")
    }
}

/// Encodes mono 16 kHz PCM16 LE bytes into an in-memory WAV container for `/inference`.
pub fn encode_pcm16_to_wav(pcm16_le: &[u8], sample_rate: u32) -> Vec<u8> {
    let data_len = pcm16_le.len() as u32;
    let byte_rate = sample_rate * 2;
    let mut wav = Vec::with_capacity(44 + pcm16_le.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(pcm16_le);
    wav
}

impl Drop for WhisperBackend {
    fn drop(&mut self) {
        self.stop();
    }
}

#[allow(dead_code)]
fn _arc_check(_: Arc<WhisperBackend>) {}
