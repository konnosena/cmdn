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

use super::{Broadcast, Remote, assets, auth::PairError, push, tailscale::HTTPS_PORT};
use crate::{
    clipboard,
    terminal::{Owner, PaneEvent, Shell, Size},
};

const MAX_UPLOAD: usize = 20 << 20;
const MAX_MESSAGE: usize = 1 << 20;
const AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const PANE_QUEUE: usize = 256;
const CLOSE_UNAUTHORIZED: u16 = 4401;

struct Gate {
    host: String,
    origin: String,
    login: String,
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
        }),
    };
    Router::new()
        .route("/api/pair", post(pair))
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

fn device(app: &App, headers: &HeaderMap) -> Result<String, Response> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .and_then(|token| app.remote.authenticate(token.trim()))
        .ok_or_else(|| error(StatusCode::UNAUTHORIZED, "このスマホは登録されていません。"))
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
    if let Err(response) = device(&app, &headers) {
        return response;
    }
    Json(json!({ "publicKey": app.remote.vapid_public_key() })).into_response()
}

#[derive(Deserialize)]
struct SubscribeRequest {
    subscription: Value,
}

async fn subscribe(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    let id = match device(&app, &headers) {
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
    match device(&app, &headers) {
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
    if let Err(response) = device(&app, &headers) {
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

async fn first_frame(remote: &Remote, socket: &mut WebSocket) -> Option<String> {
    #[derive(Deserialize)]
    struct Auth {
        r#type: String,
        token: String,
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
    remote.authenticate(&auth.token)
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
    let Some(device) = first_frame(&remote, &mut socket).await else {
        let _ = socket
            .send(text(
                json!({ "type": "error", "message": "認証に失敗しました。" }),
            ))
            .await;
        let _ = socket.send(close(CLOSE_UNAUTHORIZED, "unauthorized")).await;
        return;
    };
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
                    handle(&remote, &mut socket, &mut attachment, &message).await
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => Ok(()),
            },
            broadcast = broadcasts.recv() => match broadcast {
                Ok(Broadcast::State(state)) => {
                    socket.send(Message::Text(state.as_ref().into())).await
                }
                Ok(Broadcast::Revoked(id)) if id == device => {
                    let _ = socket
                        .send(text(json!({ "type": "error", "message": "このスマホの登録は削除されました。" })))
                        .await;
                    let _ = socket.send(close(CLOSE_UNAUTHORIZED, "revoked")).await;
                    break;
                }
                Ok(Broadcast::Revoked(_)) => Ok(()),
                Ok(Broadcast::Shutdown) | Err(RecvError::Closed) => {
                    let _ = socket.send(close(1001, "stopped")).await;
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
}
