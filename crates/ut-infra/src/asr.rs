//! SYCL CrispASR server pool (Cohere Transcribe 2) and its cancellable transcription client.
//!
//! One scheduler arbitrates every request across the pool (dictation > Live > batch, with aging).
//! The model and VAD are per-launch server options, so changing them restarts the pool.
//! Closing the HTTP connection cancels a request inside the server.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::multipart::{Form, Part};
use serde_json::Value;
use suite_process::{OwnedProcess, ProcessSpawner, SpawnSpec};
use tokio_util::sync::CancellationToken;
use ut_core::constants::{AsrServerDefaults, DictationDefaults, SyclDefaults};
use ut_core::inference_scheduler::{InferencePriority, InferenceScheduler};
use ut_core::settings::Settings;

use crate::sycl_env::build_asr_sycl_env;

/// OpenAI-compatible endpoint: its verbose JSON carries seconds and word timestamps.
const TRANSCRIPTIONS: &str = "/v1/audio/transcriptions";
const LOG_TAIL_BYTES: u64 = 16 * 1024;
const WARMUP_SAMPLES: usize = 32_000;
const WARMUP_TIMEOUT: Duration = Duration::from_secs(120);

/// Locates the bundled CrispASR program: explicit install dir, project tree, then `PATH`.
pub fn find_asr_server(project_root: &Path) -> Option<PathBuf> {
    let name = AsrServerDefaults::SERVER_BINARY_NAME;
    let mut candidates = vec![
        project_root.join(".venv/bin").join(name),
        project_root.join("libexec").join(name),
    ];
    if let Some(dir) = std::env::var_os("ULTRATRANSCRIBR_INSTALL_DIR").map(PathBuf::from) {
        candidates.push(dir.join(".venv/bin").join(name));
    }
    candidates
        .into_iter()
        .chain(
            std::env::var_os("PATH")
                .iter()
                .flat_map(std::env::split_paths)
                .map(|d| d.join(name)),
        )
        .find(|c| c.is_file())
}

/// Verifies that the binary links SYCL and actually loads with the runtime environment.
pub(crate) fn verify_sycl_binary(binary: &Path, project_root: &Path) -> Result<(), String> {
    let env = build_asr_sycl_env(project_root);
    let linked = Command::new("ldd")
        .arg(binary)
        .envs(&env)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Impossibile verificare CrispASR: {e}"))?;
    let text = String::from_utf8_lossy(&linked.stdout);
    if !text.contains("libggml-sycl") && !text.contains("libsycl") {
        return Err(format!(
            "CrispASR non compilato con SYCL: {}",
            binary.display()
        ));
    }
    Ok(())
}

struct ServerInstance {
    port: u16,
    process: OwnedProcess,
    log_path: PathBuf,
}

struct Pool {
    instances: Vec<ServerInstance>,
    scheduler: Arc<InferenceScheduler<usize>>,
    model_path: PathBuf,
    vad: bool,
}

impl Pool {
    fn is_alive(&mut self) -> bool {
        self.instances
            .iter_mut()
            .all(|i| matches!(i.process.try_wait(), Ok(None)))
    }
}

/// What a caller needs the pool to be running with.
#[derive(Clone)]
pub struct LaunchRequest {
    pub model_path: PathBuf,
    /// `Some` enables VAD with that model.
    pub vad_model_path: Option<PathBuf>,
    /// Accept whatever VAD mode the running server has (dictation, or a File next to it).
    /// The model must match anyway.
    pub preserve_running_mode: bool,
    pub warm_up: bool,
}

pub struct TranscribeRequest<'a> {
    pub wav: Vec<u8>,
    pub language: &'a str,
    pub verbose: bool,
    pub priority: InferencePriority,
    pub timeout: Duration,
}

#[derive(Debug, Clone)]
pub struct Transcription {
    pub body: Value,
    pub queue_wait_ms: f64,
}

impl Transcription {
    pub fn text(&self) -> &str {
        self.body.get("text").and_then(Value::as_str).unwrap_or("")
    }

    pub fn segments(&self) -> Vec<Value> {
        self.body
            .get("segments")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter(|v| v.is_object()).cloned().collect())
            .unwrap_or_default()
    }
}

/// Why the pool could not be brought to the requested state.
#[derive(Debug)]
pub enum AsrError {
    /// Someone else is using a server with another model or VAD mode.
    InUse,
    Failed(String),
}

impl From<String> for AsrError {
    fn from(e: String) -> Self {
        Self::Failed(e)
    }
}

/// Leases waiting for a given model: they never keep the server from switching to it.
type Wanting = Arc<Mutex<HashMap<PathBuf, usize>>>;

/// Counts a subsystem using the server; the XPU workers never stop it under an active user.
pub struct AsrUser {
    users: Arc<AtomicUsize>,
    wants: Option<(Wanting, PathBuf)>,
}

impl Drop for AsrUser {
    fn drop(&mut self) {
        if let Some((wanting, model)) = &self.wants
            && let Ok(mut wanting) = wanting.lock()
            && let Some(count) = wanting.get_mut(model)
        {
            *count -= 1;
            if *count == 0 {
                wanting.remove(model);
            }
        }
        self.users.fetch_sub(1, Ordering::SeqCst);
    }
}

/// When `stop_pool` may stop the server.
enum StopWhen<'a> {
    Always,
    Unused,
    /// Unless a lease other than those waiting for this model uses a live server.
    SwitchingTo(&'a Path),
}

pub struct AsrBackend {
    project_root: PathBuf,
    logs_dir: PathBuf,
    settings: Mutex<Settings>,
    pool: Mutex<Option<Pool>>,
    /// Servers being stopped. Held while reaping: a new pool waits for their port and GPU memory.
    reaping: Mutex<Vec<ServerInstance>>,
    lifecycle: tokio::sync::Mutex<()>,
    users: Arc<AtomicUsize>,
    wanting: Wanting,
    http: reqwest::Client,
    /// Test seam: base URL answering `/inference` without a local process.
    external_url: Option<String>,
}

impl AsrBackend {
    pub fn new(project_root: PathBuf, logs_dir: PathBuf, settings: Settings) -> Self {
        Self {
            project_root,
            logs_dir,
            settings: Mutex::new(settings),
            pool: Mutex::new(None),
            reaping: Mutex::new(Vec::new()),
            lifecycle: tokio::sync::Mutex::new(()),
            users: Arc::new(AtomicUsize::new(0)),
            wanting: Arc::default(),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .no_proxy()
                .build()
                .unwrap_or_default(),
            external_url: None,
        }
    }

    /// A backend talking to an already running server (used by integration tests).
    pub fn external(url: String, settings: Settings) -> Result<Self, String> {
        let mut backend = Self::new(PathBuf::new(), std::env::temp_dir(), settings);
        backend.external_url = Some(url);
        if let Ok(mut pool) = backend.pool.lock() {
            *pool = Some(Pool {
                instances: Vec::new(),
                scheduler: Arc::new(InferenceScheduler::new(
                    vec![0],
                    DictationDefaults::SCHEDULER_AGING_S,
                )?),
                model_path: PathBuf::new(),
                vad: false,
            });
        }
        Ok(backend)
    }

    pub fn is_external(&self) -> bool {
        self.external_url.is_some()
    }

    pub fn is_running(&self) -> bool {
        self.pool
            .lock()
            .ok()
            .is_some_and(|mut p| p.as_mut().is_some_and(Pool::is_alive))
    }

    pub fn server_vad_enabled(&self) -> bool {
        self.pool
            .lock()
            .ok()
            .is_some_and(|p| p.as_ref().is_some_and(|p| p.vad))
    }

    pub fn loaded_model(&self) -> Option<PathBuf> {
        self.pool
            .lock()
            .ok()
            .and_then(|p| p.as_ref().map(|p| p.model_path.clone()))
    }

    /// A lease that takes whatever model is loaded.
    pub fn acquire_user(&self) -> AsrUser {
        self.users.fetch_add(1, Ordering::SeqCst);
        AsrUser {
            users: Arc::clone(&self.users),
            wants: None,
        }
    }

    /// A lease that needs `model_path`: it does not hold the server against a switch to it.
    pub fn acquire_user_for(&self, model_path: PathBuf) -> AsrUser {
        if let Ok(mut wanting) = self.wanting.lock() {
            *wanting.entry(model_path.clone()).or_default() += 1;
        }
        let mut user = self.acquire_user();
        user.wants = Some((Arc::clone(&self.wanting), model_path));
        user
    }

    fn users_wanting(&self, model_path: &Path) -> usize {
        self.wanting
            .lock()
            .map_or(0, |w| w.get(model_path).copied().unwrap_or(0))
    }

    pub fn active_users(&self) -> usize {
        self.users.load(Ordering::SeqCst)
    }

    pub fn reconfigure(&self, settings: Settings) -> Result<(), String> {
        if self.is_running() && !self.is_external() {
            return Err("Ferma il motore di trascrizione prima di riconfigurarlo".to_string());
        }
        if let Ok(mut s) = self.settings.lock() {
            *s = settings;
        }
        Ok(())
    }

    /// Starts the pool, or restarts it when the model or the VAD mode differ. The caller holds
    /// a lease for this model: a restart under any user of another model is refused.
    pub async fn ensure_running(
        &self,
        request: LaunchRequest,
        cancel: CancellationToken,
    ) -> Result<(), AsrError> {
        if self.is_external() {
            return Ok(());
        }
        let _lifecycle = self.lifecycle.lock().await;
        let vad = request.vad_model_path.is_some();
        if self.is_running()
            && self.loaded_model().as_ref() == Some(&request.model_path)
            && (request.preserve_running_mode || self.server_vad_enabled() == vad)
        {
            return Ok(());
        }
        // Checked and stopped under one lock: a lease taken meanwhile either blocks the switch
        // or finds the server already gone.
        if !self.stop_pool(StopWhen::SwitchingTo(&request.model_path))? {
            return Err(AsrError::InUse);
        }
        Ok(self.spawn_pool(&request, cancel).await?)
    }

    async fn spawn_pool(
        &self,
        request: &LaunchRequest,
        cancel: CancellationToken,
    ) -> Result<(), String> {
        let cfg = self.settings_snapshot();
        let binary = find_asr_server(&self.project_root)
            .ok_or_else(|| "CrispASR non trovato. Eseguire install.sh.".to_string())?;
        let (bin, root) = (binary.clone(), self.project_root.clone());
        let env = tokio::task::spawn_blocking(move || {
            verify_sycl_binary(&bin, &root).map(|()| build_asr_sycl_env(&root))
        })
        .await
        .map_err(|e| e.to_string())??;
        std::fs::create_dir_all(&self.logs_dir).map_err(|e| e.to_string())?;

        let mut instances = Vec::new();
        for index in 0..cfg.backend_instances.clamp(1, 4) as u16 {
            let port = cfg.server_port + index;
            let log_path = self.logs_dir.join(match index {
                0 => "crispasr-server.log".to_string(),
                n => format!("crispasr-server-{}.log", n + 1),
            });
            let _ = std::fs::remove_file(&log_path);
            let spec = SpawnSpec::new(&binary, server_args(&cfg, request, port))
                .with_env(env.clone())
                .with_stdout_log(&log_path);
            let process = ProcessSpawner::global()
                .spawn(spec)
                .map_err(|e| format!("Avvio di CrispASR fallito: {e}"))?;
            instances.push(ServerInstance {
                port,
                process,
                log_path,
            });
        }
        // Dropping `instances` on any error below reaps every spawned process.
        for instance in &mut instances {
            self.wait_for_health(instance, &cancel).await?;
        }

        let slots = (0..instances.len()).collect();
        let scheduler = Arc::new(InferenceScheduler::new(
            slots,
            DictationDefaults::SCHEDULER_AGING_S,
        )?);
        if request.warm_up {
            for instance in &instances {
                self.start_warm_up(instance.port, cfg.beam_size);
            }
        }
        if let Ok(mut pool) = self.pool.lock() {
            *pool = Some(Pool {
                instances,
                scheduler,
                model_path: request.model_path.clone(),
                vad: request.vad_model_path.is_some(),
            });
        }
        Ok(())
    }

    async fn wait_for_health(
        &self,
        instance: &mut ServerInstance,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs_f64(SyclDefaults::HEALTH_TIMEOUT_S);
        let url = format!("http://{}:{}/health", SyclDefaults::HOST, instance.port);
        loop {
            if cancel.is_cancelled() {
                return Err("Avvio del motore di trascrizione annullato".to_string());
            }
            if let Ok(Some(status)) = instance.process.try_wait() {
                let detail = native_failure_detail(&instance.log_path);
                return Err(format!(
                    "CrispASR terminato durante l'avvio ({status}) {detail}. Log: {}",
                    instance.log_path.display()
                ));
            }
            let probe = self.http.get(&url).timeout(Duration::from_secs(2)).send();
            if probe.await.is_ok_and(|r| r.status().as_u16() == 200) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("CrispASR non ha risposto al controllo di avvio".to_string());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// One throwaway inference compiles the SYCL kernels (about 8 s for Nano on the Arc iGPU);
    /// real requests queue behind it.
    fn start_warm_up(&self, port: u16, beam_size: u32) {
        let http = self.http.clone();
        let mut seed = 0x2545_F491u32;
        let pcm: Vec<u8> = (0..WARMUP_SAMPLES)
            .flat_map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (((seed & 0xFFFF) as i32 - 32_768) / 100).to_le_bytes()[..2].to_vec()
            })
            .collect();
        tokio::spawn(async move {
            let Ok(part) = wav_part(encode_pcm16_to_wav(&pcm, 16_000)) else {
                return;
            };
            // With a VAD model loaded the server always runs VAD, which would drop the noise
            // before the model: a threshold near zero lets it through. Word timestamps compile
            // the kernels of the verbose path too.
            let form = Form::new()
                .part("file", part)
                .text("temperature", "0.0")
                .text("response_format", "verbose_json")
                .text("timestamp_granularities[]", "word")
                .text("beam_size", beam_size.to_string())
                .text("vad_threshold", "0.01");
            let url = format!("http://{}:{port}{TRANSCRIPTIONS}", SyclDefaults::HOST);
            if let Err(e) = http
                .post(url)
                .timeout(WARMUP_TIMEOUT)
                .multipart(form)
                .send()
                .await
            {
                tracing::info!("Riscaldamento del motore di trascrizione non riuscito: {e}");
            }
        });
    }

    /// Stops and reaps the whole pool; fails if a process survives (the GPU is not free).
    pub fn stop(&self) -> Result<(), String> {
        self.stop_pool(StopWhen::Always).map(|_| ())
    }

    /// Like `stop`, but `false` leaves the server to who is using it. An user acquired before
    /// looking at the server always finds it untouched.
    pub fn stop_unused(&self) -> Result<bool, String> {
        self.stop_pool(StopWhen::Unused)
    }

    fn stop_pool(&self, when: StopWhen<'_>) -> Result<bool, String> {
        if self.is_external() {
            return Ok(!matches!(when, StopWhen::Unused) || self.active_users() == 0);
        }
        let mut reaping = self.reaping.lock().map_err(|_| "lock poisoned")?;
        {
            let mut pool = self.pool.lock().map_err(|_| "lock poisoned")?;
            let blocked = match when {
                StopWhen::Always => false,
                StopWhen::Unused => self.active_users() > 0,
                StopWhen::SwitchingTo(model) => {
                    pool.as_mut().is_some_and(Pool::is_alive)
                        && self.active_users() > self.users_wanting(model)
                }
            };
            if blocked {
                return Ok(false);
            }
            if let Some(pool) = pool.take() {
                pool.scheduler.close();
                reaping.extend(pool.instances);
            }
        }
        for instance in reaping.iter_mut() {
            instance.process.stop_and_reap(Duration::from_secs(3));
        }
        reaping.retain_mut(|i| matches!(i.process.try_wait(), Ok(None)));
        if reaping.is_empty() {
            Ok(true)
        } else {
            Err("Il motore di trascrizione non si è arrestato: cambio interrotto".to_string())
        }
    }

    pub async fn transcribe(
        &self,
        request: TranscribeRequest<'_>,
        cancel: &CancellationToken,
    ) -> Result<Transcription, String> {
        let not_running = || "Motore di trascrizione non in esecuzione".to_string();
        let scheduler = {
            let mut pool = self.pool.lock().map_err(|_| not_running())?;
            let pool = pool.as_mut().ok_or_else(not_running)?;
            if !pool.is_alive() {
                return Err(not_running());
            }
            Arc::clone(&pool.scheduler)
        };
        let queued = {
            let (scheduler, cancel) = (Arc::clone(&scheduler), cancel.clone());
            let priority = request.priority;
            tokio::task::spawn_blocking(move || {
                let (slot, wait) = scheduler.acquire(priority, || cancel.is_cancelled())?;
                Ok::<_, String>((SlotGuard { scheduler, slot }, wait))
            })
            .await
            .map_err(|e| e.to_string())?
        };
        if cancel.is_cancelled() {
            return Err("Trascrizione annullata".to_string());
        }
        let (slot, queue_wait_ms) = queued.map_err(|_| not_running())?;
        let (url, beam_size) = self.endpoint(slot.slot).ok_or_else(not_running)?;

        let mut form = Form::new()
            .part("file", wav_part(request.wav)?)
            .text("temperature", "0.0")
            .text(
                "response_format",
                if request.verbose {
                    "verbose_json"
                } else {
                    "json"
                },
            )
            .text("beam_size", beam_size.to_string());
        // CrispASR detects the language when the field is missing.
        if !request.language.is_empty() && request.language != "auto" {
            form = form.text("language", request.language.to_string());
        }
        if request.verbose {
            form = form.text("timestamp_granularities[]", "word");
        }
        let send = async {
            let response = self
                .http
                .post(format!("{url}{TRANSCRIPTIONS}"))
                .timeout(request.timeout)
                .multipart(form)
                .send()
                .await
                .map_err(|e| self.describe_failure(slot.slot, &e.without_url().to_string()))?;
            let status = response.status();
            if !status.is_success() {
                let body: String = response
                    .text()
                    .await
                    .unwrap_or_default()
                    .chars()
                    .take(500)
                    .collect();
                return Err(format!(
                    "Trascrizione fallita: HTTP {status} su {TRANSCRIPTIONS}: {body}"
                ));
            }
            let raw = response
                .bytes()
                .await
                .map_err(|e| self.describe_failure(slot.slot, &e.without_url().to_string()))?;
            // A multi-byte character may be split across tokens: decode tolerantly.
            serde_json::from_str::<Value>(&String::from_utf8_lossy(&raw))
                .map_err(|e| format!("Risposta del motore di trascrizione non valida: {e}"))
        };
        let body = tokio::select! {
            _ = cancel.cancelled() => return Err("Trascrizione annullata".to_string()),
            r = send => r?,
        };
        Ok(Transcription {
            body,
            queue_wait_ms,
        })
    }

    fn settings_snapshot(&self) -> Settings {
        self.settings.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn endpoint(&self, slot: usize) -> Option<(String, u32)> {
        let beam = self.settings_snapshot().beam_size;
        if let Some(url) = &self.external_url {
            return Some((url.clone(), beam));
        }
        let pool = self.pool.lock().ok()?;
        let port = pool.as_ref()?.instances.get(slot)?.port;
        Some((format!("http://{}:{port}", SyclDefaults::HOST), beam))
    }

    fn describe_failure(&self, slot: usize, err: &str) -> String {
        if let Ok(mut pool) = self.pool.lock()
            && let Some(instance) = pool.as_mut().and_then(|p| p.instances.get_mut(slot))
        {
            let detail = native_failure_detail(&instance.log_path);
            let exited = instance.process.try_wait().ok().flatten();
            if exited.is_some() || !detail.is_empty() {
                let status = exited.map(|s| format!(" ({s})")).unwrap_or_default();
                return format!(
                    "Trascrizione fallita: il motore di trascrizione si è arrestato{status}. {detail} Log: {}",
                    instance.log_path.display()
                );
            }
        }
        format!("Trascrizione fallita su {TRANSCRIPTIONS}: {err}")
    }
}

impl Drop for AsrBackend {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

struct SlotGuard {
    scheduler: Arc<InferenceScheduler<usize>>,
    slot: usize,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.scheduler.release(self.slot);
    }
}

fn server_args(cfg: &Settings, request: &LaunchRequest, port: u16) -> Vec<String> {
    let mut args = vec![
        "--server".to_string(),
        "-m".to_string(),
        request.model_path.to_string_lossy().into_owned(),
        "--port".to_string(),
        port.to_string(),
        "--host".to_string(),
        SyclDefaults::HOST.to_string(),
        "-bs".to_string(),
        cfg.beam_size.to_string(),
    ];
    if let Some(vad) = &request.vad_model_path {
        args.extend([
            "--vad".to_string(),
            "-vm".to_string(),
            vad.to_string_lossy().into_owned(),
            "-vt".to_string(),
            SyclDefaults::VAD_THRESHOLD.to_string(),
            "-vsd".to_string(),
            cfg.vad_min_silence_ms.to_string(),
        ]);
    }
    args
}

fn wav_part(wav: Vec<u8>) -> Result<Part, String> {
    Part::bytes(wav)
        .file_name("audio.wav")
        .mime_str("audio/wav")
        .map_err(|e| e.to_string())
}

fn native_failure_detail(log_path: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(log_path) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = file.seek(SeekFrom::Start(len.saturating_sub(LOG_TAIL_BYTES)));
    let mut raw = Vec::new();
    let _ = file.read_to_end(&mut raw);
    failure_symbols(&String::from_utf8_lossy(&raw))
}

/// Keeps only engine diagnostic symbols: the server log also contains private transcript text.
fn failure_symbols(log: &str) -> String {
    let mut symbols: Vec<String> = Vec::new();
    let mut push = |s: String| {
        if !symbols.contains(&s) {
            symbols.push(s);
        }
    };
    for line in log.lines() {
        for word in line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
            if word.starts_with("UR_RESULT_ERROR_") || word.starts_with("ZE_RESULT_ERROR_") {
                push(word.to_string());
            }
        }
        if let Some(op) = line.trim_start().strip_prefix("Error OP ") {
            let name: String = op
                .chars()
                .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_')
                .collect();
            push(format!("Error OP {name}"));
        }
        if line.contains("bad_alloc") {
            push("bad_alloc".to_string());
        }
        let start = line.trim_start();
        if ["error:", "ggml_", "crispasr"]
            .iter()
            .any(|p| start.starts_with(p))
            && line.to_lowercase().contains("out of memory")
        {
            push("out of memory".to_string());
        }
        if line.contains("PI_ERROR") || line.contains("symbol lookup error") {
            push("errore runtime SYCL".to_string());
        }
    }
    symbols.join(" · ")
}

/// Wraps mono PCM16 LE bytes into an in-memory WAV container.
pub fn encode_pcm16_to_wav(pcm16_le: &[u8], sample_rate: u32) -> Vec<u8> {
    let mut wav = Vec::with_capacity(44 + pcm16_le.len());
    wav.extend_from_slice(&wav_header(pcm16_le.len() as u32, sample_rate));
    wav.extend_from_slice(pcm16_le);
    wav
}

pub fn wav_header(data_len: u32, sample_rate: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + data_len).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&1u16.to_le_bytes());
    h[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    h[28..32].copy_from_slice(&(sample_rate * 2).to_le_bytes());
    h[32..34].copy_from_slice(&2u16.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_len.to_le_bytes());
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch(vad: Option<&str>) -> LaunchRequest {
        LaunchRequest {
            model_path: PathBuf::from("/m/model.gguf"),
            vad_model_path: vad.map(PathBuf::from),
            preserve_running_mode: false,
            warm_up: false,
        }
    }

    #[test]
    fn server_command_matches_the_validated_flags() {
        let cfg = Settings::default();
        let args = server_args(&cfg, &launch(Some("/m/vad.bin")), 8082).join(" ");
        assert!(args.starts_with("--server -m /m/model.gguf --port 8082 --host 127.0.0.1 -bs 1"));
        assert!(args.contains("--vad -vm /m/vad.bin -vt 0.5 -vsd 500"));
        assert!(
            !server_args(&cfg, &launch(None), 8082)
                .join(" ")
                .contains("--vad")
        );
    }

    #[test]
    fn failure_detail_never_contains_transcript_text() {
        let log = "crispasr-server: ieri abbiamo parlato di out-of-scope\n\
                   Error OP GET_ROWS at file\n\
                   level_zero backend failed with UR_RESULT_ERROR_DEVICE_LOST here\n\
                   il paziente Rossi ha out of memory";
        assert_eq!(
            failure_symbols(log),
            "Error OP GET_ROWS · UR_RESULT_ERROR_DEVICE_LOST"
        );
    }

    #[test]
    fn user_lease_is_released_on_drop() {
        let backend = AsrBackend::new(PathBuf::new(), std::env::temp_dir(), Settings::default());
        let a = backend.acquire_user();
        let b = backend.acquire_user();
        assert_eq!(backend.active_users(), 2);
        drop(a);
        drop(b);
        assert_eq!(backend.active_users(), 0);
    }

    #[test]
    fn only_leases_for_the_same_model_ignore_a_switch_to_it() {
        let backend = AsrBackend::new(PathBuf::new(), std::env::temp_dir(), Settings::default());
        let (full, nano) = (PathBuf::from("/m/full.gguf"), PathBuf::from("/m/nano.gguf"));
        let live = backend.acquire_user_for(full.clone());
        let file = backend.acquire_user_for(full.clone());
        let dictation = backend.acquire_user();
        assert_eq!(backend.users_wanting(&full), 2);
        assert_eq!(backend.users_wanting(&nano), 0);
        assert_eq!(backend.active_users(), 3);
        drop((live, dictation));
        assert_eq!(backend.users_wanting(&full), 1);
        drop(file);
        assert_eq!(backend.users_wanting(&full), 0);
        assert!(backend.wanting.lock().unwrap().is_empty());
        assert!(
            backend.stop_pool(StopWhen::SwitchingTo(&nano)).unwrap(),
            "no pool to keep"
        );
    }
}
