//! HTTP and WebSocket server on 127.0.0.1, reached through `tailscale serve`.

use std::{sync::Arc, time::Duration};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{
        DefaultBodyLimit, Path, Request, State,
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
    passkey::{self, Connection, Denied, LoginRequest, PasskeyError, RegistrationRequest},
    push,
    tailscale::HTTPS_PORT,
    webauthn::Party,
};
use crate::{
    clipboard,
    terminal::{Owner, PaneEvent, Shell, Size},
};

const MAX_UPLOAD: usize = 20 << 20;
const MAX_PASSKEY: usize = 64 << 10;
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
}

pub(super) fn router(remote: Arc<Remote>, node: &super::Node) -> Router {
    let host = format!("{}:{HTTPS_PORT}", node.host);
    let app = App {
        remote,
        gate: Arc::new(Gate {
            origin: format!("https://{host}"),
            host,
            login: node.login.clone(),
            rp_id: node.host.clone(),
        }),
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
        .route("/api/push", post(subscribe).delete(unsubscribe))
        .route(
            "/api/upload",
            post(upload).layer(DefaultBodyLimit::max(MAX_UPLOAD)),
        )
        .route("/api/ws", get(websocket))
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

/// Only requests that came through this PC's `tailscale serve` from the
/// PC owner's own Tailscale account get through.
async fn gate(State(app): State<App>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    if !header_is(headers, header::HOST, &app.gate.host)
        || !header_is(headers, "tailscale-user-login", &app.gate.login)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn unpaired() -> Response {
    error(StatusCode::UNAUTHORIZED, "このスマホは登録されていません。")
}

fn locked() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": "ロックを解除してください。", "reauth": true })),
    )
        .into_response()
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
}

/// The paired device of a request, by its token alone.
fn device(app: &App, headers: &HeaderMap) -> Result<String, Response> {
    bearer(headers)
        .and_then(|token| app.remote.token_device(token))
        .ok_or_else(unpaired)
}

/// The device of a request that also carries a live session.
fn unlocked(app: &App, headers: &HeaderMap) -> Result<String, Response> {
    let token = bearer(headers).ok_or_else(unpaired)?;
    let session = headers
        .get(SESSION_HEADER)
        .and_then(|value| value.to_str().ok());
    app.remote
        .unlocked(token, session)
        .map_err(|denied| match denied {
            Denied::Token => unpaired(),
            Denied::Session => locked(),
        })
}

fn passkey_error(failure: PasskeyError) -> Response {
    match failure {
        PasskeyError::Unpaired => unpaired(),
        PasskeyError::Exists => error(
            StatusCode::CONFLICT,
            "このスマホのパスキーはすでに登録されています。",
        ),
        PasskeyError::Missing => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "このスマホのパスキーがまだ登録されていません。",
                "needsPasskey": true,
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
    let device = match device(&app, &headers) {
        Ok(device) => device,
        Err(response) => return response,
    };
    match app.remote.register_options(&device, &app.gate.party()) {
        Ok(options) => Json(options).into_response(),
        Err(failure) => passkey_error(failure),
    }
}

async fn register(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    let device = match device(&app, &headers) {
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
        Ok(session) => Json(passkey::unlocked(session)).into_response(),
        Err(failure) => passkey_error(failure),
    }
}

async fn login_options(State(app): State<App>, headers: HeaderMap) -> Response {
    let device = match device(&app, &headers) {
        Ok(device) => device,
        Err(response) => return response,
    };
    match app.remote.login_options(&device, &app.gate.party()) {
        Ok(options) => Json(options).into_response(),
        Err(failure) => passkey_error(failure),
    }
}

async fn login(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    let device = match device(&app, &headers) {
        Ok(device) => device,
        Err(response) => return response,
    };
    let request: LoginRequest = match parse(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    match app.remote.login(&device, &app.gate.party(), &request) {
        Ok(session) => Json(passkey::unlocked(session)).into_response(),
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
        Ok((token, id, name)) => {
            Json(json!({ "token": token, "device": { "id": id, "name": name } })).into_response()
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
    let Ok(request) = serde_json::from_slice::<SubscribeRequest>(&body) else {
        return error(
            StatusCode::BAD_REQUEST,
            "通知の登録内容を読み取れませんでした。",
        );
    };
    if push::subscription(&request.subscription).is_none() {
        return error(
            StatusCode::BAD_REQUEST,
            "通知の登録内容を読み取れませんでした。",
        );
    }
    app.remote.set_push(&id, Some(request.subscription));
    Json(json!({})).into_response()
}

async fn unsubscribe(State(app): State<App>, headers: HeaderMap) -> Response {
    match unlocked(&app, &headers) {
        Ok(id) => {
            app.remote.set_push(&id, None);
            Json(json!({})).into_response()
        }
        Err(response) => response,
    }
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

fn file(path: &str, bytes: &'static [u8]) -> Response {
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
    response
}

async fn index() -> Response {
    match assets::get("index.html") {
        Some(bytes) => file("index.html", bytes),
        None => file("index.html", assets::NOT_BUILT.as_bytes()),
    }
}

async fn asset(Path(path): Path<String>) -> Response {
    match assets::get(&path) {
        Some(bytes) => file(&path, bytes),
        None => StatusCode::NOT_FOUND.into_response(),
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
    upgrade
        .max_message_size(MAX_MESSAGE)
        .on_upgrade(move |socket| session(app.remote, socket))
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
async fn first_frame(remote: &Arc<Remote>, socket: &mut WebSocket) -> Result<Connection, Denied> {
    #[derive(Deserialize)]
    struct Auth {
        r#type: String,
        token: String,
        #[serde(default)]
        session: Option<String>,
    }
    let message = tokio::time::timeout(AUTH_TIMEOUT, socket.recv())
        .await
        .ok()
        .flatten()
        .and_then(Result::ok);
    let Some(Message::Text(message)) = message else {
        return Err(Denied::Token);
    };
    let auth: Auth = serde_json::from_str(&message).map_err(|_| Denied::Token)?;
    if auth.r#type != "auth" {
        return Err(Denied::Token);
    }
    match auth.session {
        Some(session) => remote.connect(&auth.token, &session),
        None => match remote.token_device(&auth.token) {
            Some(_) => Err(Denied::Session),
            None => Err(Denied::Token),
        },
    }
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

async fn session(remote: Arc<Remote>, mut socket: WebSocket) {
    // Subscribe first so that a revocation during authentication is not missed.
    let mut broadcasts = remote.broadcast.subscribe();
    let connection = match first_frame(&remote, &mut socket).await {
        Ok(connection) => connection,
        Err(Denied::Token) => {
            let _ = socket
                .send(text(
                    json!({ "type": "error", "message": "このスマホは登録されていません。" }),
                ))
                .await;
            let _ = socket.send(close(CLOSE_UNAUTHORIZED, "unauthorized")).await;
            return;
        }
        Err(Denied::Session) => {
            let _ = socket
                .send(text(json!({
                    "type": "error",
                    "message": "ロックを解除してください。",
                    "reauth": true,
                })))
                .await;
            let _ = socket.send(close(CLOSE_LOCKED, "locked")).await;
            return;
        }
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
                    connection.activity();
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
