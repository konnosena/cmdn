//! HTTP and WebSocket server on 127.0.0.1, reached through `tailscale serve`.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{
        ConnectInfo, DefaultBodyLimit, Path, Request, State,
        rejection::ExtensionRejection,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{broadcast::error::RecvError, mpsc};

use super::{
    Broadcast, Remote, assets,
    auth::PairError,
    passkey::{Connection, LoginRequest, PasskeyError, RegistrationRequest},
    peer::Peer,
    push,
    tailscale::HTTPS_PORT,
    web::Web,
    webauthn::Party,
};
use crate::{
    clipboard,
    terminal::{Owner, PaneEvent, Shell, Size},
};

const MAX_UPLOAD: usize = 20 << 20;
const MAX_PASSKEY: usize = 64 << 10;
const MAX_PUSH_BODY: usize = 8 << 10;
/// WebSockets that have not sent a valid session yet.
const MAX_UNAUTHENTICATED: usize = 16;
const MAX_MESSAGE: usize = 1 << 20;
const AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const PANE_QUEUE: usize = 256;
/// Pair again.
const CLOSE_UNAUTHORIZED: u16 = 4401;
/// Unlock again.
const CLOSE_LOCKED: u16 = 4403;
const SESSION_HEADER: &str = "x-cmdn-session";

struct Gate {
    host: String,
    origin: String,
    login: String,
    /// The WebAuthn RP ID: the host name without the port.
    rp_id: String,
    /// Content-Security-Policy of the page.
    policy: HeaderValue,
}

impl Gate {
    fn party(&self) -> Party<'_> {
        Party {
            id: &self.rp_id,
            origin: &self.origin,
        }
    }
}

#[derive(Clone)]
struct App {
    remote: Arc<Remote>,
    gate: Arc<Gate>,
    web: Arc<Web>,
    unauthenticated: Arc<AtomicUsize>,
}

/// The page's policy. The meta tag in index.html allows any wss: host,
/// since it cannot know this one; both apply.
fn policy(host: &str) -> String {
    format!(
        "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
         img-src 'self' data: blob:; font-src 'self'; connect-src 'self' wss://{host}; \
         manifest-src 'self'; worker-src 'self'; base-uri 'none'; frame-ancestors 'none'"
    )
}

pub(super) fn router(remote: Arc<Remote>, node: &super::Node) -> Router {
    let web = remote.web.clone();
    router_with(remote, node, web)
}

fn router_with(remote: Arc<Remote>, node: &super::Node, web: Arc<Web>) -> Router {
    let host = format!("{}:{HTTPS_PORT}", node.host);
    let app = App {
        remote,
        web,
        gate: Arc::new(Gate {
            origin: format!("https://{host}"),
            policy: HeaderValue::from_str(&policy(&host)).expect("host names are header-safe"),
            host,
            login: node.login.clone(),
            rp_id: node.host.clone(),
        }),
        unauthenticated: Arc::new(AtomicUsize::new(0)),
    };
    let passkey_limit = DefaultBodyLimit::max(MAX_PASSKEY);
    Router::new()
        .route("/api/pair", post(pair))
        .route(
            "/api/passkey/register/options",
            post(register_options).layer(passkey_limit),
        )
        .route("/api/passkey/register", post(register).layer(passkey_limit))
        .route(
            "/api/passkey/login/options",
            post(login_options).layer(passkey_limit),
        )
        .route("/api/passkey/login", post(login).layer(passkey_limit))
        .route("/api/vapid", get(vapid))
        .route(
            "/api/push",
            post(subscribe)
                .delete(unsubscribe)
                .layer(DefaultBodyLimit::max(MAX_PUSH_BODY)),
        )
        .route(
            "/api/upload",
            post(upload).layer(DefaultBodyLimit::max(MAX_UPLOAD)),
        )
        .route("/api/ws", get(websocket))
        .route("/api/web-version", get(web_version))
        .route("/", get(index))
        .route("/{*path}", get(asset))
        .layer(middleware::from_fn_with_state(app.clone(), gate))
        .with_state(app)
}

fn header_is(headers: &HeaderMap, name: impl header::AsHeaderName, expected: &str) -> bool {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case(expected))
}

/// Whether a request comes from a page of another site. Browsers send
/// `Origin` on cross-site requests, and `Sec-Fetch-Site` on most others.
fn cross_site(headers: &HeaderMap, path: &str, origin: &str) -> bool {
    path.starts_with("/api/")
        && ((headers.contains_key(header::ORIGIN) && !header_is(headers, header::ORIGIN, origin))
            || header_is(headers, "sec-fetch-site", "cross-site")
            || header_is(headers, "sec-fetch-site", "same-site"))
}

/// Only requests that came through this PC's `tailscale serve` from the
/// PC owner's own Tailscale account, and not from another site, get through.
/// The Tailscale headers mean something only on connections from the
/// Tailscale daemon; any local program could send them.
async fn gate(
    State(app): State<App>,
    peer: Result<ConnectInfo<Peer>, ExtensionRejection>,
    request: Request,
    next: Next,
) -> Response {
    let trusted = peer.is_ok_and(|ConnectInfo(peer)| peer.trusted);
    let headers = request.headers();
    if !trusted
        || !header_is(headers, header::HOST, &app.gate.host)
        || !header_is(headers, "tailscale-user-login", &app.gate.login)
        || cross_site(headers, request.uri().path(), &app.gate.origin)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn expired_ticket() -> Response {
    error(
        StatusCode::UNAUTHORIZED,
        "登録の有効期限が切れました。PC で新しいペアリングコードを表示してください。",
    )
}

fn locked() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": "ロックを解除してください。", "reauth": true })),
    )
        .into_response()
}

/// The pending device whose registration ticket the request carries.
fn ticket(app: &App, headers: &HeaderMap) -> Result<String, Response> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .and_then(|ticket| app.remote.ticket_device(ticket.trim()))
        .ok_or_else(expired_ticket)
}

/// The device of a request that carries a live session.
fn unlocked(app: &App, headers: &HeaderMap) -> Result<String, Response> {
    let session = headers
        .get(SESSION_HEADER)
        .and_then(|value| value.to_str().ok());
    app.remote.unlocked(session).ok_or_else(locked)
}

fn passkey_error(failure: PasskeyError) -> Response {
    match failure {
        PasskeyError::Ticket => expired_ticket(),
        PasskeyError::UnknownCredential => (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": "このスマホの登録は解除されています。PCで新しいペアリングコードを表示してください。",
                "unknownCredential": true,
            })),
        )
            .into_response(),
        PasskeyError::Limited => error(
            StatusCode::TOO_MANY_REQUESTS,
            "失敗が続いたため、しばらく待ってからお試しください。",
        ),
        PasskeyError::Challenge => error(
            StatusCode::BAD_REQUEST,
            "時間が経ちすぎました。もう一度お試しください。",
        ),
        PasskeyError::Failed(_) => {
            error(StatusCode::BAD_REQUEST, "パスキーを確認できませんでした。")
        }
    }
}

fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, Response> {
    serde_json::from_slice(body).map_err(|_| {
        error(
            StatusCode::BAD_REQUEST,
            "パスキーの応答を読み取れませんでした。",
        )
    })
}

async fn register_options(State(app): State<App>, headers: HeaderMap) -> Response {
    let device = match ticket(&app, &headers) {
        Ok(device) => device,
        Err(response) => return response,
    };
    match app.remote.register_options(&device, &app.gate.party()) {
        Ok(options) => Json(options).into_response(),
        Err(failure) => passkey_error(failure),
    }
}

async fn register(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    let device = match ticket(&app, &headers) {
        Ok(device) => device,
        Err(response) => return response,
    };
    let request: RegistrationRequest = match parse(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    match app
        .remote
        .register_passkey(&device, &app.gate.party(), &request)
    {
        Ok(unlocked) => Json(unlocked.to_json()).into_response(),
        Err(failure) => passkey_error(failure),
    }
}

async fn login_options(State(app): State<App>) -> Response {
    Json(app.remote.login_options(&app.gate.party())).into_response()
}

async fn login(State(app): State<App>, body: Bytes) -> Response {
    let request: LoginRequest = match parse(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    match app.remote.login(&app.gate.party(), &request) {
        Ok(unlocked) => Json(unlocked.to_json()).into_response(),
        Err(failure) => passkey_error(failure),
    }
}

#[derive(Deserialize)]
struct PairRequest {
    code: String,
    #[serde(default)]
    name: String,
}

async fn pair(State(app): State<App>, Json(request): Json<PairRequest>) -> Response {
    match app.remote.pair(&request.code, &request.name) {
        Ok((ticket, id, name)) => {
            Json(json!({ "ticket": ticket, "device": { "id": id, "name": name } })).into_response()
        }
        Err(PairError::NoCode) => error(
            StatusCode::BAD_REQUEST,
            "ペアリングコードが無効か、期限が切れています。PC で新しいコードを表示してください。",
        ),
        Err(PairError::Wrong) => error(StatusCode::BAD_REQUEST, "ペアリングコードが違います。"),
    }
}

async fn vapid(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Err(response) = unlocked(&app, &headers) {
        return response;
    }
    Json(json!({ "publicKey": app.remote.vapid_public_key() })).into_response()
}

#[derive(Deserialize)]
struct SubscribeRequest {
    subscription: Value,
}

async fn subscribe(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    let id = match unlocked(&app, &headers) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let unreadable = || {
        error(
            StatusCode::BAD_REQUEST,
            "通知の登録内容を読み取れませんでした。",
        )
    };
    let Ok(request) = serde_json::from_slice::<SubscribeRequest>(&body) else {
        return unreadable();
    };
    match push::sanitize(&request.subscription) {
        Ok(subscription) => {
            app.remote.add_push(&id, subscription);
            Json(json!({})).into_response()
        }
        Err(push::Rejected::Malformed) => unreadable(),
        Err(push::Rejected::Service) => error(
            StatusCode::BAD_REQUEST,
            "このブラウザーの通知サービスには対応していません。",
        ),
    }
}

#[derive(Deserialize)]
struct UnsubscribeRequest {
    endpoint: String,
}

async fn unsubscribe(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    let id = match unlocked(&app, &headers) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Ok(request) = serde_json::from_slice::<UnsubscribeRequest>(&body) else {
        return error(
            StatusCode::BAD_REQUEST,
            "通知の登録内容を読み取れませんでした。",
        );
    };
    app.remote.remove_push(&id, &request.endpoint);
    Json(json!({})).into_response()
}

fn image_extension(content_type: &str) -> Option<&'static str> {
    let mime = content_type.split(';').next()?.trim().to_ascii_lowercase();
    Some(match mime.as_str() {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/heic" => "heic",
        _ => return None,
    })
}

async fn upload(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(response) = unlocked(&app, &headers) {
        return response;
    }
    let Some(extension) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(image_extension)
    else {
        return error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "PNG、JPEG、GIF、WebP、HEIC の画像を送ってください。",
        );
    };
    if body.is_empty() {
        return error(StatusCode::BAD_REQUEST, "画像が空です。");
    }
    let saved = tokio::task::spawn_blocking(move || {
        clipboard::save_image(&clipboard::image_directory(), "remote", extension, &body)
    })
    .await;
    match saved {
        Ok(Ok(path)) => Json(json!({ "path": path.to_string_lossy() })).into_response(),
        _ => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "画像を保存できませんでした。",
        ),
    }
}

fn file(gate: &Gate, path: &str, bytes: Bytes) -> Response {
    let mut response = bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(assets::content_type(path)),
    );
    // The files are not fingerprinted, so the phone always revalidates.
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if path == "sw.js" {
        headers.insert("service-worker-allowed", HeaderValue::from_static("/"));
    }
    if path.ends_with(".html") {
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        headers.insert(header::CONTENT_SECURITY_POLICY, gate.policy.clone());
    }
    response
}

async fn index(State(app): State<App>) -> Response {
    let bytes = app.web.current().await.get("index.html");
    let bytes = bytes.unwrap_or(Bytes::from_static(assets::NOT_BUILT.as_bytes()));
    file(&app.gate, "index.html", bytes)
}

async fn asset(State(app): State<App>, Path(path): Path<String>) -> Response {
    match app.web.current().await.get(&path) {
        Some(bytes) => file(&app.gate, &path, bytes),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The version of the web app served now, so an open page can tell it is
/// out of date. Not a use of the phone: it needs no session, and it leaves the
/// session's idle time and the device's last use alone.
async fn web_version(State(app): State<App>) -> Response {
    let version = app.web.current().await.version.clone();
    let mut response = Json(json!({ "version": version })).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// A WebSocket that has not authenticated yet.
struct Unauthenticated(Arc<AtomicUsize>);

impl Unauthenticated {
    fn take(count: &Arc<AtomicUsize>) -> Option<Self> {
        count
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |open| {
                (open < MAX_UNAUTHENTICATED).then_some(open + 1)
            })
            .ok()
            .map(|_| Self(count.clone()))
    }
}

impl Drop for Unauthenticated {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn websocket(
    State(app): State<App>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if headers.contains_key(header::ORIGIN)
        && !header_is(&headers, header::ORIGIN, &app.gate.origin)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(permit) = Unauthenticated::take(&app.unauthenticated) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    upgrade
        .max_message_size(MAX_MESSAGE)
        .on_upgrade(move |socket| session(app.remote, socket, permit))
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum ClientMessage {
    Auth {},
    Attach {
        pane: String,
    },
    Detach,
    Input {
        pane: String,
        data: String,
        #[serde(default)]
        claim: bool,
    },
    Start {
        pane: String,
    },
    Resize {
        pane: String,
        cols: u16,
        rows: u16,
    },
    OpenTab {
        workspace: String,
        shell: Shell,
    },
    Ping,
}

struct Attachment {
    pane: String,
    subscriber: u64,
    events: mpsc::Receiver<PaneEvent>,
}

fn text(value: Value) -> Message {
    Message::Text(value.to_string().into())
}

fn close(code: u16, reason: &'static str) -> Message {
    Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    }))
}

/// Reads the `auth` frame and admits the socket.
async fn first_frame(remote: &Arc<Remote>, socket: &mut WebSocket) -> Option<Connection> {
    #[derive(Deserialize)]
    struct Auth {
        r#type: String,
        session: String,
    }
    let message = tokio::time::timeout(AUTH_TIMEOUT, socket.recv())
        .await
        .ok()??
        .ok()?;
    let Message::Text(message) = message else {
        return None;
    };
    let auth: Auth = serde_json::from_str(&message).ok()?;
    if auth.r#type != "auth" {
        return None;
    }
    remote.connect(&auth.session)
}

async fn next_event(attachment: &mut Option<Attachment>) -> Option<PaneEvent> {
    match attachment {
        Some(attachment) => attachment.events.recv().await,
        None => std::future::pending().await,
    }
}

/// Attaches to a pane: `attached`, then the replay as one binary frame.
async fn attach(
    remote: &Remote,
    socket: &mut WebSocket,
    pane: String,
) -> Result<Option<Attachment>, axum::Error> {
    let (sender, events) = mpsc::channel(PANE_QUEUE);
    let Some(attached) = remote.terminals.attach(&pane, sender) else {
        socket
            .send(text(
                json!({ "type": "error", "message": "端末が見つかりません。" }),
            ))
            .await?;
        return Ok(None);
    };
    let Size { cols, rows } = attached.size;
    socket
        .send(text(
            json!({ "type": "attached", "pane": pane, "cols": cols, "rows": rows }),
        ))
        .await?;
    socket.send(Message::Binary(attached.replay.into())).await?;
    Ok(Some(Attachment {
        pane,
        subscriber: attached.subscriber,
        events,
    }))
}

fn detach(remote: &Remote, attachment: &mut Option<Attachment>) {
    if let Some(attachment) = attachment.take() {
        remote
            .terminals
            .detach(&attachment.pane, attachment.subscriber);
    }
}

async fn handle(
    remote: &Remote,
    socket: &mut WebSocket,
    attachment: &mut Option<Attachment>,
    message: &str,
) -> Result<(), axum::Error> {
    let Ok(message) = serde_json::from_str::<ClientMessage>(message) else {
        return socket
            .send(text(
                json!({ "type": "error", "message": "不明なメッセージです。" }),
            ))
            .await;
    };
    let failure = match message {
        ClientMessage::Auth {} => None,
        ClientMessage::Attach { pane } => {
            detach(remote, attachment);
            *attachment = attach(remote, socket, pane).await?;
            None
        }
        ClientMessage::Detach => {
            detach(remote, attachment);
            None
        }
        ClientMessage::Input { pane, data, claim } => {
            if claim {
                remote.terminals.claim(&pane, Owner::Remote);
            }
            remote.terminals.write(&pane, data);
            None
        }
        ClientMessage::Start { pane } => remote.start_pane(&pane).err(),
        ClientMessage::Resize { pane, cols, rows } => {
            if (2..=1000).contains(&cols) && (2..=1000).contains(&rows) {
                remote
                    .terminals
                    .resize(&pane, Owner::Remote, Size { cols, rows });
            }
            None
        }
        ClientMessage::OpenTab { workspace, shell } => remote.open_tab(&workspace, shell).err(),
        ClientMessage::Ping => return socket.send(text(json!({ "type": "pong" }))).await,
    };
    match failure {
        Some(message) => {
            socket
                .send(text(json!({ "type": "error", "message": message })))
                .await
        }
        None => Ok(()),
    }
}

async fn session(remote: Arc<Remote>, mut socket: WebSocket, permit: Unauthenticated) {
    // Subscribe first so that a revocation during authentication is not missed.
    let mut broadcasts = remote.broadcast.subscribe();
    let connection = first_frame(&remote, &mut socket).await;
    drop(permit);
    let Some(connection) = connection else {
        let _ = socket
            .send(text(json!({
                "type": "error",
                "message": "ロックを解除してください。",
                "reauth": true,
            })))
            .await;
        let _ = socket.send(close(CLOSE_LOCKED, "locked")).await;
        return;
    };
    let device = connection.device.clone();
    let mut attachment: Option<Attachment> = None;
    if socket
        .send(Message::Text(remote.state_message().as_ref().into()))
        .await
        .is_err()
    {
        return;
    }
    loop {
        let result = tokio::select! {
            message = socket.recv() => match message {
                Some(Ok(Message::Text(message))) => {
                    if !connection.activity() {
                        let (code, reason) = if remote.has_device(&device) {
                            (CLOSE_LOCKED, "locked")
                        } else {
                            (CLOSE_UNAUTHORIZED, "revoked")
                        };
                        let _ = socket.send(close(code, reason)).await;
                        break;
                    }
                    handle(&remote, &mut socket, &mut attachment, &message).await
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => Ok(()),
            },
            broadcast = broadcasts.recv() => match broadcast {
                Ok(Broadcast::State(state)) => {
                    socket.send(Message::Text(state.as_ref().into())).await
                }
                Ok(Broadcast::Revoked(id, message)) if id == device => {
                    let _ = socket
                        .send(text(json!({ "type": "error", "message": message })))
                        .await;
                    let _ = socket.send(close(CLOSE_UNAUTHORIZED, "revoked")).await;
                    break;
                }
                Ok(Broadcast::Revoked(..)) => Ok(()),
                Ok(Broadcast::Shutdown) | Err(RecvError::Closed) => {
                    let _ = socket.send(close(1001, "stopped")).await;
                    break;
                }
                // A missed revocation must still close the socket.
                Err(RecvError::Lagged(_)) if !remote.has_device(&device) => {
                    let _ = socket.send(close(CLOSE_UNAUTHORIZED, "revoked")).await;
                    break;
                }
                Err(RecvError::Lagged(_)) => {
                    socket.send(Message::Text(remote.state_message().as_ref().into())).await
                }
            },
            () = tokio::time::sleep_until(connection.ends) => {
                let _ = socket.send(close(CLOSE_LOCKED, "expired")).await;
                break;
            }
            event = next_event(&mut attachment) => match event {
                Some(PaneEvent::Data(bytes)) => socket.send(Message::Binary(bytes.into())).await,
                Some(PaneEvent::Size(Size { cols, rows })) => {
                    let pane = attachment.as_ref().map(|attachment| attachment.pane.clone());
                    socket
                        .send(text(json!({ "type": "size", "pane": pane, "cols": cols, "rows": rows })))
                        .await
                }
                Some(PaneEvent::Exit(code)) => {
                    let pane = attachment.take().map(|attachment| attachment.pane);
                    socket
                        .send(text(json!({ "type": "exit", "pane": pane, "code": code })))
                        .await
                }
                // The viewer fell behind and was dropped: replay from the ring.
                None => match attachment.take() {
                    Some(previous) => {
                        remote.terminals.detach(&previous.pane, previous.subscriber);
                        attach(&remote, &mut socket, previous.pane)
                            .await
                            .map(|attached| attachment = attached)
                    }
                    None => Ok(()),
                },
            },
        };
        if result.is_err() {
            break;
        }
    }
    detach(&remote, &mut attachment);
    drop(connection);
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf, time::SystemTime};

    use axum::extract::connect_info::MockConnectInfo;
    use sha2::{Digest, Sha256};

    use super::*;

    #[test]
    fn other_sites_cannot_call_the_api() {
        let origin = "https://pc.tailnet.ts.net:8443";
        let with = |value: Option<&str>| {
            let mut headers = HeaderMap::new();
            if let Some(value) = value {
                headers.insert(header::ORIGIN, HeaderValue::from_str(value).unwrap());
            }
            headers
        };
        let login = "/api/passkey/login";
        assert!(cross_site(
            &with(Some("https://evil.example")),
            login,
            origin
        ));
        assert!(cross_site(
            &with(Some("null")),
            "/api/passkey/login/options",
            origin
        ));
        assert!(cross_site(
            &with(Some("https://pc.tailnet.ts.net")),
            login,
            origin
        ));
        assert!(!cross_site(&with(Some(origin)), login, origin));
        assert!(!cross_site(&with(None), login, origin));
        // Without Origin, Sec-Fetch-Site still tells.
        let fetch = |site: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("sec-fetch-site", HeaderValue::from_str(site).unwrap());
            cross_site(&headers, "/api/ws", origin)
        };
        assert!(fetch("cross-site"));
        assert!(fetch("same-site"));
        assert!(!fetch("same-origin"));
        assert!(!fetch("none"));
        // Static files may be loaded from anywhere; they hold no secrets.
        assert!(!cross_site(
            &with(Some("https://evil.example")),
            "/app.js",
            origin
        ));
    }

    const HOST: &str = "pc.tailnet.ts.net";

    fn node() -> super::super::Node {
        super::super::Node {
            host: HOST.into(),
            login: "me@example.com".into(),
        }
    }

    fn remote() -> (tempfile::TempDir, Arc<Remote>) {
        let profile = tempfile::tempdir().unwrap();
        let remote = Remote::new(
            profile.path().into(),
            crate::terminal::Terminals::default(),
            Arc::new(|_, _| {}),
        );
        (profile, remote)
    }

    fn app() -> (tempfile::TempDir, Router) {
        let (profile, remote) = remote();
        (profile, router(remote, &node()))
    }

    /// As if through this PC's `tailscale serve`.
    fn trusted(router: Router) -> Router {
        router.layer(MockConnectInfo(Peer { trusted: true }))
    }

    struct Reply {
        head: String,
        body: Vec<u8>,
    }

    impl Reply {
        fn status(&self) -> u16 {
            self.head[9..12].parse().unwrap()
        }

        fn header(&self, name: &str) -> Option<&str> {
            self.head.lines().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then(|| value.trim())
            })
        }

        fn text(&self) -> String {
            String::from_utf8_lossy(&self.body).into_owned()
        }

        fn version(&self) -> String {
            let body: Value = serde_json::from_slice(&self.body).unwrap();
            body["version"].as_str().unwrap().to_string()
        }
    }

    /// A server on a loopback port.
    struct Server {
        runtime: Option<tokio::runtime::Runtime>,
        address: std::net::SocketAddr,
    }

    impl Server {
        fn start(
            serve: impl FnOnce(tokio::net::TcpListener) -> tokio::task::JoinHandle<()>,
        ) -> Self {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap();
            let listener = runtime
                .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
                .unwrap();
            let address = listener.local_addr().unwrap();
            {
                let _context = runtime.enter();
                serve(listener);
            }
            Self {
                runtime: Some(runtime),
                address,
            }
        }

        fn serve(router: Router) -> Self {
            Self::start(|listener| {
                tokio::spawn(async move {
                    let _ = axum::serve(listener, router).await;
                })
            })
        }

        /// The response to a request that carries what `tailscale serve`
        /// would add, and `headers` (lines ending in CRLF).
        fn get(&self, path: &str, headers: &str) -> Reply {
            use std::io::{Read, Write};
            let mut stream = std::net::TcpStream::connect(self.address).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            write!(
                stream,
                "GET {path} HTTP/1.1\r\nHost: {HOST}:8443\r\nTailscale-User-Login: me@example.com\r\n{headers}Connection: close\r\n\r\n"
            )
            .unwrap();
            let mut response = Vec::new();
            let _ = stream.read_to_end(&mut response);
            let split = response
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
                .unwrap_or(response.len());
            Reply {
                head: String::from_utf8_lossy(&response[..split]).into_owned(),
                body: response.get(split + 4..).unwrap_or_default().to_vec(),
            }
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            if let Some(runtime) = self.runtime.take() {
                runtime.shutdown_background();
            }
        }
    }

    /// Serves on a loopback port and returns the raw response to `GET /`.
    fn fetch(serve: impl FnOnce(tokio::net::TcpListener) -> tokio::task::JoinHandle<()>) -> String {
        let reply = Server::start(serve).get("/", "");
        format!("{}\r\n\r\n{}", reply.head, reply.text())
    }

    /// An install root like %LOCALAPPDATA%\Programs\cmdn whose `x64-own`
    /// folder holds the running exe, installed an hour ago.
    struct Installs {
        root: tempfile::TempDir,
        base: SystemTime,
    }

    impl Installs {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let base = SystemTime::now() - Duration::from_secs(60 * 60);
            fs::create_dir(root.path().join("x64-own")).unwrap();
            set_created(&root.path().join("x64-own"), base);
            Self { root, base }
        }

        fn exe(&self) -> PathBuf {
            self.root.path().join("x64-own").join("cmdn.exe")
        }

        fn web(&self) -> Arc<Web> {
            Arc::new(Web::new(&self.exe(), self.root.path(), Duration::ZERO))
        }

        fn serve(&self) -> (tempfile::TempDir, Server) {
            let (profile, remote) = remote();
            let router = trusted(router_with(remote, &node(), self.web()));
            (profile, Server::serve(router))
        }

        /// Installs the built web app with `marker` at the end of its page
        /// and script, `minutes` after the running exe, as `npm run register`
        /// would: a new folder with remote/web.json.
        fn add(&self, name: &str, minutes: i64, protocol: u32, marker: &str) -> PathBuf {
            let folder = self.root.path().join(name);
            let remote = folder.join("remote");
            let mut files: Vec<(String, Vec<u8>)> = assets::FILES
                .iter()
                .filter(|(file, _)| !["web.json", "index.html", "app.js"].contains(file))
                .map(|(file, bytes)| (file.to_string(), bytes.to_vec()))
                .collect();
            let built = |file| assets::get(file).unwrap_or_default();
            files.push((
                "index.html".into(),
                [built("index.html"), format!("<!-- {marker} -->").as_bytes()].concat(),
            ));
            files.push((
                "app.js".into(),
                [built("app.js"), format!("\n// {marker}\n").as_bytes()].concat(),
            ));
            let mut listed = serde_json::Map::new();
            for (file, bytes) in &files {
                let path = remote.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, bytes).unwrap();
                listed.insert(file.clone(), format!("{:x}", Sha256::digest(bytes)).into());
            }
            let manifest = json!({ "protocol": protocol, "version": marker, "files": listed });
            fs::write(remote.join("web.json"), manifest.to_string()).unwrap();
            let offset = Duration::from_secs(minutes.unsigned_abs() * 60);
            let created = if minutes < 0 {
                self.base - offset
            } else {
                self.base + offset
            };
            set_created(&folder, created);
            folder
        }
    }

    fn set_created(folder: &std::path::Path, created: SystemTime) {
        use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES,
        };
        let handle = fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(folder)
            .unwrap();
        handle
            .set_times(fs::FileTimes::new().set_created(created))
            .unwrap();
    }

    fn built_in_page() -> Vec<u8> {
        assets::get("index.html")
            .unwrap_or(assets::NOT_BUILT.as_bytes())
            .to_vec()
    }

    fn built_in_version() -> String {
        assets::get("web.json")
            .map(|manifest| {
                let manifest: Value = serde_json::from_slice(manifest).unwrap();
                manifest["version"].as_str().unwrap().to_string()
            })
            .unwrap_or_default()
    }

    #[test]
    fn the_built_in_web_app_is_served_by_default() {
        let installs = Installs::new();
        let (_profile, server) = installs.serve();
        let page = server.get("/", "");
        assert_eq!(page.status(), 200);
        assert_eq!(page.body, built_in_page());
        let version = server.get("/api/web-version", "");
        assert_eq!(version.status(), 200);
        assert_eq!(version.header("cache-control"), Some("no-store"));
        assert_eq!(version.version(), built_in_version());
    }

    #[test]
    fn a_newer_install_is_served() {
        let installs = Installs::new();
        let (_profile, server) = installs.serve();
        assert_eq!(
            server.get("/api/web-version", "").version(),
            built_in_version()
        );
        installs.add("x64-newer", 2, assets::PROTOCOL, "newer");
        let page = server.get("/", "");
        assert_eq!(page.status(), 200);
        assert!(page.text().ends_with("<!-- newer -->"), "{}", page.text());
        assert_eq!(
            page.header("content-type"),
            Some("text/html; charset=utf-8")
        );
        assert!(page.header("content-security-policy").is_some());
        let script = server.get("/app.js?v=0123456789", "");
        assert_eq!(script.status(), 200);
        assert!(script.text().ends_with("\n// newer\n"));
        assert_eq!(
            script.header("content-type"),
            Some("text/javascript; charset=utf-8")
        );
        if let Some(font) = assets::get("fonts/symbols.woff2") {
            let reply = server.get("/fonts/symbols.woff2", "");
            assert_eq!(reply.body, font);
            assert_eq!(reply.header("content-type"), Some("font/woff2"));
        }
        let version = server.get("/api/web-version", "");
        assert_eq!(version.version(), "newer");
        assert_eq!(version.header("cache-control"), Some("no-store"));
    }

    #[test]
    fn other_protocols_and_older_installs_are_ignored() {
        let installs = Installs::new();
        installs.add("x64-older", -10, assets::PROTOCOL, "older");
        installs.add("x64-next", 5, assets::PROTOCOL + 1, "next");
        // The running exe's own copy is the one built into it.
        installs.add("x64-own", 0, assets::PROTOCOL, "own");
        let (_profile, server) = installs.serve();
        assert_eq!(server.get("/", "").body, built_in_page());
        assert_eq!(
            server.get("/api/web-version", "").version(),
            built_in_version()
        );
    }

    #[test]
    fn an_incomplete_install_keeps_the_served_app() {
        let installs = Installs::new();
        let (_profile, server) = installs.serve();
        installs.add("x64-first", 1, assets::PROTOCOL, "first");
        assert_eq!(server.get("/api/web-version", "").version(), "first");
        // Still being copied: a file is missing.
        let missing = installs.add("x64-missing", 2, assets::PROTOCOL, "missing");
        let script = fs::read(missing.join("remote/app.js")).unwrap();
        fs::remove_file(missing.join("remote/app.js")).unwrap();
        // Changed after the build.
        let changed = installs.add("x64-changed", 3, assets::PROTOCOL, "changed");
        let page = fs::read(changed.join("remote/index.html")).unwrap();
        fs::write(changed.join("remote/index.html"), "<!doctype html>changed").unwrap();
        assert_eq!(server.get("/api/web-version", "").version(), "first");
        assert!(server.get("/", "").text().ends_with("<!-- first -->"));
        assert!(server.get("/app.js", "").text().ends_with("\n// first\n"));
        // Once whole, the most recent install wins.
        fs::write(missing.join("remote/app.js"), script).unwrap();
        assert_eq!(server.get("/api/web-version", "").version(), "missing");
        fs::write(changed.join("remote/index.html"), page).unwrap();
        assert_eq!(server.get("/api/web-version", "").version(), "changed");
        assert!(server.get("/", "").text().ends_with("<!-- changed -->"));
    }

    #[test]
    fn a_deleted_install_is_still_served_from_memory() {
        let installs = Installs::new();
        let (_profile, server) = installs.serve();
        let folder = installs.add("x64-gone", 1, assets::PROTOCOL, "gone");
        assert_eq!(server.get("/api/web-version", "").version(), "gone");
        fs::remove_dir_all(&folder).unwrap();
        assert_eq!(server.get("/api/web-version", "").version(), "gone");
        assert!(server.get("/", "").text().ends_with("<!-- gone -->"));
        assert!(server.get("/app.js", "").text().ends_with("\n// gone\n"));
    }

    #[test]
    fn only_listed_files_are_served() {
        let installs = Installs::new();
        let folder = installs.add("x64-listed", 1, assets::PROTOCOL, "listed");
        fs::write(folder.join("remote/extra.js"), "alert(1)").unwrap();
        fs::write(folder.join("build-id"), "secret").unwrap();
        let (_profile, server) = installs.serve();
        assert_eq!(server.get("/app.js", "").status(), 200);
        for path in [
            "/extra.js",
            "/web.json",
            "/remote/app.js",
            "/build-id",
            "/../build-id",
            "/fonts/../app.js",
            "/%2e%2e/build-id",
            "/..%2fbuild-id",
            "/..%5cbuild-id",
            "/APP.JS",
        ] {
            assert_eq!(server.get(path, "").status(), 404, "{path}");
        }
    }

    #[test]
    fn an_exe_outside_the_install_root_serves_its_own_app() {
        let installs = Installs::new();
        installs.add("x64-newer", 1, assets::PROTOCOL, "newer");
        let elsewhere = tempfile::tempdir().unwrap();
        let root = installs.root.path();
        for executable in [
            elsewhere.path().join("x64-own").join("cmdn.exe"),
            root.join("cmdn.exe"),
            root.join("x64-own").join("bin").join("cmdn.exe"),
        ] {
            let (_profile, remote) = remote();
            let web = Arc::new(Web::new(&executable, root, Duration::ZERO));
            let server = Server::serve(trusted(router_with(remote, &node(), web)));
            assert_eq!(server.get("/", "").body, built_in_page(), "{executable:?}");
            assert_eq!(
                server.get("/api/web-version", "").version(),
                built_in_version()
            );
        }
    }

    #[test]
    fn the_web_version_is_behind_the_gate() {
        let installs = Installs::new();
        let (_profile, remote) = remote();
        let router = router_with(remote, &node(), installs.web());
        let untrusted = Server::start(|listener| {
            tokio::spawn(async move {
                let service = router.into_make_service_with_connect_info::<Peer>();
                let _ = axum::serve(listener, service).await;
            })
        });
        assert_eq!(untrusted.get("/api/web-version", "").status(), 403);
        let (_profile, server) = installs.serve();
        let other_site = "Origin: https://evil.example\r\n";
        assert_eq!(server.get("/api/web-version", other_site).status(), 403);
        assert_eq!(server.get("/api/web-version", "").status(), 200);
    }

    #[test]
    fn checking_the_version_is_not_a_use_of_the_phone() {
        let (_profile, remote) = remote();
        let id = "phone".to_string();
        let seen = super::super::now_ms() - 2 * super::super::SEEN_INTERVAL;
        remote.lock().config.devices.push(super::super::Device {
            id: id.clone(),
            name: id.clone(),
            created: seen,
            last_seen: seen,
            push_subscriptions: Vec::new(),
            passkey: None,
        });
        // Sessions a moment away from going idle.
        let idle = super::super::unlock::SESSION_IDLE - Duration::from_millis(1500);
        let opened = std::time::Instant::now().checked_sub(idle).unwrap();
        let (checking, using) = {
            let mut inner = remote.lock();
            (
                inner.unlock.open(&id, opened),
                inner.unlock.open(&id, opened),
            )
        };
        let server = Server::serve(trusted(router(remote.clone(), &node())));
        let last_seen = || remote.lock().config.devices[0].last_seen;

        let reply = server.get(
            "/api/web-version",
            &format!("{SESSION_HEADER}: {checking}\r\n"),
        );
        assert_eq!(reply.status(), 200);
        assert_eq!(last_seen(), seen);
        // An API call that is a use, for contrast.
        let reply = server.get("/api/vapid", &format!("{SESSION_HEADER}: {using}\r\n"));
        assert_eq!(reply.status(), 200);
        assert!(last_seen() > seen);

        std::thread::sleep(Duration::from_secs(2));
        assert_eq!(remote.unlocked(Some(&checking)), None);
        assert!(remote.unlocked(Some(&using)).is_some());
    }

    #[test]
    fn local_programs_cannot_pose_as_tailscale() {
        let (_profile, router) = app();
        let response = fetch(|listener| {
            tokio::spawn(async move {
                let service = router.into_make_service_with_connect_info::<Peer>();
                let _ = axum::serve(listener, service).await;
            })
        });
        assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    }

    #[test]
    fn the_page_cannot_be_framed() {
        let (_profile, router) = app();
        let router = trusted(router);
        let response = fetch(|listener| {
            tokio::spawn(async move {
                let _ = axum::serve(listener, router).await;
            })
        });
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let response = response.to_ascii_lowercase();
        assert!(response.contains("x-frame-options: deny"), "{response}");
        assert!(
            response.contains(&format!(
                "content-security-policy: default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self'; connect-src 'self' wss://{HOST}:8443;"
            )),
            "{response}"
        );
        assert!(response.contains("frame-ancestors 'none'"), "{response}");
    }

    #[test]
    fn unauthenticated_sockets_are_capped() {
        let count = Arc::new(AtomicUsize::new(0));
        let permits: Vec<_> = (0..MAX_UNAUTHENTICATED)
            .map(|_| Unauthenticated::take(&count).unwrap())
            .collect();
        assert!(Unauthenticated::take(&count).is_none());
        drop(permits);
        assert_eq!(count.load(Ordering::SeqCst), 0);
        assert!(Unauthenticated::take(&count).is_some());
    }
}
