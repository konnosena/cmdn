//! Lets a phone view and type into cmdn's terminals over the user's tailnet.
//! Off by default: nothing listens until the user turns it on.

mod assets;
mod auth;
mod passkey;
mod peer;
mod push;
mod server;
mod tailscale;
mod unlock;
mod web;
mod webauthn;

use std::{
    collections::HashMap,
    fs,
    io::Write,
    net::Ipv4Addr,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use qrcode::{QrCode, render::svg};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::State;
use tokio::sync::{Notify, broadcast};

use crate::{
    Workspace,
    sessions::{self, Session, Tool},
    terminal::{Owner, PaneActivity, Shell, TerminalEvent, Terminals},
};
use auth::{PairError, Pairing};
use push::Vapid;
use tailscale::{HTTPS_PORT, Node, Serve, TailscaleState};
use unlock::Unlock;

pub const PORT: u16 = 47823;
const CONFIG_FILE: &str = "remote.json";
/// The user is at the PC if it had input this recently, so no push is sent.
const PUSH_IDLE: Duration = Duration::from_secs(60);
const PUSH_INTERVAL: Duration = Duration::from_secs(10);
const SEEN_INTERVAL: u64 = 60_000;
const RETRY_FIRST: Duration = Duration::from_secs(5);
const RETRY_INTERVAL: Duration = Duration::from_secs(30);
const DAY: u64 = 24 * 60 * 60 * 1000;
const DEFAULT_EXPIRY: Option<u32> = Some(30);
const EXPIRY_CHOICES: [u32; 3] = [7, 30, 90];
const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// How long a redeemed pairing code leaves to register the passkey.
const TICKET_LIFETIME: Duration = Duration::from_secs(10 * 60);
const MAX_PUSH: usize = 5;
/// The most sessions sent to the phone or the Android app, the newest.
const MAX_SESSIONS: usize = 1000;

/// Lists this PC's sessions; tests give their own.
pub type SessionSource = Arc<dyn Fn() -> Vec<Session> + Send + Sync>;

/// How long to wait before starting again after attempt number `attempt`
/// failed, or `None` when starting again is not wanted.
fn retry_delay(
    enabled: bool,
    running: bool,
    closing: bool,
    tailscale: TailscaleState,
    attempt: u32,
) -> Option<Duration> {
    if !enabled || running || closing || tailscale == TailscaleState::Missing {
        return None;
    }
    Some(if attempt == 0 {
        RETRY_FIRST
    } else {
        RETRY_INTERVAL
    })
}

pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;
/// Shows a Windows notification with this text.
pub type Toast = Arc<dyn Fn(String) + Send + Sync>;

fn default_expiry() -> Option<u32> {
    DEFAULT_EXPIRY
}

// Settings from earlier builds may carry `security`; it is ignored.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    #[serde(default)]
    enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vapid: Option<String>,
    /// Days without use after which a device is removed; `None` keeps it.
    #[serde(default = "default_expiry")]
    expiry_days: Option<u32>,
    #[serde(default)]
    devices: Vec<Device>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            vapid: None,
            expiry_days: DEFAULT_EXPIRY,
            devices: Vec::new(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    id: String,
    name: String,
    created: u64,
    last_seen: u64,
    /// One per browser on the phone (Safari and the home-screen app differ).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    push_subscriptions: Vec<Value>,
    /// Always present; devices from earlier builds without one are dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    passkey: Option<StoredPasskey>,
}

/// A phone that redeemed a pairing code but has no passkey yet. It lives in
/// memory only and disappears when its ticket expires.
struct Pending {
    id: String,
    name: String,
    created: u64,
    ticket_hash: String,
    expires: Instant,
    /// Milliseconds since the Unix epoch.
    expires_at: u64,
}

impl Device {
    fn expires_at(&self, days: Option<u32>) -> Option<u64> {
        days.map(|days| self.last_seen.saturating_add(u64::from(days) * DAY))
    }

    fn expired(&self, days: Option<u32>, now: u64) -> bool {
        self.expires_at(days).is_some_and(|expires| now > expires)
    }
}

/// The device's passkey; binary fields are base64url.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredPasskey {
    id: String,
    public_key: String,
    sign_count: u32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteStatus {
    enabled: bool,
    running: bool,
    url: Option<String>,
    error: Option<String>,
    tailscale: TailscaleState,
    expiry_days: Option<u32>,
    devices: Vec<DeviceStatus>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceStatus {
    id: String,
    name: String,
    /// Milliseconds since the Unix epoch.
    created: u64,
    /// `None` while pending.
    last_seen: Option<u64>,
    push: bool,
    /// An unlocked WebSocket from this device is open.
    connected: bool,
    passkey: bool,
    /// Redeemed a pairing code but has no passkey yet.
    pending: bool,
    /// Milliseconds since the Unix epoch, or `None` without a limit.
    expires_at: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingCode {
    code: String,
    url: String,
    qr_svg: String,
    /// Milliseconds since the Unix epoch.
    expires_at: u64,
}

#[derive(Clone)]
enum Broadcast {
    State,
    /// A device was removed; its sockets close with this message.
    Revoked(String, &'static str),
    Shutdown,
}

struct Running {
    generation: u64,
    node: Node,
    shutdown: Arc<Notify>,
    serve: Serve,
}

impl Running {
    fn url(&self) -> String {
        format!("https://{}:{HTTPS_PORT}/", self.node.host)
    }
}

struct Inner {
    windows: Option<tokio::sync::watch::Receiver<bool>>,
    config: Config,
    vapid: Option<Arc<Vapid>>,
    running: Option<Running>,
    generation: u64,
    error: Option<String>,
    tailscale: TailscaleState,
    pairing: Option<Pairing>,
    published: Value,
    last_push: HashMap<String, Instant>,
    /// A retry loop is alive.
    retrying: bool,
    /// cmdn is exiting, so nothing starts again.
    closing: bool,
    /// Output of a `tailscale serve` that ended before its start finished.
    exited: Option<(u64, String)>,
    unlock: Unlock,
    /// Open unlocked WebSockets per device.
    connections: HashMap<String, usize>,
    pending: Vec<Pending>,
}

impl Inner {
    fn retry_delay(&self, attempt: u32) -> Option<Duration> {
        retry_delay(
            self.config.enabled,
            self.running.is_some(),
            self.closing,
            self.tailscale,
            attempt,
        )
    }
}

fn serve_ended(output: &str) -> String {
    format!("tailscale serve が終了しました。\n{output}")
        .trim()
        .to_string()
}

pub struct Remote {
    phone_epoch: tokio::sync::watch::Sender<()>,
    client: Mutex<Option<tokio::sync::mpsc::Sender<String>>>,
    pc_approval: Mutex<Option<(String, tokio::sync::oneshot::Sender<bool>)>>,
    // Serializes trust updates and invalidates in-flight registrations on emergency stop.
    pc_store: Mutex<u64>,
    pc: Mutex<Option<Arc<Notify>>>,
    profile: PathBuf,
    terminals: Terminals,
    emit: Emit,
    inner: Mutex<Inner>,
    broadcast: broadcast::Sender<Broadcast>,
    /// The phone web app to serve; kept while the server stops and starts.
    web: Arc<web::Web>,
    lifecycle: tokio::sync::Mutex<()>,
    toast: OnceLock<Toast>,
    sessions: Mutex<SessionSource>,
    /// The name of each connected phone, browser or app, by the number it takes terminals with.
    clients: Mutex<HashMap<u64, String>>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as u64)
}

impl Remote {
    pub fn new(profile: PathBuf, terminals: Terminals, emit: Emit) -> Arc<Self> {
        let mut config: Config = fs::read(profile.join(CONFIG_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let before = config.devices.len();
        config.devices.retain(|device| device.passkey.is_some());
        let stale = config.devices.len() != before;
        let remote = Arc::new(Self {
            phone_epoch: tokio::sync::watch::channel(()).0,
            client: Mutex::new(None),
            pc_approval: Mutex::new(None),
            pc_store: Mutex::new(0),
            pc: Mutex::new(None),
            clients: Mutex::new(HashMap::new()),
            profile,
            terminals,
            emit,
            inner: Mutex::new(Inner {
                windows: None,
                config,
                vapid: None,
                running: None,
                generation: 0,
                error: None,
                tailscale: TailscaleState::Stopped,
                pairing: None,
                published: json!({ "activeWorkspace": null, "workspaces": [] }),
                last_push: HashMap::new(),
                retrying: false,
                closing: false,
                exited: None,
                unlock: Unlock::default(),
                connections: HashMap::new(),
                pending: Vec::new(),
            }),
            broadcast: broadcast::channel(64).0,
            web: Arc::new(web::Web::for_this_exe()),
            lifecycle: tokio::sync::Mutex::new(()),
            toast: OnceLock::new(),
            sessions: Mutex::new(Arc::new(sessions::tab_sessions)),
        });
        if stale {
            let inner = remote.lock();
            let _ = remote.save(&inner.config);
        }
        remote
    }

    pub fn set_toast(&self, toast: Toast) {
        let _ = self.toast.set(toast);
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap()
    }

    fn save(&self, config: &Config) -> Result<(), String> {
        let save = || -> Result<(), Box<dyn std::error::Error>> {
            fs::create_dir_all(&self.profile)?;
            let mut temporary = tempfile::NamedTempFile::new_in(&self.profile)?;
            serde_json::to_writer_pretty(temporary.as_file_mut(), config)?;
            temporary.flush()?;
            temporary.persist(self.profile.join(CONFIG_FILE))?;
            Ok(())
        };
        save().map_err(|error| format!("設定を保存できませんでした。\n{error}"))
    }

    pub fn status(&self) -> RemoteStatus {
        let inner = self.lock();
        // Sockets close a moment after stopping; they no longer count.
        let running = inner.running.is_some();
        RemoteStatus {
            enabled: inner.config.enabled,
            running: inner.running.is_some(),
            url: inner.running.as_ref().map(Running::url),
            error: inner.error.clone(),
            tailscale: inner.tailscale,
            expiry_days: inner.config.expiry_days,
            devices: inner
                .config
                .devices
                .iter()
                .map(|device| DeviceStatus {
                    id: device.id.clone(),
                    name: device.name.clone(),
                    created: device.created,
                    last_seen: Some(device.last_seen),
                    push: !device.push_subscriptions.is_empty(),
                    connected: running && inner.connections.contains_key(&device.id),
                    passkey: device.passkey.is_some(),
                    pending: false,
                    expires_at: device.expires_at(inner.config.expiry_days),
                })
                .chain(inner.pending.iter().map(|pending| DeviceStatus {
                    id: pending.id.clone(),
                    name: pending.name.clone(),
                    created: pending.created,
                    last_seen: None,
                    push: false,
                    connected: false,
                    passkey: false,
                    pending: true,
                    expires_at: Some(pending.expires_at),
                }))
                .collect(),
        }
    }

    fn notify_status(&self) {
        if let Ok(status) = serde_json::to_value(self.status()) {
            (self.emit)("remote-status", status);
        }
    }

    /// The status, with Tailscale checked again while the feature is not running.
    pub async fn refresh_status(&self) -> RemoteStatus {
        self.sweep();
        if self.lock().running.is_none() {
            let state = tokio::task::spawn_blocking(tailscale::probe)
                .await
                .map_or(TailscaleState::Stopped, |probe| {
                    probe.map_or_else(|problem| problem.state, |_| TailscaleState::Running)
                });
            self.lock().tailscale = state;
        }
        self.status()
    }

    pub fn start_if_enabled(self: &Arc<Self>) {
        if self.lock().config.enabled {
            let remote = self.clone();
            tauri::async_runtime::spawn(async move {
                let _lifecycle = remote.lifecycle.lock().await;
                remote.start().await;
            });
        }
    }

    pub async fn set_enabled(self: &Arc<Self>, enabled: bool) -> Result<RemoteStatus, String> {
        let _lifecycle = self.lifecycle.lock().await;
        let saved = {
            let mut inner = self.lock();
            inner.config.enabled = enabled;
            let saved = self.save(&inner.config);
            if saved.is_err() && enabled {
                // Turning it on needs the setting to stick.
                inner.config.enabled = false;
            } else {
                inner.error = None;
            }
            saved
        };
        if let Err(error) = &saved
            && enabled
        {
            return Err(error.clone());
        }
        if enabled {
            self.start().await;
        } else {
            // Turning it off works even if that cannot be saved.
            self.stop();
        }
        self.notify_status();
        saved.map(|()| self.status())
    }

    pub fn set_expiry(&self, days: Option<u32>) -> Result<RemoteStatus, String> {
        if days.is_some_and(|days| !EXPIRY_CHOICES.contains(&days)) {
            return Err("登録の期限は 7 日、30 日、90 日、無期限のいずれかです。".into());
        }
        let saved = {
            let mut inner = self.lock();
            inner.config.expiry_days = days;
            self.save(&inner.config)
        };
        // A shorter limit applies even if it could not be saved.
        self.sweep();
        self.notify_status();
        saved.map(|()| self.status())
    }

    /// Removes devices that were not used within the expiry period, closing
    /// their sockets, and pending devices whose ticket expired.
    fn sweep(&self) {
        let now = now_ms();
        let instant = Instant::now();
        let expired: Vec<String> = {
            let mut inner = self.lock();
            let days = inner.config.expiry_days;
            let expired: Vec<String> = inner
                .config
                .devices
                .iter()
                .filter(|device| device.expired(days, now))
                .map(|device| device.id.clone())
                .collect();
            let lapsed: Vec<String> = inner
                .pending
                .iter()
                .filter(|pending| pending.expires <= instant)
                .map(|pending| pending.id.clone())
                .collect();
            if expired.is_empty() && lapsed.is_empty() {
                return;
            }
            inner.pending.retain(|pending| pending.expires > instant);
            inner
                .config
                .devices
                .retain(|device| !expired.contains(&device.id));
            for id in expired.iter().chain(&lapsed) {
                inner.unlock.forget(id);
            }
            if !expired.is_empty() {
                let _ = self.save(&inner.config);
            }
            expired
        };
        for id in expired {
            let _ = self.broadcast.send(Broadcast::Revoked(
                id,
                "このデバイスの登録は期限切れになりました。",
            ));
        }
        self.notify_status();
    }

    /// Records why the feature is not running, and reports it if that changed.
    fn fail(&self, state: TailscaleState, message: String) {
        let changed = {
            let mut inner = self.lock();
            let changed = inner.tailscale != state || inner.error.as_ref() != Some(&message);
            inner.tailscale = state;
            inner.error = Some(message);
            changed
        };
        if changed {
            self.notify_status();
        }
    }

    /// Starts a loop that tries to start again until the feature runs or is
    /// turned off, unless one is already alive. Returns whether it started one.
    fn ensure_retry(self: &Arc<Self>) -> bool {
        let first = {
            let mut inner = self.lock();
            if inner.retrying {
                return false;
            }
            let Some(delay) = inner.retry_delay(0) else {
                return false;
            };
            inner.retrying = true;
            delay
        };
        let remote = Arc::downgrade(self);
        // Callers include the plain thread that waits for `tailscale serve`.
        tauri::async_runtime::spawn(async move {
            let mut delay = first;
            let mut attempt = 0;
            loop {
                tokio::time::sleep(delay).await;
                attempt += 1;
                let Some(remote) = remote.upgrade() else {
                    return;
                };
                let _lifecycle = remote.lifecycle.lock().await;
                remote.start().await;
                // Deciding and clearing together means a `serve_exited` in
                // between either sees this loop alive or starts a new one.
                let mut inner = remote.lock();
                match inner.retry_delay(attempt) {
                    Some(next) => delay = next,
                    None => {
                        inner.retrying = false;
                        return;
                    }
                }
            }
        });
        true
    }

    /// Starts the server and `tailscale serve`, and keeps retrying if that
    /// fails. The caller holds `lifecycle`.
    async fn start(self: &Arc<Self>) {
        if let Err((state, message)) = self.launch().await {
            self.fail(state, message);
            self.ensure_retry();
        }
    }

    async fn launch(self: &Arc<Self>) -> Result<(), (TailscaleState, String)> {
        {
            let inner = self.lock();
            if !inner.config.enabled || inner.running.is_some() || inner.closing {
                return Ok(());
            }
        }
        self.sweep();
        let (cli, node) = match tokio::task::spawn_blocking(tailscale::probe).await {
            Ok(Ok(found)) => found,
            Ok(Err(problem)) => return Err((problem.state, problem.message)),
            Err(error) => return Err((TailscaleState::Stopped, error.to_string())),
        };
        let listener = match tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, PORT)).await {
            Ok(listener) => listener,
            Err(error) => {
                let message = if error.kind() == std::io::ErrorKind::AddrInUse {
                    format!("ポート {PORT} を別のプログラムが使用しています。")
                } else {
                    format!("ポート {PORT} で待ち受けできませんでした。\n{error}")
                };
                return Err((TailscaleState::Running, message));
            }
        };
        let generation = {
            let mut inner = self.lock();
            inner.generation += 1;
            inner.exited = None;
            inner.generation
        };
        let shutdown = Arc::new(Notify::new());
        let router = server::router(self.clone(), &node);
        let stopped = shutdown.clone();
        tokio::spawn(async move {
            let service = router.into_make_service_with_connect_info::<peer::Peer>();
            let _ = axum::serve(listener, service)
                .with_graceful_shutdown(async move { stopped.notified().await })
                .await;
        });

        let remote = Arc::downgrade(self);
        let serve = tokio::task::spawn_blocking(move || {
            tailscale::serve(&cli, move |output| {
                if let Some(remote) = remote.upgrade() {
                    remote.serve_exited(generation, output);
                }
            })
        })
        .await
        .map_err(|error| error.to_string())
        .and_then(|serve| serve);
        let serve = match serve {
            Ok(serve) => serve,
            Err(message) => {
                shutdown.notify_one();
                return Err((TailscaleState::Running, message));
            }
        };
        let abandoned = {
            let mut inner = self.lock();
            let ended = inner
                .exited
                .take_if(|(exited, _)| *exited == generation)
                .map(|(_, output)| serve_ended(&output));
            if inner.closing || ended.is_some() {
                Some(ended)
            } else {
                inner.tailscale = TailscaleState::Running;
                inner.error = None;
                inner.running = Some(Running {
                    generation,
                    node,
                    shutdown: shutdown.clone(),
                    serve,
                });
                None
            }
        };
        match abandoned {
            None => {
                self.sweep_hourly(generation);
                self.notify_status();
                Ok(())
            }
            Some(ended) => {
                // `serve` was not moved into `running`; dropping it stops it.
                shutdown.notify_one();
                ended.map_or(Ok(()), |message| Err((TailscaleState::Running, message)))
            }
        }
    }

    fn sweep_hourly(self: &Arc<Self>, generation: u64) {
        let remote = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(SWEEP_INTERVAL).await;
                let Some(remote) = remote.upgrade() else {
                    return;
                };
                if remote
                    .lock()
                    .running
                    .as_ref()
                    .is_none_or(|running| running.generation != generation)
                {
                    return;
                }
                remote.sweep();
            }
        });
    }

    fn halt(&self, running: Running) {
        running.serve.stop();
        running.shutdown.notify_one();
        let _ = self.broadcast.send(Broadcast::Shutdown);
    }

    fn stop(&self) {
        self.phone_epoch.send_replace(());
        let running = {
            let mut inner = self.lock();
            inner.pairing = None;
            inner.pending.clear();
            inner.unlock.clear();
            inner.running.take()
        };
        if let Some(running) = running {
            self.halt(running);
        }
    }

    /// Stops serving when cmdn exits. A start in progress gives up on its own.
    pub fn shutdown(&self) {
        self.lock().closing = true;
        self.client.lock().unwrap().take();
        if let Some(stop) = self.pc.lock().unwrap().as_ref() {
            stop.notify_one();
        }
        self.stop();
    }

    fn serve_exited(self: &Arc<Self>, generation: u64, output: String) {
        let running = {
            let mut inner = self.lock();
            if inner
                .running
                .as_ref()
                .is_none_or(|running| running.generation != generation)
            {
                // Its start may still be finishing; `launch` checks this.
                if inner.running.is_none() && inner.generation == generation {
                    inner.exited = Some((generation, output));
                }
                return;
            }
            inner.pairing = None;
            inner.pending.clear();
            inner.unlock.clear();
            inner.error = Some(serve_ended(&output));
            inner.running.take()
        };
        if let Some(running) = running {
            self.halt(running);
        }
        self.notify_status();
        self.ensure_retry();
    }

    pub fn pairing_code(&self) -> Result<PairingCode, String> {
        let _guard = server::phone_guard(self)?;
        let mut inner = self.lock();
        let Some(running) = &inner.running else {
            return Err("ブラウザーから操作が有効になっていません。".into());
        };
        let pairing = Pairing::new(Instant::now());
        let url = format!("{}#pair={}", running.url(), pairing.code());
        let qr_svg = qr_svg(&url)?;
        let code = PairingCode {
            code: pairing.code().into(),
            url,
            qr_svg,
            expires_at: now_ms() + auth::CODE_LIFETIME.as_millis() as u64,
        };
        inner.pairing = Some(pairing);
        Ok(code)
    }

    /// Removes a device. Its sessions and sockets end even if the change
    /// cannot be saved; the error is still reported.
    pub fn revoke(&self, id: &str) -> Result<RemoteStatus, String> {
        let saved = {
            let mut inner = self.lock();
            inner.pending.retain(|pending| pending.id != id);
            inner.config.devices.retain(|device| device.id != id);
            inner.unlock.forget(id);
            self.save(&inner.config)
        };
        let _ = self.broadcast.send(Broadcast::Revoked(
            id.into(),
            "このデバイスの登録は削除されました。",
        ));
        self.notify_status();
        saved.map(|()| self.status())
    }

    pub fn publish(&self, state: Value) {
        self.lock().published = state;
        self.broadcast_state();
    }

    /// The tabs to show, that this PC lists its sessions (protocol 3), and that
    /// a client may take a terminal's size with `claim` and give it back with
    /// `release` (protocol 4).
    fn state_message(&self) -> Arc<str> {
        let mut state = self.lock().published.clone();
        overlay_activity(&mut state, &self.terminals.activities());
        Arc::from(
            json!({ "type": "state", "state": state, "sessions": true, "width": true }).to_string(),
        )
    }

    fn broadcast_state(&self) {
        if self.broadcast.receiver_count() > 0 {
            let _ = self.broadcast.send(Broadcast::State);
        }
    }

    pub fn on_terminal_event(self: &Arc<Self>, event: TerminalEvent) {
        match event {
            TerminalEvent::Size { id, size, owner } => {
                let (owner, device) = match owner {
                    Owner::Desktop => ("desktop", None),
                    Owner::Remote(client) => {
                        ("remote", self.clients.lock().unwrap().get(&client).cloned())
                    }
                };
                (self.emit)(
                    "terminal-size",
                    json!({ "id": id, "cols": size.cols, "rows": size.rows, "owner": owner, "device": device }),
                );
            }
            TerminalEvent::Activity { id, from, to } => {
                self.broadcast_state();
                if self.lock().running.is_none() {
                    return;
                }
                match (from, to) {
                    (PaneActivity::Working, PaneActivity::Blocked) => {
                        self.notify(&id, "blocked", "入力を待っています");
                    }
                    (PaneActivity::Working, PaneActivity::Ready) => {
                        self.notify(&id, "done", "完了しました");
                    }
                    _ => {}
                }
            }
        }
    }

    fn vapid(&self, inner: &mut Inner) -> Arc<Vapid> {
        if let Some(vapid) = &inner.vapid {
            return vapid.clone();
        }
        let vapid = match inner.config.vapid.as_deref().and_then(Vapid::from_saved) {
            Some(vapid) => vapid,
            None => {
                let vapid = Vapid::generate();
                inner.config.vapid = Some(vapid.to_saved());
                let _ = self.save(&inner.config);
                vapid
            }
        };
        let vapid = Arc::new(vapid);
        inner.vapid = Some(vapid.clone());
        vapid
    }

    fn vapid_public_key(&self) -> String {
        let mut inner = self.lock();
        self.vapid(&mut inner).public_key()
    }

    /// Sends a push notification to every subscribed phone, unless the user is
    /// at the PC or this pane notified a moment ago.
    fn notify(self: &Arc<Self>, pane: &str, kind: &str, body: &str) {
        if push::idle_time() < PUSH_IDLE {
            return;
        }
        let (vapid, subscriptions, payload) = {
            let mut inner = self.lock();
            if crate::pc_security::guard().is_err() {
                return;
            }
            let now = Instant::now();
            if inner
                .last_push
                .get(pane)
                .is_some_and(|last| now.duration_since(*last) < PUSH_INTERVAL)
            {
                return;
            }
            let subscriptions: Vec<(String, Value)> = inner
                .config
                .devices
                .iter()
                .flat_map(|device| {
                    device
                        .push_subscriptions
                        .iter()
                        .map(|subscription| (device.id.clone(), subscription.clone()))
                })
                .collect();
            if subscriptions.is_empty() {
                return;
            }
            inner.last_push.insert(pane.into(), now);
            let title = pane_title(&inner.published, pane).unwrap_or_else(|| "cmdn".into());
            let payload = json!({ "title": title, "body": body, "pane": pane, "kind": kind });
            (self.vapid(&mut inner), subscriptions, payload.to_string())
        };
        let remote = self.clone();
        thread::spawn(move || {
            for (device, subscription) in subscriptions {
                match push::send(&vapid, &subscription, payload.as_bytes()) {
                    Ok(()) => {}
                    Err(push::Failure::Gone) => remote.forget_subscription(&device, &subscription),
                    Err(push::Failure::Other(error)) => eprintln!("Web Push failed: {error}"),
                }
            }
        });
    }

    fn forget_subscription(&self, device: &str, subscription: &Value) {
        if let Some(endpoint) = subscription["endpoint"].as_str() {
            self.remove_push(device, endpoint);
        }
    }

    /// Returns the pending device that holds `ticket`.
    fn ticket_device(&self, ticket: &str) -> Option<String> {
        self.sweep();
        let inner = self.lock();
        let index = auth::find_token(
            ticket,
            inner
                .pending
                .iter()
                .map(|pending| pending.ticket_hash.as_str()),
        )?;
        Some(inner.pending[index].id.clone())
    }

    fn has_device(&self, id: &str) -> bool {
        self.lock()
            .config
            .devices
            .iter()
            .any(|device| device.id == id)
    }

    /// Records that the device was used, saving at most once a minute.
    fn seen(&self, id: &str) {
        let now = now_ms();
        {
            let mut inner = self.lock();
            let Some(device) = inner
                .config
                .devices
                .iter_mut()
                .find(|device| device.id == id)
            else {
                return;
            };
            if now.saturating_sub(device.last_seen) < SEEN_INTERVAL {
                return;
            }
            device.last_seen = now;
            let _ = self.save(&inner.config);
        }
        self.notify_status();
    }

    /// Accepts a phone that knows the pairing code as a pending device, and
    /// returns the ticket that lets it register its passkey.
    fn pair(&self, code: &str, name: &str) -> Result<(String, String, String), PairError> {
        let (ticket, id, name) = {
            let mut inner = self.lock();
            let now = Instant::now();
            auth::redeem(&mut inner.pairing, code, now)?;
            let ticket = auth::new_token();
            let id = auth::new_id();
            let name = device_name(name);
            let created = now_ms();
            inner.pending.push(Pending {
                id: id.clone(),
                name: name.clone(),
                created,
                ticket_hash: auth::hash_token(&ticket),
                expires: now + TICKET_LIFETIME,
                expires_at: created + TICKET_LIFETIME.as_millis() as u64,
            });
            (ticket, id, name)
        };
        self.notify_status();
        Ok((ticket, id, name))
    }

    /// Shows a Windows notification about a newly registered browser.
    fn announce(&self, name: &str) {
        if let Some(toast) = self.toast.get().cloned() {
            let body = format!("ブラウザーから操作に「{name}」を登録しました");
            // A notification problem must never hold up registration.
            thread::spawn(move || toast(body));
        }
    }

    /// Adds a push subscription, replacing one with the same endpoint and
    /// dropping the oldest beyond the limit.
    fn add_push(&self, device: &str, subscription: Value) {
        {
            let mut inner = self.lock();
            let Some(entry) = inner
                .config
                .devices
                .iter_mut()
                .find(|candidate| candidate.id == device)
            else {
                return;
            };
            let endpoint = subscription["endpoint"].clone();
            entry
                .push_subscriptions
                .retain(|existing| existing["endpoint"] != endpoint);
            entry.push_subscriptions.push(subscription);
            let excess = entry.push_subscriptions.len().saturating_sub(MAX_PUSH);
            entry.push_subscriptions.drain(..excess);
            let _ = self.save(&inner.config);
        }
        self.notify_status();
    }

    fn remove_push(&self, device: &str, endpoint: &str) {
        {
            let mut inner = self.lock();
            let Some(entry) = inner
                .config
                .devices
                .iter_mut()
                .find(|candidate| candidate.id == device)
            else {
                return;
            };
            let before = entry.push_subscriptions.len();
            entry
                .push_subscriptions
                .retain(|existing| existing["endpoint"].as_str() != Some(endpoint));
            if entry.push_subscriptions.len() == before {
                return;
            }
            let _ = self.save(&inner.config);
        }
        self.notify_status();
    }

    fn open_tab(&self, workspace: &str, shell: Shell) -> Result<(), &'static str> {
        let known = self.lock().published["workspaces"]
            .as_array()
            .is_some_and(|workspaces| {
                workspaces
                    .iter()
                    .any(|candidate| candidate["path"].as_str() == Some(workspace))
            });
        if !known {
            return Err("ワークスペースが見つかりません。");
        }
        (self.emit)(
            "remote-open-tab",
            json!({ "workspace": workspace, "shell": shell }),
        );
        Ok(())
    }

    /// Types into a terminal for the phone. The desktop is told, so the
    /// folder counts as having had activity.
    fn write_input(&self, pane: &str, data: String) {
        if self.terminals.write(pane, data) {
            (self.emit)("remote-input", json!({ "pane": pane }));
        }
    }

    fn start_pane(&self, pane: &str) -> Result<(), &'static str> {
        if find_pane(&self.lock().published, pane).is_none() {
            return Err("端末が見つかりません。");
        }
        (self.emit)("remote-start-pane", json!({ "pane": pane }));
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn set_session_source(&self, source: SessionSource) {
        *self.sessions.lock().unwrap() = source;
    }

    /// The same scan as the session list in the middle pane.
    async fn scan_sessions(&self) -> Vec<Session> {
        let source = self.sessions.lock().unwrap().clone();
        tokio::task::spawn_blocking(move || source())
            .await
            .unwrap_or_default()
    }

    /// The session list for the phone and the Android app, newest first.
    async fn session_items(&self) -> Value {
        let items = self.scan_sessions().await.into_iter().take(MAX_SESSIONS);
        Value::Array(
            items
                .map(|session| {
                    json!({
                        "tool": session.tool,
                        "id": session.id,
                        "title": session.title,
                        "folder": sessions::folder_name(&session.cwd),
                        "path": session.cwd,
                        "updated": session.updated,
                    })
                })
                .collect(),
        )
    }

    /// Resumes a listed session as a click in the session list does. Only the
    /// tool and the id come from the client: the folder is the one this PC's
    /// own scan found for them.
    async fn resume_session(&self, tool: Tool, id: &str) -> Result<(), &'static str> {
        const MISSING: &str = "セッションが見つかりません。";
        let id = tool.session_id(id).ok_or(MISSING)?;
        let session = self
            .scan_sessions()
            .await
            .into_iter()
            .find(|session| {
                session.tool == tool && tool.session_id(&session.id).as_deref() == Some(&*id)
            })
            .ok_or(MISSING)?;
        (self.emit)(
            "remote-resume-session",
            json!({ "tool": tool, "id": session.id, "cwd": session.cwd }),
        );
        Ok(())
    }
}

fn panes_mut(state: &mut Value) -> impl Iterator<Item = &mut Value> {
    state["workspaces"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .filter_map(|workspace| workspace["tabs"].as_array_mut())
        .flatten()
        .filter_map(|tab| tab["panes"].as_array_mut())
        .flatten()
}

/// Rust tracks activity even while the desktop window is throttled, so its
/// value replaces the renderer's.
fn overlay_activity(state: &mut Value, activities: &HashMap<String, PaneActivity>) {
    if !state.is_object() {
        return;
    }
    for pane in panes_mut(state) {
        let activity = pane["id"]
            .as_str()
            .and_then(|id| activities.get(id))
            .copied()
            .unwrap_or_default();
        if let Some(pane) = pane.as_object_mut() {
            pane.insert("activity".into(), activity.as_str().into());
        }
    }
}

/// Finds a pane and returns its workspace, tab and pane objects.
fn find_pane<'a>(state: &'a Value, pane: &str) -> Option<(&'a Value, &'a Value, &'a Value)> {
    state["workspaces"]
        .as_array()?
        .iter()
        .find_map(|workspace| {
            workspace["tabs"].as_array()?.iter().find_map(|tab| {
                tab["panes"]
                    .as_array()?
                    .iter()
                    .find(|candidate| candidate["id"].as_str() == Some(pane))
                    .map(|found| (workspace, tab, found))
            })
        })
}

/// "<workspace name> · <tab name, program title or pane label>"
fn pane_title(state: &Value, pane: &str) -> Option<String> {
    let (workspace, tab, pane) = find_pane(state, pane)?;
    let workspace = workspace["name"].as_str().unwrap_or_default();
    let tab = ["name", "title"]
        .iter()
        .find_map(|field| tab[field].as_str().filter(|text| !text.is_empty()))
        .or_else(|| pane["label"].as_str())
        .unwrap_or_default();
    Some(match (workspace.is_empty(), tab.is_empty()) {
        (false, false) => format!("{workspace} · {tab}"),
        (false, true) => workspace.into(),
        _ => tab.into(),
    })
    .filter(|title| !title.is_empty())
}

/// General category Cf (format characters): Unicode 14 from Python's
/// unicodedata, with U+13439..U+1343F that Unicode 15 added.
const FORMAT_CHARACTERS: [(u32, u32); 21] = [
    (0xAD, 0xAD),
    (0x600, 0x605),
    (0x61C, 0x61C),
    (0x6DD, 0x6DD),
    (0x70F, 0x70F),
    (0x890, 0x891),
    (0x8E2, 0x8E2),
    (0x180E, 0x180E),
    (0x200B, 0x200F),
    (0x202A, 0x202E),
    (0x2060, 0x2064),
    (0x2066, 0x206F),
    (0xFEFF, 0xFEFF),
    (0xFFF9, 0xFFFB),
    (0x110BD, 0x110BD),
    (0x110CD, 0x110CD),
    (0x13430, 0x1343F),
    (0x1BCA0, 0x1BCA3),
    (0x1D173, 0x1D17A),
    (0xE0001, 0xE0001),
    (0xE0020, 0xE007F),
];
const MAX_NAME: usize = 60;

/// The name a phone gave itself, without control or format characters
/// (which could reorder or hide text where it is shown).
fn device_name(name: &str) -> String {
    let name: String = name
        .chars()
        .filter(|c| {
            let code = u32::from(*c);
            !c.is_control()
                && !FORMAT_CHARACTERS
                    .iter()
                    .any(|(first, last)| (*first..=*last).contains(&code))
        })
        .collect();
    let name: String = name.trim().chars().take(MAX_NAME).collect();
    match name.trim_end() {
        "" => "ブラウザー".into(),
        name => name.into(),
    }
}

fn qr_svg(text: &str) -> Result<String, String> {
    let code = QrCode::new(text.as_bytes()).map_err(|error| error.to_string())?;
    let image = code
        .render::<svg::Color>()
        .min_dimensions(220, 220)
        .dark_color(svg::Color("#000000"))
        .light_color(svg::Color("#ffffff"))
        .build();
    // The XML declaration is not wanted when the SVG is placed in HTML.
    Ok(match image.find("<svg") {
        Some(start) => image[start..].to_string(),
        None => image,
    })
}

#[tauri::command]
pub async fn remote_status(workspace: State<'_, Workspace>) -> Result<RemoteStatus, String> {
    Ok(workspace.remote.refresh_status().await)
}

#[tauri::command]
pub async fn remote_set_enabled(
    workspace: State<'_, Workspace>,
    enabled: bool,
) -> Result<RemoteStatus, String> {
    workspace.remote.set_enabled(enabled).await
}

#[tauri::command]
pub fn remote_pairing_code(workspace: State<'_, Workspace>) -> Result<PairingCode, String> {
    workspace.remote.pairing_code()
}

#[tauri::command]
pub fn remote_revoke_device(
    workspace: State<'_, Workspace>,
    id: String,
) -> Result<RemoteStatus, String> {
    workspace.remote.revoke(&id)
}

#[tauri::command]
pub fn remote_set_expiry(
    workspace: State<'_, Workspace>,
    days: Option<u32>,
) -> Result<RemoteStatus, String> {
    workspace.remote.set_expiry(days)
}

#[tauri::command]
pub fn remote_publish(workspace: State<'_, Workspace>, state: Value) {
    workspace.remote.publish(state);
}

#[tauri::command]
pub fn pc_addresses() -> Result<Vec<std::net::Ipv4Addr>, String> {
    server::pc::addresses()
}

#[tauri::command]
pub fn pc_qr(invitation: String) -> Result<String, String> {
    qr_svg(&invitation)
}

#[tauri::command]
pub fn pc_copy(invitation: String) -> Result<(), String> {
    use arboard::SetExtWindows;
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set().exclude_from_monitoring().text(invitation))
        .map_err(|_| "招待をコピーできませんでした。".into())
}

impl Remote {
    async fn emergency(&self) -> Result<(), String> {
        self.client.lock().unwrap().take();
        self.pc_approval.lock().unwrap().take();
        if let Some(stop) = self.pc.lock().unwrap().as_ref() {
            stop.notify_one();
        }
        let pcs = server::pc::clear_trust(self);
        let _lifecycle = self.lifecycle.lock().await;
        let phones = {
            let mut inner = self.lock();
            inner.config.enabled = false;
            inner.config.devices.clear();
            inner.pairing = None;
            inner.pending.clear();
            inner.unlock.clear();
            self.save(&inner.config)
        };
        self.stop();
        self.notify_status();
        pcs.and(phones)
            .map_err(|e| format!("共有は停止しましたが、登録解除を保存できませんでした。{e}"))
    }
}

#[tauri::command]
pub async fn pc_emergency(workspace: State<'_, Workspace>) -> Result<(), String> {
    workspace.remote.emergency().await
}

#[tauri::command]
pub fn pc_history(workspace: State<'_, Workspace>) -> Result<Vec<Value>, String> {
    server::pc::history(&workspace.remote)
}

#[tauri::command]
pub fn pc_approve(workspace: State<'_, Workspace>, id: String, allow: bool) -> Result<(), String> {
    let mut pending = workspace.remote.pc_approval.lock().unwrap();
    let Some((_, tx)) = pending.take_if(|(token, _)| token == &id) else {
        return Err("この承認依頼は無効です。".into());
    };
    tx.send(allow).map_err(|_| "承認期限が切れました。".into())
}

#[tauri::command]
pub fn pc_devices(workspace: State<'_, Workspace>) -> Result<Value, String> {
    server::pc::devices(&workspace.remote)
}

#[tauri::command]
pub fn pc_forget(workspace: State<'_, Workspace>, id: String) -> Result<(), String> {
    server::pc::forget(&workspace.remote, &id)
}

/// Days without use after which a device registered with this PC is removed.
#[tauri::command]
pub fn pc_set_expiry(workspace: State<'_, Workspace>, days: u32) -> Result<Value, String> {
    server::pc::set_days(&workspace.remote, days)?;
    server::pc::devices(&workspace.remote)
}

#[tauri::command]
pub async fn pc_share(
    workspace: State<'_, Workspace>,
    address: std::net::Ipv4Addr,
    mode: String,
) -> Result<String, String> {
    server::pc::start(workspace.remote.clone(), address, &mode).await
}

#[tauri::command]
pub async fn pc_connect(
    window: tauri::WebviewWindow,
    workspace: State<'_, Workspace>,
    invitation: String,
    saved: Option<String>,
    output: tauri::ipc::Channel,
) -> Result<(), String> {
    let mut guard = crate::pc_security::guard()?;
    let watch = guard.clone();
    tokio::select! {
        biased;
        _=guard.changed()=>Err("Windows がロックされたため接続を中止しました。".into()),
        result=server::pc::connect(workspace.remote.clone(), invitation, saved, output,window,watch)=>result,
    }
}

#[tauri::command]
pub fn pc_send(workspace: State<'_, Workspace>, message: String) -> Result<(), String> {
    workspace
        .remote
        .client
        .lock()
        .unwrap()
        .as_ref()
        .ok_or("未接続です")?
        .try_send(message)
        .map_err(|_| "送信できませんでした".into())
}

#[tauri::command]
pub fn pc_disconnect(workspace: State<'_, Workspace>) {
    workspace.remote.client.lock().unwrap().take();
}

#[tauri::command]
pub fn pc_stop(workspace: State<'_, Workspace>) {
    if let Some(stop) = workspace.remote.pc.lock().unwrap().as_ref() {
        stop.notify_one();
    }
}

#[cfg(test)]
mod tests;
