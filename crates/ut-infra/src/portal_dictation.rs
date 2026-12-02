//! Native Wayland KDE Dictation integration over D-Bus (`zbus`, zero QtDBus/dbus-next!):
//! - `PortalRegistry::register("com.ultratranscribr.app")` on the SAME connection (1.0 s timeout)
//! - `GlobalShortcutsPortal` (`CreateSession` -> `BindShortcuts` `LOGO+h` -> `Activated`/`Deactivated`)
//! - `RemoteDesktopKeyboardPortal` (`CreateSession` -> `SelectDevices(types=1, persist_mode=2, restore_token)`
//!   -> `Start` -> strict `devices == 1` check -> `NotifyKeyboardKeysym` `Shift+Insert`)
//! - `KlipperClipboard` (`org.kde.klipper` `/klipper` `setClipboardContents`, 500 ms timeout)
//! - `150 ms` release settle + `80 ms` Klipper settle before `Shift+Insert` (§5.7 #6).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::{Mutex, mpsc, oneshot};
use ut_core::constants::{AppMeta, DictationDefaults};
use uuid::Uuid;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream};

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
    Ready,
    Error(String),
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

type ResponseMap = HashMap<String, (u32, HashMap<String, OwnedValue>)>;
type WaiterMap = HashMap<String, oneshot::Sender<(u32, HashMap<String, OwnedValue>)>>;

/// Shared D-Bus session connection with pre-subscribed `Request::Response` early buffer
/// to prevent portal response races.
pub struct PortalHub {
    conn: Connection,
    waiters: Arc<Mutex<WaiterMap>>,
    early: Arc<Mutex<ResponseMap>>,
    gs_session: Arc<Mutex<Option<String>>>,
    rd_session: Arc<Mutex<Option<String>>>,
    rd_restore_token: Arc<Mutex<Option<String>>>,
}

impl std::fmt::Debug for PortalHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortalHub").finish_non_exhaustive()
    }
}

impl PortalHub {
    pub async fn connect(
        initial_restore_token: Option<String>,
        shortcut_tx: mpsc::UnboundedSender<PortalShortcutEvent>,
    ) -> Result<Arc<Self>, String> {
        let conn = Connection::session()
            .await
            .map_err(|e| format!("D-Bus sessione non disponibile: {e}"))?;

        // Subscribe to Request::Response & GlobalShortcuts signals BEFORE calling any portal method
        for rule_str in [
            "type='signal',path_namespace='/org/freedesktop/portal/desktop/request',interface='org.freedesktop.portal.Request',member='Response'",
            "type='signal',path='/org/freedesktop/portal/desktop',interface='org.freedesktop.portal.GlobalShortcuts',member='Activated'",
            "type='signal',path='/org/freedesktop/portal/desktop',interface='org.freedesktop.portal.GlobalShortcuts',member='Deactivated'",
        ] {
            if let Ok(rule) = MatchRule::try_from(rule_str) {
                let _ = conn
                    .call_method(
                        Some("org.freedesktop.DBus"),
                        "/org/freedesktop/DBus",
                        Some("org.freedesktop.DBus"),
                        "AddMatch",
                        &(rule.to_string(),),
                    )
                    .await;
            }
        }

        register_portal_host_app(&conn).await;

        let waiters: Arc<Mutex<WaiterMap>> = Arc::new(Mutex::new(HashMap::new()));
        let early: Arc<Mutex<ResponseMap>> = Arc::new(Mutex::new(HashMap::new()));
        let gs_session: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let rd_session: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let hub = Arc::new(Self {
            conn: conn.clone(),
            waiters: Arc::clone(&waiters),
            early: Arc::clone(&early),
            gs_session: Arc::clone(&gs_session),
            rd_session: Arc::clone(&rd_session),
            rd_restore_token: Arc::new(Mutex::new(initial_restore_token)),
        });

        // Background signal dispatcher
        let mut stream = MessageStream::from(&conn);
        let w_ref = Arc::clone(&waiters);
        let e_ref = Arc::clone(&early);
        let gs_ref = Arc::clone(&gs_session);
        tokio::spawn(async move {
            while let Some(Ok(msg)) = stream.next().await {
                let hdr = msg.header();
                if hdr.message_type() != zbus::message::Type::Signal {
                    continue;
                }
                let iface = hdr.interface().map(|i| i.as_str()).unwrap_or("");
                let member = hdr.member().map(|m| m.as_str()).unwrap_or("");
                let path = hdr.path().map(|p| p.as_str()).unwrap_or("");

                if iface == REQUEST_IFACE && member == "Response" {
                    if let Ok((code, results)) = msg
                        .body()
                        .deserialize::<(u32, HashMap<String, OwnedValue>)>()
                    {
                        if let Some(tx) = w_ref.lock().await.remove(path) {
                            let _ = tx.send((code, results));
                        } else {
                            let mut early_guard = e_ref.lock().await;
                            if early_guard.len() >= 64
                                && let Some(first_k) = early_guard.keys().next().cloned()
                            {
                                early_guard.remove(&first_k);
                            }
                            early_guard.insert(path.to_string(), (code, results));
                        }
                    }
                } else if iface == GLOBAL_SHORTCUTS_IFACE
                    && matches!(member, "Activated" | "Deactivated")
                    && let Ok((sess, shortcut_id, _ts, _opts)) = msg.body().deserialize::<(
                        OwnedObjectPath,
                        String,
                        u64,
                        HashMap<String, OwnedValue>,
                    )>()
                {
                    let active_gs = gs_ref.lock().await.clone();
                    if active_gs.as_deref() == Some(sess.as_str())
                        && shortcut_id == DictationDefaults::SHORTCUT_ID
                    {
                        let ev = if member == "Activated" {
                            PortalShortcutEvent::Pressed
                        } else {
                            PortalShortcutEvent::Released
                        };
                        let _ = shortcut_tx.send(ev);
                    }
                }
            }
        });

        Ok(hub)
    }

    async fn wait_request_response(
        &self,
        predicted_path: &str,
    ) -> Result<(u32, HashMap<String, OwnedValue>), String> {
        if let Some(early) = self.early.lock().await.remove(predicted_path) {
            return Ok(early);
        }
        let (tx, rx) = oneshot::channel();
        self.waiters
            .lock()
            .await
            .insert(predicted_path.to_string(), tx);
        match tokio::time::timeout(Duration::from_secs(60), rx).await {
            Ok(Ok(res)) => Ok(res),
            Ok(Err(_)) => Err("Canale risposta portal chiuso".to_string()),
            Err(_) => {
                self.waiters.lock().await.remove(predicted_path);
                Err("Timeout risposta XDG Portal".to_string())
            }
        }
    }

    /// Starts GlobalShortcuts session and binds `"dictation"` -> `"LOGO+h"`.
    pub async fn start_global_shortcuts(&self) -> Result<(), String> {
        let req_tok = portal_token("ut_gs_req");
        let sess_tok = portal_token("ut_gs_sess");
        let predicted = predicted_request_path(&self.conn, &req_tok)?;

        let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
        opts.insert("handle_token", Value::from(req_tok.as_str()));
        opts.insert("session_handle_token", Value::from(sess_tok.as_str()));

        let wait_fut = self.wait_request_response(&predicted);
        self.conn
            .call_method(
                Some(PORTAL_SERVICE),
                PORTAL_PATH,
                Some(GLOBAL_SHORTCUTS_IFACE),
                "CreateSession",
                &(opts,),
            )
            .await
            .map_err(|e| format!("GlobalShortcuts.CreateSession fallito: {e}"))?;

        let (code, results) = wait_fut.await?;
        if code != 0 {
            return Err(format!("Creazione GlobalShortcuts rifiutata ({code})"));
        }
        let session_handle = extract_string_val(results.get("session_handle"))
            .ok_or_else(|| "GlobalShortcuts non ha restituito una sessione".to_string())?;
        *self.gs_session.lock().await = Some(session_handle.clone());

        // BindShortcuts
        let bind_tok = portal_token("ut_gs_bind");
        let bind_pred = predicted_request_path(&self.conn, &bind_tok)?;
        let mut sc_opts: HashMap<&str, Value<'_>> = HashMap::new();
        sc_opts.insert(
            "description",
            Value::from("Avvia o termina la dettatura globale"),
        );
        sc_opts.insert(
            "preferred_trigger",
            Value::from(DictationDefaults::PREFERRED_TRIGGER),
        );
        let shortcuts: Vec<(&str, HashMap<&str, Value<'_>>)> =
            vec![(DictationDefaults::SHORTCUT_ID, sc_opts)];
        let mut bind_opts: HashMap<&str, Value<'_>> = HashMap::new();
        bind_opts.insert("handle_token", Value::from(bind_tok.as_str()));

        let sess_obj = ObjectPath::try_from(session_handle.as_str())
            .map_err(|e| format!("session_handle non valido: {e}"))?;
        let bind_wait = self.wait_request_response(&bind_pred);
        self.conn
            .call_method(
                Some(PORTAL_SERVICE),
                PORTAL_PATH,
                Some(GLOBAL_SHORTCUTS_IFACE),
                "BindShortcuts",
                &(sess_obj, shortcuts, "", bind_opts),
            )
            .await
            .map_err(|e| format!("GlobalShortcuts.BindShortcuts fallito: {e}"))?;

        let (bcode, _) = bind_wait.await?;
        if bcode != 0 {
            return Err(format!("Binding hotkey globale rifiutato ({bcode})"));
        }
        Ok(())
    }

    /// Ensures RemoteDesktop keyboard-only session (`devices == 1`), returning updated restore token if changed.
    pub async fn ensure_remote_desktop(&self) -> Result<Option<String>, String> {
        if self.rd_session.lock().await.is_some() {
            return Ok(None);
        }

        let req_tok = portal_token("ut_rd_req");
        let sess_tok = portal_token("ut_rd_sess");
        let pred = predicted_request_path(&self.conn, &req_tok)?;
        let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
        opts.insert("handle_token", Value::from(req_tok.as_str()));
        opts.insert("session_handle_token", Value::from(sess_tok.as_str()));

        let wait = self.wait_request_response(&pred);
        self.conn
            .call_method(
                Some(PORTAL_SERVICE),
                PORTAL_PATH,
                Some(REMOTE_DESKTOP_IFACE),
                "CreateSession",
                &(opts,),
            )
            .await
            .map_err(|e| format!("RemoteDesktop.CreateSession: {e}"))?;
        let (code, res) = wait.await?;
        if code != 0 {
            return Err(format!("Creazione RemoteDesktop rifiutata ({code})"));
        }
        let session_handle = extract_string_val(res.get("session_handle"))
            .ok_or_else(|| "RemoteDesktop non ha restituito una sessione".to_string())?;
        let sess_obj = ObjectPath::try_from(session_handle.as_str()).map_err(|e| e.to_string())?;

        // SelectDevices(types=1 [keyboard only], persist_mode=2, restore_token?)
        let dev_tok = portal_token("ut_rd_dev");
        let dev_pred = predicted_request_path(&self.conn, &dev_tok)?;
        let stored_token = self.rd_restore_token.lock().await.clone();
        let mut dev_opts: HashMap<&str, Value<'_>> = HashMap::new();
        dev_opts.insert("handle_token", Value::from(dev_tok.as_str()));
        dev_opts.insert("types", Value::from(KEYBOARD_DEVICE_MASK));
        dev_opts.insert("persist_mode", Value::from(PERSIST_MODE_EXPLICIT));
        if let Some(ref rt) = stored_token
            && !rt.is_empty()
        {
            dev_opts.insert("restore_token", Value::from(rt.as_str()));
        }
        let dev_wait = self.wait_request_response(&dev_pred);
        self.conn
            .call_method(
                Some(PORTAL_SERVICE),
                PORTAL_PATH,
                Some(REMOTE_DESKTOP_IFACE),
                "SelectDevices",
                &(sess_obj.clone(), dev_opts),
            )
            .await
            .map_err(|e| format!("RemoteDesktop.SelectDevices: {e}"))?;
        let (dcode, _) = dev_wait.await?;
        if dcode != 0 {
            return Err(format!(
                "Permesso tastiera RemoteDesktop rifiutato ({dcode})"
            ));
        }

        // Start
        let start_tok = portal_token("ut_rd_start");
        let start_pred = predicted_request_path(&self.conn, &start_tok)?;
        let mut start_opts: HashMap<&str, Value<'_>> = HashMap::new();
        start_opts.insert("handle_token", Value::from(start_tok.as_str()));
        let start_wait = self.wait_request_response(&start_pred);
        self.conn
            .call_method(
                Some(PORTAL_SERVICE),
                PORTAL_PATH,
                Some(REMOTE_DESKTOP_IFACE),
                "Start",
                &(sess_obj, "", start_opts),
            )
            .await
            .map_err(|e| format!("RemoteDesktop.Start: {e}"))?;
        let (scode, sres) = start_wait.await?;
        if scode != 0 {
            return Err(format!("Avvio RemoteDesktop rifiutato ({scode})"));
        }
        let devices = sres
            .get("devices")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        if devices != KEYBOARD_DEVICE_MASK {
            let _ = self.close_session_path(&session_handle).await;
            return Err(format!(
                "RemoteDesktop deve concedere solo la tastiera; dispositivi ricevuti: {devices}"
            ));
        }

        let new_token = extract_string_val(sres.get("restore_token"));
        if let Some(ref nt) = new_token {
            *self.rd_restore_token.lock().await = Some(nt.clone());
        }
        *self.rd_session.lock().await = Some(session_handle);
        Ok(new_token)
    }

    /// Pastes text on Wayland KDE:
    /// 1. Waits `150 ms` if shortcut was just released (physical Meta settle)
    /// 2. Writes text via `org.kde.klipper`
    /// 3. Waits `80 ms` for Klipper -> compositor selection settle
    /// 4. Sends synthetic `Shift+Insert` via `RemoteDesktop.NotifyKeyboardKeysym`
    pub async fn paste_text_wayland(
        &self,
        text: &str,
        after_release: bool,
    ) -> Result<Option<String>, String> {
        let updated_token = self.ensure_remote_desktop().await?;
        if after_release {
            tokio::time::sleep(Duration::from_millis(DictationDefaults::RELEASE_SETTLE_MS)).await;
        }
        set_klipper_clipboard(&self.conn, text).await?;
        tokio::time::sleep(Duration::from_millis(
            DictationDefaults::CLIPBOARD_SETTLE_MS,
        ))
        .await;

        let session_handle = self
            .rd_session
            .lock()
            .await
            .clone()
            .ok_or_else(|| "Sessione RemoteDesktop non pronta".to_string())?;
        let sess_obj = ObjectPath::try_from(session_handle.as_str()).map_err(|e| e.to_string())?;
        let empty_opts: HashMap<&str, Value<'_>> = HashMap::new();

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
                    &(sess_obj.clone(), &empty_opts, keysym, state),
                )
                .await
                .map_err(|e| format!("Invio tasto RemoteDesktop fallito: {e}"))?;
        }
        Ok(updated_token)
    }

    pub async fn close(&self) {
        if let Some(gs) = self.gs_session.lock().await.take() {
            let _ = self.close_session_path(&gs).await;
        }
        if let Some(rd) = self.rd_session.lock().await.take() {
            let _ = self.close_session_path(&rd).await;
        }
    }

    async fn close_session_path(&self, path: &str) -> Result<(), String> {
        let obj = ObjectPath::try_from(path).map_err(|e| e.to_string())?;
        let _ = tokio::time::timeout(
            Duration::from_millis(500),
            self.conn
                .call_method(Some(PORTAL_SERVICE), obj, Some(SESSION_IFACE), "Close", &()),
        )
        .await;
        Ok(())
    }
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
