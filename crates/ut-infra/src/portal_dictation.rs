//! Wayland dictation over XDG portals: global shortcut, keyboard permission and text insertion.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use tokio::sync::{Mutex, mpsc, oneshot};
use ut_core::constants::{AppMeta, DictationDefaults};
use uuid::Uuid;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MessageStream};

const PORTAL_SERVICE: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const REGISTRY_IFACE: &str = "org.freedesktop.host.portal.Registry";
const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
const SESSION_IFACE: &str = "org.freedesktop.portal.Session";
const GLOBAL_SHORTCUTS_IFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
const REMOTE_DESKTOP_IFACE: &str = "org.freedesktop.portal.RemoteDesktop";

const KEYBOARD_DEVICE_MASK: u32 = 1;
const PERSIST_MODE_EXPLICIT: u32 = 2;
const KEY_RELEASED: u32 = 0;
const KEY_PRESSED: u32 = 1;
const XK_SHIFT_L: i32 = 0xFFE1;
const XK_INSERT: i32 = 0xFF63;

#[derive(Debug, Clone)]
pub enum PortalShortcutEvent {
    Pressed,
    Released,
    /// The desktop closed the shortcut session: a pending press will never be released.
    Lost,
}

fn portal_token(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::new_v4().simple())
}

fn predicted_request_path(conn: &Connection, handle_token: &str) -> Result<String, String> {
    let unique = conn
        .unique_name()
        .ok_or_else(|| "Nome univoco D-Bus non disponibile".to_string())?;
    let sender = unique.as_str().trim_start_matches(':').replace('.', "_");
    Ok(format!(
        "/org/freedesktop/portal/desktop/request/{sender}/{handle_token}"
    ))
}

/// Best-effort `org.freedesktop.host.portal.Registry.Register(app_id, {})` (1.0 s timeout).
pub async fn register_portal_host_app(conn: &Connection) {
    let opts: HashMap<&str, Value<'_>> = HashMap::new();
    let body = (AppMeta::ID, opts);
    let call = conn.call_method(
        Some(PORTAL_SERVICE),
        PORTAL_PATH,
        Some(REGISTRY_IFACE),
        "Register",
        &body,
    );
    match tokio::time::timeout(Duration::from_secs(1), call).await {
        Ok(Ok(_)) => tracing::info!("Portal Registry registrato: {}", AppMeta::ID),
        Ok(Err(e)) => tracing::info!("Portal Registry non applicato: {e}"),
        Err(_) => tracing::info!("Portal Registry timeout (1s)"),
    }
}

/// Writes text to KDE Klipper via `org.kde.klipper /klipper setClipboardContents` (500 ms timeout).
/// Never restores the previous clipboard entry on Wayland (§5.7 #6).
pub async fn set_klipper_clipboard(conn: &Connection, text: &str) -> Result<(), String> {
    let body = (text,);
    let call = conn.call_method(
        Some("org.kde.klipper"),
        "/klipper",
        Some("org.kde.klipper.klipper"),
        "setClipboardContents",
        &body,
    );
    match tokio::time::timeout(
        Duration::from_millis(DictationDefaults::KLIPPER_TIMEOUT_MS),
        call,
    )
    .await
    {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(format!("Klipper: {e}")),
        Err(_) => Err("Timeout Klipper (500 ms)".to_string()),
    }
}

type Reply = (u32, HashMap<String, OwnedValue>);
type Waiters = Mutex<HashMap<String, oneshot::Sender<Reply>>>;

/// Permission dialogs wait for the user.
const DIALOG_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Default)]
struct PortalState {
    waiters: Waiters,
    shortcuts_session: Mutex<Option<String>>,
    remote_session: Mutex<Option<String>>,
}

/// Session-bus connection shared by the shortcut and the keyboard portals.
pub struct PortalHub {
    conn: Connection,
    state: Arc<PortalState>,
    restore_token: Mutex<Option<String>>,
}

impl std::fmt::Debug for PortalHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortalHub").finish_non_exhaustive()
    }
}

impl PortalHub {
    pub async fn connect(
        restore_token: Option<String>,
        events: mpsc::UnboundedSender<PortalShortcutEvent>,
    ) -> Result<Arc<Self>, String> {
        let conn = Connection::session()
            .await
            .map_err(|e| format!("D-Bus sessione non disponibile: {e}"))?;
        // Subscribed before any portal call, so no signal can be missed.
        for rule in [
            "type='signal',interface='org.freedesktop.portal.Request',member='Response'",
            "type='signal',interface='org.freedesktop.portal.Session',member='Closed'",
            "type='signal',path='/org/freedesktop/portal/desktop',interface='org.freedesktop.portal.GlobalShortcuts'",
        ] {
            conn.call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "AddMatch",
                &(rule,),
            )
            .await
            .map_err(|e| format!("Sottoscrizione ai segnali del portal fallita: {e}"))?;
        }
        let state = Arc::new(PortalState::default());
        let stream = MessageStream::from(&conn);
        tokio::spawn(dispatch_signals(stream, Arc::clone(&state), events));
        register_portal_host_app(&conn).await;
        Ok(Arc::new(Self {
            conn,
            state,
            restore_token: Mutex::new(restore_token.filter(|t| !t.is_empty())),
        }))
    }

    /// One portal request: the waiter is registered before the call can be answered.
    async fn request<B>(
        &self,
        interface: &str,
        method: &str,
        label: &str,
        body: impl FnOnce(&str) -> B,
    ) -> Result<HashMap<String, OwnedValue>, String>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        let handle = portal_token("ut_req");
        let path = predicted_request_path(&self.conn, &handle)?;
        let (tx, rx) = oneshot::channel();
        self.state.waiters.lock().await.insert(path.clone(), tx);
        let called = self
            .conn
            .call_method(
                Some(PORTAL_SERVICE),
                PORTAL_PATH,
                Some(interface),
                method,
                &body(&handle),
            )
            .await;
        let reply = match called {
            Err(e) => Err(format!("{label}: {e}")),
            Ok(_) => match tokio::time::timeout(DIALOG_TIMEOUT, rx).await {
                Ok(Ok((0, results))) => Ok(results),
                Ok(Ok((1, _))) => Err(format!("{label}: richiesta rifiutata")),
                Ok(Ok((code, _))) => Err(format!("{label}: richiesta non riuscita ({code})")),
                Ok(Err(_)) => Err(format!("{label}: connessione al portal chiusa")),
                Err(_) => Err(format!("{label}: nessuna risposta")),
            },
        };
        self.state.waiters.lock().await.remove(&path);
        reply
    }

    /// Registers the dictation shortcut; the desktop owns the actual key binding.
    pub async fn start_global_shortcuts(&self) -> Result<(), String> {
        let session_token = portal_token("ut_gs");
        let results = self
            .request(
                GLOBAL_SHORTCUTS_IFACE,
                "CreateSession",
                "Scorciatoia globale",
                |handle| {
                    (HashMap::from([
                        ("handle_token", Value::from(handle.to_string())),
                        ("session_handle_token", Value::from(session_token)),
                    ]),)
                },
            )
            .await?;
        let session = session_handle(&results)?;
        *self.state.shortcuts_session.lock().await = Some(session.as_str().to_string());
        let bound = self
            .request(
                GLOBAL_SHORTCUTS_IFACE,
                "BindShortcuts",
                "Scorciatoia globale",
                |handle| {
                    let shortcut = HashMap::from([
                        (
                            "description",
                            Value::from("Avvia o termina la dettatura globale"),
                        ),
                        (
                            "preferred_trigger",
                            Value::from(DictationDefaults::PREFERRED_TRIGGER),
                        ),
                    ]);
                    (
                        session,
                        vec![(DictationDefaults::SHORTCUT_ID, shortcut)],
                        "",
                        HashMap::from([("handle_token", Value::from(handle.to_string()))]),
                    )
                },
            )
            .await;
        if let Err(e) = bound {
            self.close_shortcuts().await;
            return Err(e);
        }
        Ok(())
    }

    /// Opens the keyboard-only RemoteDesktop session if needed. A failure with a saved permission
    /// forgets it, so that the next attempt asks the user again.
    async fn ensure_remote_desktop(&self) -> Result<TokenChange, String> {
        if self.state.remote_session.lock().await.is_some() {
            return Ok(TokenChange::Unchanged);
        }
        let saved = self.restore_token.lock().await.clone();
        match self.open_remote_desktop(saved.clone()).await {
            Ok(token) if token.is_some() && token != saved => {
                *self.restore_token.lock().await = token.clone();
                Ok(TokenChange::Changed(token))
            }
            Ok(_) => Ok(TokenChange::Unchanged),
            Err(e) => {
                self.close_remote().await;
                if saved.is_some() {
                    *self.restore_token.lock().await = None;
                    return match self.open_remote_desktop(None).await {
                        Ok(token) => {
                            *self.restore_token.lock().await = token.clone();
                            Ok(TokenChange::Changed(token))
                        }
                        Err(retry) => {
                            self.close_remote().await;
                            Err(retry)
                        }
                    };
                }
                Err(e)
            }
        }
    }

    async fn open_remote_desktop(&self, saved: Option<String>) -> Result<Option<String>, String> {
        const LABEL: &str = "Permesso tastiera";
        let session_token = portal_token("ut_rd");
        let results = self
            .request(REMOTE_DESKTOP_IFACE, "CreateSession", LABEL, |handle| {
                (HashMap::from([
                    ("handle_token", Value::from(handle.to_string())),
                    ("session_handle_token", Value::from(session_token)),
                ]),)
            })
            .await?;
        let session = session_handle(&results)?;
        let path = session.as_str().to_string();
        let opened = async {
            let target = session.clone();
            self.request(REMOTE_DESKTOP_IFACE, "SelectDevices", LABEL, |handle| {
                let mut options = HashMap::from([
                    ("handle_token", Value::from(handle.to_string())),
                    ("types", Value::from(KEYBOARD_DEVICE_MASK)),
                    ("persist_mode", Value::from(PERSIST_MODE_EXPLICIT)),
                ]);
                if let Some(token) = saved {
                    options.insert("restore_token", Value::from(token));
                }
                (target, options)
            })
            .await?;
            let started = self
                .request(REMOTE_DESKTOP_IFACE, "Start", LABEL, |handle| {
                    (
                        session,
                        "",
                        HashMap::from([("handle_token", Value::from(handle.to_string()))]),
                    )
                })
                .await?;
            let devices = started
                .get("devices")
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            if devices != KEYBOARD_DEVICE_MASK {
                return Err(format!(
                    "{LABEL}: serve solo la tastiera, dispositivi concessi: {devices}"
                ));
            }
            Ok(extract_string_val(started.get("restore_token")).filter(|t| !t.is_empty()))
        }
        .await;
        match opened {
            Ok(token) => {
                *self.state.remote_session.lock().await = Some(path);
                Ok(token)
            }
            Err(e) => {
                self.close_session_path(&path).await;
                Err(e)
            }
        }
    }

    /// Sends Shift+Insert to the focused application.
    async fn send_paste_shortcut(&self) -> Result<(), String> {
        let session = self
            .state
            .remote_session
            .lock()
            .await
            .clone()
            .ok_or_else(|| "Permesso tastiera non attivo".to_string())?;
        let session = ObjectPath::try_from(session.as_str()).map_err(|e| e.to_string())?;
        let options: HashMap<&str, Value<'_>> = HashMap::new();
        for (keysym, state) in [
            (XK_SHIFT_L, KEY_PRESSED),
            (XK_INSERT, KEY_PRESSED),
            (XK_INSERT, KEY_RELEASED),
            (XK_SHIFT_L, KEY_RELEASED),
        ] {
            self.conn
                .call_method(
                    Some(PORTAL_SERVICE),
                    PORTAL_PATH,
                    Some(REMOTE_DESKTOP_IFACE),
                    "NotifyKeyboardKeysym",
                    &(&session, &options, keysym, state),
                )
                .await
                .map_err(|e| format!("Invio tasto fallito: {e}"))?;
        }
        Ok(())
    }

    async fn close_shortcuts(&self) {
        let session = self.state.shortcuts_session.lock().await.take();
        if let Some(path) = session {
            self.close_session_path(&path).await;
        }
    }

    async fn close_remote(&self) {
        let session = self.state.remote_session.lock().await.take();
        if let Some(path) = session {
            self.close_session_path(&path).await;
        }
    }

    pub async fn close(&self) {
        self.close_shortcuts().await;
        self.close_remote().await;
    }

    async fn close_session_path(&self, path: &str) {
        let Ok(path) = ObjectPath::try_from(path) else {
            return;
        };
        let call = self.conn.call_method(
            Some(PORTAL_SERVICE),
            path,
            Some(SESSION_IFACE),
            "Close",
            &(),
        );
        let _ = tokio::time::timeout(Duration::from_millis(500), call).await;
    }
}

#[derive(Debug, PartialEq)]
enum TokenChange {
    Unchanged,
    Changed(Option<String>),
}

fn session_handle(results: &HashMap<String, OwnedValue>) -> Result<ObjectPath<'static>, String> {
    extract_string_val(results.get("session_handle"))
        .and_then(|path| ObjectPath::try_from(path).ok())
        .ok_or_else(|| "Il portal non ha restituito una sessione".to_string())
}

async fn dispatch_signals(
    mut stream: MessageStream,
    state: Arc<PortalState>,
    events: mpsc::UnboundedSender<PortalShortcutEvent>,
) {
    while let Some(Ok(msg)) = stream.next().await {
        let header = msg.header();
        if header.message_type() != zbus::message::Type::Signal {
            continue;
        }
        let interface = header.interface().map(|i| i.as_str()).unwrap_or("");
        let member = header.member().map(|m| m.as_str()).unwrap_or("");
        let path = header.path().map(|p| p.as_str()).unwrap_or("");
        match (interface, member) {
            (REQUEST_IFACE, "Response") => {
                if let Ok(reply) = msg.body().deserialize::<Reply>()
                    && let Some(waiter) = state.waiters.lock().await.remove(path)
                {
                    let _ = waiter.send(reply);
                }
            }
            (SESSION_IFACE, "Closed") => {
                let mut remote = state.remote_session.lock().await;
                if remote.as_deref() == Some(path) {
                    *remote = None;
                }
                drop(remote);
                let mut shortcuts = state.shortcuts_session.lock().await;
                if shortcuts.as_deref() == Some(path) {
                    *shortcuts = None;
                    let _ = events.send(PortalShortcutEvent::Lost);
                }
            }
            (GLOBAL_SHORTCUTS_IFACE, "Activated" | "Deactivated") => {
                let Ok((session, shortcut, _, _)) =
                    msg.body()
                        .deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>(
                        )
                else {
                    continue;
                };
                let active = state.shortcuts_session.lock().await.clone();
                if active.as_deref() == Some(session.as_str())
                    && shortcut == DictationDefaults::SHORTCUT_ID
                {
                    let _ = events.send(if member == "Activated" {
                        PortalShortcutEvent::Pressed
                    } else {
                        PortalShortcutEvent::Released
                    });
                }
            }
            _ => {}
        }
    }
    let _ = events.send(PortalShortcutEvent::Lost);
}

fn extract_string_val(val: Option<&OwnedValue>) -> Option<String> {
    let v = val?;
    if let Ok(s) = <&str>::try_from(v) {
        return Some(s.to_string());
    }
    if let Ok(p) = <&ObjectPath<'_>>::try_from(v) {
        return Some(p.as_str().to_string());
    }
    None
}

// ---- Text insertion ----

/// Safety net if the portal never reports the shortcut release.
const MAX_HOLD: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, PartialEq)]
pub enum InjectorEvent {
    Inserted(String),
    Error(String),
    /// New keyboard permission token to store (`None` forgets it).
    Token(Option<String>),
}

enum InjectorCommand {
    BeginSession,
    Held(bool),
    Insert(String),
}

/// Inserts dictated text into the focused application, one paste at a time and never while the
/// user still holds the shortcut keys.
#[derive(Clone)]
pub struct TextInjector {
    commands: mpsc::UnboundedSender<InjectorCommand>,
}

impl std::fmt::Debug for TextInjector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextInjector").finish_non_exhaustive()
    }
}

impl TextInjector {
    pub fn spawn(hub: Arc<PortalHub>, events: mpsc::UnboundedSender<InjectorEvent>) -> Self {
        let (commands, inbox) = mpsc::unbounded_channel();
        let worker = InjectorWorker {
            target: hub,
            inbox,
            events,
            queue: String::new(),
            failed: String::new(),
            held_until: None,
            prepare: false,
        };
        tokio::spawn(worker.run());
        Self { commands }
    }

    /// Asks for the permission early; what is still queued from the previous dictation is kept.
    pub fn begin_session(&self) {
        let _ = self.commands.send(InjectorCommand::BeginSession);
    }

    pub fn set_shortcut_held(&self, held: bool) {
        let _ = self.commands.send(InjectorCommand::Held(held));
    }

    pub fn insert(&self, text: &str) {
        let _ = self
            .commands
            .send(InjectorCommand::Insert(text.to_string()));
    }
}

/// Where the worker sends text; the portal in production, a recorder in tests.
trait PasteTarget: Send + Sync + 'static {
    fn prepare(&self) -> impl Future<Output = Result<TokenChange, String>> + Send;
    fn set_clipboard(&self, text: &str) -> impl Future<Output = Result<(), String>> + Send;
    fn paste(&self) -> impl Future<Output = Result<(), String>> + Send;
    fn reset(&self) -> impl Future<Output = ()> + Send;
}

impl PasteTarget for Arc<PortalHub> {
    async fn prepare(&self) -> Result<TokenChange, String> {
        self.ensure_remote_desktop().await
    }

    async fn set_clipboard(&self, text: &str) -> Result<(), String> {
        set_klipper_clipboard(&self.conn, text).await
    }

    async fn paste(&self) -> Result<(), String> {
        self.send_paste_shortcut().await
    }

    async fn reset(&self) {
        self.close_remote().await;
    }
}

struct InjectorWorker<T> {
    target: T,
    inbox: mpsc::UnboundedReceiver<InjectorCommand>,
    events: mpsc::UnboundedSender<InjectorEvent>,
    /// Text not pasted yet.
    queue: String,
    /// Text of the session left in the clipboard because it could not be pasted.
    failed: String,
    held_until: Option<Instant>,
    prepare: bool,
}

impl<T: PasteTarget> InjectorWorker<T> {
    async fn run(mut self) {
        loop {
            if std::mem::take(&mut self.prepare)
                && let Err(e) = self.ensure_ready().await
            {
                self.report(e);
            }
            if !self.wait_released().await {
                return;
            }
            if self.queue.is_empty() {
                match self.inbox.recv().await {
                    Some(command) => self.apply(command),
                    None => return,
                }
                continue;
            }
            let text = std::mem::take(&mut self.queue);
            self.insert(text).await;
        }
    }

    fn apply(&mut self, command: InjectorCommand) {
        match command {
            InjectorCommand::BeginSession => {
                self.prepare = true;
                self.failed.clear();
            }
            InjectorCommand::Held(true) => self.held_until = Some(Instant::now() + MAX_HOLD),
            // The modifiers need a moment to be released, or the target sees Meta+Shift+Insert.
            InjectorCommand::Held(false) => {
                self.held_until = Some(
                    Instant::now() + Duration::from_millis(DictationDefaults::RELEASE_SETTLE_MS),
                );
            }
            InjectorCommand::Insert(text) => self.queue.push_str(&text),
        }
    }

    /// Applies pending commands and waits while the shortcut is held; `false` when closed.
    async fn wait_released(&mut self) -> bool {
        loop {
            while let Ok(command) = self.inbox.try_recv() {
                self.apply(command);
            }
            let Some(until) = self.held_until else {
                return true;
            };
            tokio::select! {
                command = self.inbox.recv() => match command {
                    Some(command) => self.apply(command),
                    None => return false,
                },
                () = tokio::time::sleep_until(until.into()) => self.held_until = None,
            }
        }
    }

    async fn ensure_ready(&self) -> Result<(), String> {
        if let TokenChange::Changed(token) = self.target.prepare().await? {
            let _ = self.events.send(InjectorEvent::Token(token));
        }
        Ok(())
    }

    async fn insert(&mut self, text: String) {
        let result = match self.ensure_ready().await {
            Ok(()) => self.paste(&text).await,
            Err(e) => Err(e),
        };
        match result {
            Ok(true) => {
                let _ = self.events.send(InjectorEvent::Inserted(text));
                tokio::time::sleep(Duration::from_millis(DictationDefaults::PASTE_SETTLE_MS)).await;
            }
            Ok(false) => {}
            Err(e) => {
                self.target.reset().await;
                while let Ok(command) = self.inbox.try_recv() {
                    self.apply(command);
                }
                // Nothing dictated is lost: what could not be pasted stays in the clipboard.
                self.failed.push_str(&text);
                self.failed.push_str(&std::mem::take(&mut self.queue));
                let hint = match self.target.set_clipboard(self.failed.trim_start()).await {
                    Ok(()) => " Il testo è negli appunti.",
                    Err(_) => "",
                };
                self.report(format!("Inserimento non riuscito: {e}.{hint}"));
            }
        }
    }

    /// `false` when the application is closing.
    async fn paste(&mut self, text: &str) -> Result<bool, String> {
        self.target.set_clipboard(text).await?;
        tokio::time::sleep(Duration::from_millis(
            DictationDefaults::CLIPBOARD_SETTLE_MS,
        ))
        .await;
        if !self.wait_released().await {
            return Ok(false);
        }
        let timeout = Duration::from_millis(DictationDefaults::PASTE_TIMEOUT_MS);
        tokio::time::timeout(timeout, self.target.paste())
            .await
            .unwrap_or_else(|_| Err("incolla non confermato dal desktop".to_string()))?;
        Ok(true)
    }

    fn report(&self, message: String) {
        tracing::error!("Dettatura: {message}");
        let _ = self.events.send(InjectorEvent::Error(message));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    const READ_DELAY: Duration = Duration::from_millis(200);

    #[derive(Default)]
    struct Recorder {
        clipboard: StdMutex<String>,
        pasted: StdMutex<Vec<String>>,
        fail: bool,
    }

    impl PasteTarget for Arc<Recorder> {
        async fn prepare(&self) -> Result<TokenChange, String> {
            Ok(TokenChange::Unchanged)
        }
        async fn set_clipboard(&self, text: &str) -> Result<(), String> {
            *self.clipboard.lock().unwrap() = text.to_string();
            Ok(())
        }
        async fn paste(&self) -> Result<(), String> {
            if self.fail {
                tokio::time::sleep(READ_DELAY).await;
                return Err("portal assente".to_string());
            }
            // An application reads the clipboard some time after the keys.
            let target = Arc::clone(self);
            tokio::spawn(async move {
                tokio::time::sleep(READ_DELAY).await;
                let text = target.clipboard.lock().unwrap().clone();
                target.pasted.lock().unwrap().push(text);
            });
            Ok(())
        }
        async fn reset(&self) {}
    }

    fn start(target: &Arc<Recorder>) -> (TextInjector, mpsc::UnboundedReceiver<InjectorEvent>) {
        let (commands, inbox) = mpsc::unbounded_channel();
        let (events, received) = mpsc::unbounded_channel();
        let worker = InjectorWorker {
            target: Arc::clone(target),
            inbox,
            events,
            queue: String::new(),
            failed: String::new(),
            held_until: None,
            prepare: false,
        };
        tokio::spawn(worker.run());
        (TextInjector { commands }, received)
    }

    #[tokio::test]
    async fn fragments_wait_for_the_shortcut_release_and_keep_order() {
        let target = Arc::new(Recorder::default());
        let (injector, mut events) = start(&target);
        injector.set_shortcut_held(true);
        injector.insert("uno");
        injector.insert(" due");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(target.pasted.lock().unwrap().is_empty());
        injector.set_shortcut_held(false);
        assert_eq!(
            events.recv().await,
            Some(InjectorEvent::Inserted("uno due".to_string()))
        );
        tokio::time::sleep(READ_DELAY * 2).await;
        assert_eq!(*target.pasted.lock().unwrap(), ["uno due"]);
    }

    #[tokio::test]
    async fn a_paste_is_read_before_the_next_one_replaces_it() {
        let target = Arc::new(Recorder::default());
        let (injector, mut events) = start(&target);
        injector.insert("uno");
        let inserted = events.recv().await;
        assert_eq!(inserted, Some(InjectorEvent::Inserted("uno".to_string())));
        injector.insert(" due");
        injector.insert(" tre");
        let inserted = events.recv().await;
        assert_eq!(
            inserted,
            Some(InjectorEvent::Inserted(" due tre".to_string()))
        );
        tokio::time::sleep(READ_DELAY * 2).await;
        assert_eq!(*target.pasted.lock().unwrap(), ["uno", " due tre"]);
    }

    #[tokio::test]
    async fn a_new_session_keeps_the_text_not_typed_yet() {
        let target = Arc::new(Recorder::default());
        let (injector, mut events) = start(&target);
        injector.set_shortcut_held(true);
        injector.insert("vecchio ");
        injector.begin_session();
        injector.insert("nuovo");
        injector.set_shortcut_held(false);
        assert_eq!(
            events.recv().await,
            Some(InjectorEvent::Inserted("vecchio nuovo".to_string()))
        );
    }

    #[tokio::test]
    async fn a_failed_paste_leaves_all_the_text_in_the_clipboard() {
        let target = Arc::new(Recorder {
            fail: true,
            ..Default::default()
        });
        let (injector, mut events) = start(&target);
        injector.insert("ciao");
        injector.insert(" mondo");
        // One more fragment arrives while the paste is failing.
        let failing =
            Duration::from_millis(DictationDefaults::CLIPBOARD_SETTLE_MS) + READ_DELAY / 2;
        tokio::time::sleep(failing).await;
        injector.insert(" intero");
        let Some(InjectorEvent::Error(message)) = events.recv().await else {
            panic!("atteso un errore");
        };
        assert!(message.contains("appunti"));
        assert_eq!(*target.clipboard.lock().unwrap(), "ciao mondo intero");

        injector.insert(" ancora");
        events.recv().await;
        assert_eq!(
            *target.clipboard.lock().unwrap(),
            "ciao mondo intero ancora"
        );
    }
}
