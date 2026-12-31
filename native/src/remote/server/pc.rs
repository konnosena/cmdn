//! Desktop sharing on one explicitly selected LAN or Tailscale address.
//! Each invitation contains a fresh random Noise PSK. It never goes over the socket.
mod identity;
pub(super) mod trust;
use super::*;
use crate::remote::auth;
use base64ct::{Base64UrlUnpadded, Encoding};
use futures_util::{SinkExt, StreamExt};
use std::net::Ipv4Addr;
use tauri::ipc::{Channel, InvokeResponseBody};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::Notify,
    time::timeout,
};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
pub(in crate::remote) use trust::{clear_trust, devices, forget, history, set_days};

const PORT: u16 = 47824;
const IDLE: Duration = Duration::from_secs(15 * 60);
// A long session keeps its device registered.
const TOUCH: Duration = Duration::from_secs(60 * 60);
const CHUNK: usize = 60 * 1024;
const LIMIT: usize = 4 << 20;
type Error = Box<dyn std::error::Error + Send + Sync>;

fn private(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_private() || ip.is_link_local() || (a == 100 && (64..128).contains(&b))
}

pub(in crate::remote) fn addresses() -> Result<Vec<Ipv4Addr>, String> {
    let mut ips = Vec::new();
    for interface in if_addrs::get_if_addrs().map_err(|e| e.to_string())? {
        if let std::net::IpAddr::V4(ip) = interface.ip()
            && private(ip)
            && !ips.contains(&ip)
        {
            ips.push(ip);
        }
    }
    ips.sort_by_key(|ip| (ip.is_link_local(), ip.octets()[0] == 100));
    Ok(ips)
}

fn parse(invite: &str) -> Option<(Ipv4Addr, [u8; 32])> {
    let (address, code) = invite.trim().strip_prefix("cmdn2:")?.split_once(':')?;
    let ip = address.parse().ok()?;
    if !private(ip) || code.len() != 43 {
        return None;
    }
    Some((
        ip,
        Base64UrlUnpadded::decode_vec(code).ok()?.try_into().ok()?,
    ))
}

pub(super) struct Audit<'a>(&'a Remote, String, bool);
impl<'a> Audit<'a> {
    pub(super) fn begin(remote: &'a Remote, peer: String, incoming: bool) -> Self {
        trust::log(remote, &peer, "接続", incoming);
        Self(remote, peer, incoming)
    }
}
impl Drop for Audit<'_> {
    fn drop(&mut self) {
        trust::log(self.0, &self.1, "切断", self.2);
    }
}

// A peer that vanishes without closing (Wi-Fi change, sleep) is noticed in about two minutes.
fn keepalive(stream: &TcpStream) {
    let probes = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(60))
        .with_interval(Duration::from_secs(20))
        .with_retries(3);
    // The probe count needs Windows 10 1703; older systems keep their default of 10.
    let _ = socket2::SockRef::from(stream).set_tcp_keepalive(&probes);
}

struct Link {
    android_version: u32,
    /// The Android app takes a terminal's width (0.6.1 and later say so in their proof).
    android_width: bool,
    /// The number this link takes terminals with, while its session runs.
    client: Option<u64>,
    channel: Vec<u8>,
    identity: Option<identity::Identity>,
    // The saved registration this host-side link belongs to.
    device: Option<String>,
    wire: Framed<TcpStream, LengthDelimitedCodec>,
    noise: snow::TransportState,
    partial: Vec<u8>,
    buffer: Vec<u8>,
}

impl Link {
    async fn handshake(stream: TcpStream, key: &[u8; 32], client: bool) -> Result<Self, Error> {
        stream.set_nodelay(true)?;
        keepalive(&stream);
        let mut wire = LengthDelimitedCodec::builder()
            .length_field_type::<u16>()
            .new_framed(stream);
        let builder = snow::Builder::new("Noise_NNpsk0_25519_ChaChaPoly_SHA256".parse()?)
            .prologue(b"cmdn desktop 2")?
            .psk(0, key)?;
        let mut state = if client {
            builder.build_initiator()?
        } else {
            builder.build_responder()?
        };
        let mut buffer = vec![0; 65535];
        for writing in [client, !client] {
            if writing {
                let len = state.write_message(&[], &mut buffer)?;
                wire.send(Bytes::copy_from_slice(&buffer[..len])).await?;
            } else {
                let frame = wire.next().await.ok_or("closed")??;
                if state.read_message(&frame, &mut buffer)? != 0 {
                    return Err("invalid handshake".into());
                }
            }
        }
        let mut link = Self {
            android_version: 0,
            android_width: false,
            client: None,
            channel: state.get_handshake_hash().to_vec(),
            identity: None,
            device: None,
            wire,
            noise: state.into_transport_mode()?,
            partial: vec![],
            buffer,
        };
        // Confirm possession of the session key before consuming the invitation.
        if client {
            link.write(b"ready").await?;
        } else if link.read().await? != b"ready" {
            return Err("invalid confirmation".into());
        }
        Ok(link)
    }

    async fn write(&mut self, data: &[u8]) -> Result<(), Error> {
        if data.is_empty() || data.len() > LIMIT {
            return Err("invalid length".into());
        }
        for (i, chunk) in data.chunks(CHUNK).enumerate() {
            let mut record = Vec::with_capacity(chunk.len() + 1);
            record.push(u8::from((i + 1) * CHUNK >= data.len()));
            record.extend_from_slice(chunk);
            let n = self.noise.write_message(&record, &mut self.buffer)?;
            timeout(
                Duration::from_secs(15),
                self.wire.send(Bytes::copy_from_slice(&self.buffer[..n])),
            )
            .await??;
        }
        Ok(())
    }

    // Keep incomplete messages across select! cancellations, including large pane replays.
    async fn read(&mut self) -> Result<Vec<u8>, Error> {
        loop {
            let frame = self.wire.next().await.ok_or("closed")??;
            let n = self.noise.read_message(&frame, &mut self.buffer)?;
            if n < 2 || self.partial.len() + n - 1 > LIMIT {
                return Err("invalid length".into());
            }
            self.partial.extend_from_slice(&self.buffer[1..n]);
            match self.buffer[0] {
                1 => return Ok(std::mem::take(&mut self.partial)),
                0 if n == CHUNK + 1 => {}
                _ => return Err("invalid record".into()),
            }
        }
    }
}

impl TerminalSink for Link {
    // Android before 0.6.1 sent resize and claim on attach while it showed the
    // PC's width. Ignore both from those.
    fn sizer(&self) -> Option<u64> {
        let android = self
            .identity
            .as_ref()
            .is_some_and(identity::Identity::android);
        self.client.filter(|_| !android || self.android_width)
    }
    async fn send(&mut self, message: Message) -> Result<(), axum::Error> {
        let mut packet = vec![u8::from(matches!(message, Message::Binary(_)))];
        packet.extend_from_slice(&message.into_data());
        self.write(&packet).await.map_err(axum::Error::new)
    }
}

#[derive(Clone)]
enum Access {
    Enroll([u8; 32]),
    Saved {
        devices: Arc<Vec<trust::Device>>,
        // The device whose session is open: only it may connect meanwhile,
        // to replace that session.
        live: Option<String>,
        // When the last of them lapses unless used, in ms since the epoch.
        until: u64,
    },
}

// Another saved device that waits for the open session to end. Not a failure.
#[derive(Debug)]
struct Busy;
impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("busy")
    }
}
impl std::error::Error for Busy {}

impl Access {
    // Lapsed devices are already gone from the list.
    fn saved(remote: &Remote) -> Result<Self, String> {
        let days = trust::days(remote)?;
        let devices: Vec<_> = trust::list(remote)?
            .into_iter()
            .filter(|d| d.identity.is_some() && d.incoming)
            .collect();
        let Some(last) = devices.iter().map(|d| d.last_used).max() else {
            return Err("登録した端末がありません。".into());
        };
        Ok(Self::Saved {
            devices: Arc::new(devices),
            live: None,
            until: last.saturating_add(u64::from(days) * crate::remote::DAY),
        })
    }

    async fn authenticate(&self, mut stream: TcpStream) -> Result<(Link, Option<String>), Error> {
        let (key, record) = match self {
            Self::Enroll(key) => (key, None),
            Self::Saved { devices, live, .. } => {
                // The public selector only chooses a key. Noise still authenticates both endpoints.
                let mut id = [0; 12];
                stream.read_exact(&mut id).await?;
                let device = devices
                    .iter()
                    .find(|d| d.id.as_bytes() == id)
                    .ok_or("unknown device")?;
                if live.as_ref().is_some_and(|live| live != &device.id) {
                    return Err(Busy.into());
                }
                (&device.key, Some(device))
            }
        };
        let mut link = Link::handshake(stream, key, false).await?;
        link.identity = record.and_then(|d| d.identity.clone());
        link.device = record.map(|d| d.id.clone());
        Ok((link, record.map(|device| device.name.clone())))
    }
}

pub(in crate::remote) async fn start(
    remote: Arc<Remote>,
    ip: Ipv4Addr,
    mode: &str,
) -> Result<String, String> {
    let mut guard = crate::pc_security::guard()?;
    if !addresses()?.contains(&ip) {
        return Err("共有するアドレスを選び直してください。".into());
    }
    let listener = TcpListener::bind((ip, PORT))
        .await
        .map_err(|e| format!("待ち受けを開始できません。{e}"))?;
    // Serialize snapshot creation with revocation so a removed key cannot start a new listener.
    let mut active = remote.pc.lock().unwrap();
    if active.is_some() {
        return Err("共有中です。".into());
    }
    let key = auth::random_bytes::<32>();
    let (access, invitation) = match mode {
        "enroll" => (
            Access::Enroll(key),
            format!("cmdn2:{ip}:{}", Base64UrlUnpadded::encode_string(&key)),
        ),
        "saved" => (Access::saved(&remote)?, String::new()),
        _ => return Err("共有方法が不明です。".into()),
    };
    let stop = Arc::new(Notify::new());
    *active = Some(stop.clone());
    drop(active);
    tokio::spawn(async move {
        let reason = tokio::select! {
            biased;
            _ = stop.notified() => "共有を終了しました。",
            _=guard.changed()=>"Windows のロックにより共有を終了しました。",
            reason = run(&remote, listener, access) => reason,
        };
        // A cancelled approval drops its receiver. Phone approvals are independent.
        remote.pc.lock().unwrap().take();
        (remote.emit)("pc-status", json!({"connected":false, "reason":reason}));
    });
    Ok(invitation)
}

#[derive(Default)]
struct Failures(std::collections::HashMap<Ipv4Addr, (std::time::Instant, u8)>);
impl Failures {
    fn blocked(&mut self, ip: Ipv4Addr) -> bool {
        self.0
            .retain(|_, (start, _)| start.elapsed() < Duration::from_secs(60));
        self.0
            .get(&ip)
            .map_or(self.0.len() >= 256, |(_, count)| *count >= 5)
    }
    fn failed(&mut self, ip: Ipv4Addr) -> u8 {
        let entry = self.0.entry(ip).or_insert((std::time::Instant::now(), 0));
        entry.1 = entry.1.saturating_add(1);
        entry.1
    }
}

// Handshakes still pending when this returns are dropped.
async fn accept(
    remote: &Remote,
    failures: &mut Failures,
    listener: &TcpListener,
    access: Access,
) -> std::io::Result<(Link, Ipv4Addr, Option<String>)> {
    let mut pending = tokio::task::JoinSet::<(Ipv4Addr, Result<_, Error>)>::new();
    loop {
        tokio::select! {
            result = pending.join_next(), if !pending.is_empty() => match result {
                Some(Ok((ip, Ok((link, name))))) => {
                    if !failures.blocked(ip) {return Ok((link,ip,name));}
                }
                Some(Ok((_, Err(error)))) if error.is::<Busy>() => {}
                Some(Ok((ip, Err(_)))) => {
                    let count=failures.failed(ip);
                    if count<=5 {
                        trust::log(remote,&ip.to_string(),if count==5 {"認証失敗・一時ブロック"}else{"認証失敗"},true);
                    }
                }
                _ => {}
            },
            request = listener.accept(), if pending.len() < MAX_UNAUTHENTICATED => {
                let (stream, peer) = request?;
                let std::net::IpAddr::V4(ip) = peer.ip() else {continue;};
                if !private(ip) && !ip.is_loopback() {continue;}
                if failures.blocked(ip){continue;}
                let access=access.clone();
                pending.spawn(async move {
                    let outcome=async {
                    let (mut link,name) = timeout(AUTH_TIMEOUT, access.authenticate(stream)).await??;
                    let expected=link.identity.take();
                    timeout(Duration::from_secs(150),identity::verify(&mut link,expected.as_ref())).await??;
                    Ok::<_, Error>((link,name))
                    }.await;
                    (ip,outcome)
                });
            }
        }
    }
}

async fn run(remote: &Remote, listener: TcpListener, mut access: Access) -> &'static str {
    let Ok(address) = listener.local_addr() else {
        return "アドレスを取得できません。";
    };
    let mut listener = Some(listener);
    let mut failures = Failures::default();
    // A fully authenticated link from the device of the session it replaced.
    let mut replacement = None;
    loop {
        let enroll = matches!(access, Access::Enroll(_));
        let (mut link, ip, mut name) = match replacement.take() {
            Some(admitted) => admitted,
            None => {
                let lifetime = match &access {
                    Access::Saved { until, .. } => {
                        Duration::from_millis(until.saturating_sub(crate::remote::now_ms()))
                    }
                    Access::Enroll(_) => auth::CODE_LIFETIME,
                };
                let Some(socket) = &listener else {
                    return "待ち受けを再開できません。共有を開始し直してください。";
                };
                let result = match timeout(
                    lifetime,
                    accept(remote, &mut failures, socket, access.clone()),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) if enroll => return "招待の有効期限が切れました。",
                    // The period may have been lengthened since.
                    Err(_) => match Access::saved(remote) {
                        Ok(fresh) => {
                            access = fresh;
                            continue;
                        }
                        Err(_) => return "登録した端末の有効期限が切れました。",
                    },
                };
                let Ok(admitted) = result else {
                    return "待ち受けを終了しました。";
                };
                // An invitation admits one peer; close the port while it is used.
                if enroll {
                    listener = None;
                }
                admitted
            }
        };
        // The listener's snapshot may still hold a device removed or lapsed since.
        if let Some(id) = &link.device
            && !trust::touch(remote, id, None)
        {
            continue;
        }
        if enroll {
            match timeout(
                Duration::from_secs(110),
                trust::enroll_host(remote, &mut link, ip),
            )
            .await
            {
                Ok(Ok(peer)) => name = Some(peer),
                _ => return "端末を登録できませんでした。新しい招待でやり直してください。",
            }
        }
        let peer = name
            .as_ref()
            .map_or_else(|| ip.to_string(), |name| format!("{name} ({ip})"));
        let device = link.device.clone();
        let label = name.unwrap_or_else(|| ip.to_string());
        (remote.emit)(
            "pc-status",
            json!({"connected":true,"peer":peer,"name":label,"device":device}),
        );
        // A saved device whose connection died may reconnect and replace its
        // own session.
        let takeover = device.clone().and_then(|id| match Access::saved(remote) {
            Ok(Access::Saved { devices, until, .. }) => Some(Access::Saved {
                devices,
                live: Some(id),
                until,
            }),
            _ => None,
        });
        if takeover.is_some() && listener.is_none() {
            listener = TcpListener::bind(address).await.ok();
        }
        {
            let _audit = Audit::begin(remote, peer, true);
            let client = Client::new(remote, label);
            link.client = Some(client.id);
            let mut viewer = Viewer(remote, None);
            let live = async {
                let keep = async {
                    let Some(id) = &device else {
                        return std::future::pending::<()>().await;
                    };
                    loop {
                        tokio::time::sleep(TOUCH).await;
                        trust::touch(remote, id, None);
                    }
                };
                tokio::select! {
                    _ = session(remote, &mut link, &mut viewer.1) => {},
                    _ = keep => {},
                }
            };
            replacement = match (takeover, &listener) {
                (Some(only), Some(socket)) => tokio::select! {
                    _ = live => None,
                    Ok(admitted) = accept(remote, &mut failures, socket, only) => Some(admitted),
                },
                _ => {
                    live.await;
                    None
                }
            };
        }
        drop(link);
        if let Some(id) = &device {
            trust::touch(remote, id, None);
        }
        let Ok(saved) = Access::saved(remote) else {
            return "待ち受けを終了しました。";
        };
        access = saved;
        if replacement.is_none() {
            if listener.is_none() {
                match TcpListener::bind(address).await {
                    Ok(socket) => listener = Some(socket),
                    Err(_) => return "待ち受けを再開できません。共有を開始し直してください。",
                }
            }
            (remote.emit)("pc-status", json!({"waiting":true,"address":address.ip()}));
        }
    }
}

struct Viewer<'a>(&'a Remote, Option<Attachment>);
impl Drop for Viewer<'_> {
    fn drop(&mut self) {
        detach(self.0, &mut self.1);
    }
}

// An authenticated, registered Android client opts in by reporting its
// installed (or already downloaded) version. Packet 2 is reserved for APKs.
fn android_update(bundle: &[u8], current: u32, registered: bool) -> Option<&[u8]> {
    if !registered || current == 0 || bundle.len() < 8 || bundle.len() - 4 >= LIMIT {
        return None;
    }
    let code = u32::from_be_bytes(bundle[..4].try_into().ok()?);
    (code > current && bundle[4..].starts_with(b"PK\x03\x04")).then_some(&bundle[4..])
}

#[test]
fn android_update_only_for_registered_older_clients() {
    let bundle = b"\x00\x00\x00\x02PK\x03\x04";
    assert_eq!(android_update(bundle, 1, true), Some(&bundle[4..]));
    for (version, registered) in [(0, true), (1, false), (2, true), (3, true)] {
        assert!(android_update(bundle, version, registered).is_none());
    }
    assert!(android_update(&[], 1, true).is_none());
}

async fn session(
    remote: &Remote,
    socket: &mut Link,
    attachment: &mut Option<Attachment>,
) -> Result<(), Error> {
    let mut changes = remote.broadcast.subscribe();
    socket.send(state(remote)).await?;
    if let Some(apk) = android_update(
        assets::ANDROID_UPDATE,
        socket.android_version,
        socket.device.is_some(),
    ) {
        let mut packet = Vec::with_capacity(1 + apk.len());
        packet.push(2);
        packet.extend_from_slice(apk);
        socket.write(&packet).await?;
    }
    let idle = tokio::time::sleep(IDLE);
    tokio::pin!(idle);
    loop {
        tokio::select! {
            _ = &mut idle => break,
            message = socket.read() => {
                let message = message?;
                if message.len() > MAX_MESSAGE { break; }
                idle.as_mut().reset(tokio::time::Instant::now() + IDLE);
                handle(remote, socket, attachment, std::str::from_utf8(&message)?).await?;
            },
            change = changes.recv() => match change {
                Ok(Broadcast::State) | Err(RecvError::Lagged(_)) => {
                    socket.send(state(remote)).await?;
                }
                Err(RecvError::Closed) => break,
                _ => {}
            },
            event = next_event(attachment) => forward(remote,socket,attachment,event).await?,
        }
    }
    Ok(())
}

pub(in crate::remote) async fn connect(
    remote: Arc<Remote>,
    invite: String,
    saved: Option<String>,
    output: Channel,
    window: tauri::WebviewWindow,
    guard: tokio::sync::watch::Receiver<bool>,
) -> Result<(), String> {
    let invite = invite.trim();
    let (ip, key, peer) = if let Some(id) = &saved {
        let device = trust::list(&remote)?
            .into_iter()
            .find(|d| !d.incoming && &d.id == id)
            .ok_or("登録がありません。")?;
        let ip = invite
            .parse()
            .ok()
            .filter(|ip| private(*ip))
            .ok_or("接続先のIPv4アドレスを確認してください。")?;
        if device.identity.is_none() {
            return Err("旧版の登録です。再登録してください。".into());
        }
        (ip, device.key, format!("{} ({ip})", device.name))
    } else {
        let (ip, key) = parse(invite).ok_or("招待の形式を確認してください。")?;
        (ip, key, ip.to_string())
    };
    // This PC may be hosting at the same time, but never connects to itself.
    if addresses().unwrap_or_default().contains(&ip) {
        return Err("このPCのアドレスです。接続先のIPv4アドレスを確認してください。".into());
    }
    let hwnd = window.hwnd().map_err(|e| e.to_string())?.0 as usize;
    let mut link = timeout(Duration::from_secs(10), async {
        let mut stream = TcpStream::connect((ip, PORT)).await?;
        if let Some(id) = &saved {
            stream.write_all(id.as_bytes()).await?;
        }
        Link::handshake(stream, &key, true).await
    })
    .await
    .map_err(|_| "接続がタイムアウトしました。")?
    .map_err(|_| "接続できません。招待とネットワーク設定を確認してください。")?;
    timeout(
        Duration::from_secs(150),
        identity::send(&mut link, remote.clone(), hwnd),
    )
    .await
    .map_err(|_| "本人確認がタイムアウトしました。")??;
    match &saved {
        // The host accepted it: a successful connection, from the address used now.
        Some(id) => {
            trust::touch(&remote, id, Some(ip));
        }
        None => timeout(
            Duration::from_secs(120),
            trust::enroll_client(&remote, &mut link, ip),
        )
        .await
        .map_err(|_| "PCの登録がタイムアウトしました。")?
        .map_err(|e| format!("PCの登録に失敗しました。{e}"))?,
    }
    relay(
        remote,
        link,
        peer,
        move |packet| output.send(InvokeResponseBody::Raw(packet)).is_ok(),
        guard,
    )
}

/// Carries an established outgoing link in the background: what the desktop
/// sends through `remote.client` goes to the other PC, and what it sends back
/// goes to `output`, until either side ends or Windows locks. Whether this PC
/// is hosting at the same time makes no difference.
fn relay(
    remote: Arc<Remote>,
    mut link: Link,
    peer: String,
    output: impl Fn(Vec<u8>) -> bool + Send + Sync + 'static,
    mut guard: tokio::sync::watch::Receiver<bool>,
) -> Result<(), String> {
    let (tx, mut rx) = mpsc::channel::<String>(256);
    {
        let mut active = remote.client.lock().unwrap();
        if active.is_some() {
            return Err("すでに接続しています。".into());
        }
        *active = Some(tx.clone());
    }
    let weak = tx.downgrade();
    drop(tx);
    tokio::spawn(async move {
        let audit = Audit::begin(&remote, peer, false);
        let transfer = async {
            loop {
                tokio::select! {
                    input = rx.recv() => {
                        let Some(input) = input else { break };
                        if rx.is_closed() || link.write(input.as_bytes()).await.is_err() { break; }
                    }
                    packet = link.read() => {
                        let Ok(packet) = packet else { break };
                        if !output(packet) { break; }
                    }
                }
            }
        };
        tokio::select! {
            biased;
            _=guard.changed()=>{},
            _=transfer=>{},
        }
        drop(link);
        drop(audit);
        let mut active = remote.client.lock().unwrap();
        if active
            .as_ref()
            .is_some_and(|sender| weak.upgrade().is_some_and(|tx| sender.same_channel(&tx)))
        {
            active.take();
        }
        output(vec![2]);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invitations_are_restricted_to_local_addresses_and_full_keys() {
        let code = Base64UrlUnpadded::encode_string(&[23; 32]);
        for ip in [
            "192.168.1.2",
            "10.0.0.1",
            "172.31.0.2",
            "100.64.0.1",
            "169.254.0.1",
        ] {
            assert_eq!(parse(&format!("cmdn2:{ip}:{code}")).unwrap().1, [23; 32]);
            // One-time invitations are gone: every invitation registers the device.
            assert!(parse(&format!("cmdn1:{ip}:{code}")).is_none());
        }
        for ip in [
            "127.0.0.1",
            "0.0.0.0",
            "8.8.8.8",
            "100.128.0.1",
            "example.org",
        ] {
            assert!(parse(&format!("cmdn2:{ip}:{code}")).is_none());
        }
        assert!(parse("cmdn2:192.168.1.1:short").is_none());
    }

    #[tokio::test]
    async fn wrong_key_does_not_consume_invitation_and_only_one_peer_is_admitted() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let key = auth::random_bytes();
        let server = tokio::spawn(async move {
            let profile = tempfile::tempdir().unwrap();
            let host = test_remote(&profile);
            let mut failures = Failures::default();
            let accepted = accept(&host, &mut failures, &listener, Access::Enroll(key))
                .await
                .unwrap()
                .0;
            assert_eq!(history(&host).unwrap()[0]["event"], "認証失敗");
            accepted
        });
        let wrong = TcpStream::connect(addr).await.unwrap();
        assert!(
            timeout(AUTH_TIMEOUT, identity::client(wrong, &[0; 32], true))
                .await
                .unwrap()
                .is_err()
        );
        let mut client = identity::client(TcpStream::connect(addr).await.unwrap(), &key, true)
            .await
            .unwrap();
        let mut host = timeout(AUTH_TIMEOUT, server).await.unwrap().unwrap();
        let large = vec![42; (1 << 20) + 1];
        let (sent, received) = tokio::join!(host.write(&large), client.read());
        sent.unwrap();
        assert_eq!(received.unwrap(), large);
        client.write(b"input").await.unwrap();
        assert_eq!(host.read().await.unwrap(), b"input");
        drop(client);
        drop(host);
        assert!(TcpStream::connect(addr).await.is_err());
    }

    #[tokio::test]
    async fn desktop_lists_and_opens_tabs_while_phone_is_off() {
        let profile = tempfile::tempdir().unwrap();
        let (events, mut received) = mpsc::unbounded_channel();
        let remote = Remote::new(
            profile.path().into(),
            crate::terminal::Terminals::default(),
            Arc::new(move |event, payload| {
                let _ = events.send((event.to_string(), payload));
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let device = saved_device(&remote, identity::windows_identity());
        let access = Access::saved(&remote).unwrap();
        let host = remote.clone();
        let server = tokio::spawn(async move { run(&host, listener, access).await });
        let mut client = identity::client(selected(addr, &device.id).await, &device.key, true)
            .await
            .unwrap();
        let initial = client.read().await.unwrap();
        assert_eq!(initial[0], 0);
        let tree = json!({"workspaces":[{"path":"work","tabs":[]}]});
        remote.publish(tree.clone());
        let update = timeout(AUTH_TIMEOUT, client.read()).await.unwrap().unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&update[1..]).unwrap()["state"],
            tree
        );
        client
            .write(br#"{"type":"open-tab","workspace":"work","shell":"cmd"}"#)
            .await
            .unwrap();
        assert_eq!(received.recv().await.unwrap().0, "pc-status");
        let event = timeout(AUTH_TIMEOUT, received.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.0, "remote-open-tab");
        assert_eq!(event.1["workspace"], "work");
        drop(client);
        server.abort();
    }
    #[tokio::test]
    async fn android_lists_and_resumes_sessions() {
        use crate::remote::tests::{
            CLAUDE_SESSION, OPENCODE_SESSION, listed_sessions, scanned_sessions,
        };
        let profile = tempfile::tempdir().unwrap();
        let (events, mut received) = mpsc::unbounded_channel();
        let remote = Remote::new(
            profile.path().into(),
            crate::terminal::Terminals::default(),
            Arc::new(move |event, payload| {
                let _ = events.send((event.to_string(), payload));
            }),
        );
        scanned_sessions(&remote);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let device = saved_device(&remote, identity::android_identity());
        let access = Access::saved(&remote).unwrap();
        let host = remote.clone();
        let server = tokio::spawn(async move { run(&host, listener, access).await });
        let mut client = identity::android_client(selected(addr, &device.id).await, &device.key)
            .await
            .unwrap();
        let message = |packet: Vec<u8>| {
            assert_eq!(packet[0], 0);
            serde_json::from_slice::<Value>(&packet[1..]).unwrap()
        };
        let state = message(client.read().await.unwrap());
        assert_eq!(
            (&state["type"], &state["sessions"]),
            (&json!("state"), &json!(true))
        );
        client.write(br#"{"type":"sessions"}"#).await.unwrap();
        assert_eq!(message(client.read().await.unwrap()), listed_sessions());
        let resume = json!({ "type": "resume-session", "tool": "opencode", "id": OPENCODE_SESSION, "path": r"C:\Windows" });
        client.write(resume.to_string().as_bytes()).await.unwrap();
        let unknown = json!({ "type": "resume-session", "tool": "claude", "id": CLAUDE_SESSION.replace('3', "4") });
        client.write(unknown.to_string().as_bytes()).await.unwrap();
        assert_eq!(
            message(client.read().await.unwrap())["message"],
            "セッションが見つかりません。"
        );
        let mut resumed = Vec::new();
        while let Ok((event, payload)) = received.try_recv() {
            if event == "remote-resume-session" {
                resumed.push(payload);
            }
        }
        assert_eq!(
            resumed,
            [
                json!({ "tool": "opencode", "id": OPENCODE_SESSION, "cwd": r"C:\Users\me\プロジェクト" })
            ]
        );
        drop(client);
        server.abort();
    }

    /// The tree a state packet carries.
    fn state_of(packet: &[u8]) -> Value {
        assert_eq!(packet[0], 0);
        serde_json::from_slice::<Value>(&packet[1..]).unwrap()["state"].clone()
    }

    /// This PC keeps a device connected to it while it is connected to another
    /// PC, in either order. Ending the outgoing link leaves the device
    /// connected, and the emergency stop ends both.
    #[tokio::test]
    async fn hosting_and_connecting_out_run_side_by_side() {
        timeout(Duration::from_secs(25), async {
            let (dir, other_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let (events, mut received) = mpsc::unbounded_channel();
            let this = Remote::new(
                dir.path().into(),
                crate::terminal::Terminals::default(),
                Arc::new(move |event, payload| {
                    let _ = events.send((event.to_string(), payload));
                }),
            );
            let other = test_remote(&other_dir);

            // The other PC hands out an invitation.
            let other_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let other_addr = other_listener.local_addr().unwrap();
            let key = auth::random_bytes();
            let approver = other.clone();
            tokio::spawn(async move {
                loop {
                    if let Some((_, tx)) = approver.pc_approval.lock().unwrap().take() {
                        tx.send(true).unwrap();
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            });
            let host = other.clone();
            let other_server =
                tokio::spawn(async move { run(&host, other_listener, Access::Enroll(key)).await });

            // Connected out first.
            let mut link =
                identity::client(TcpStream::connect(other_addr).await.unwrap(), &key, true)
                    .await
                    .unwrap();
            trust::enroll_client(&this, &mut link, Ipv4Addr::LOCALHOST)
                .await
                .unwrap();
            let (packets, mut from_other) = mpsc::unbounded_channel();
            let (_unlocked, guard) = tokio::sync::watch::channel(true);
            relay(
                this.clone(),
                link,
                "other".into(),
                move |packet| packets.send(packet).is_ok(),
                guard,
            )
            .unwrap();
            from_other.recv().await.unwrap();

            // Then this PC waits, and an Android device connects to it.
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let device = saved_device(&this, identity::android_identity());
            let access = Access::saved(&this).unwrap();
            let stop = Arc::new(Notify::new());
            *this.pc.lock().unwrap() = Some(stop.clone());
            let host = this.clone();
            let server = tokio::spawn(async move { run(&host, listener, access).await });
            let mut phone = identity::android_client(selected(addr, &device.id).await, &device.key)
                .await
                .unwrap();
            phone.read().await.unwrap();

            // Both carry their traffic at once.
            let here = json!({"workspaces":[{"path":"here","tabs":[]}]});
            let there = json!({"workspaces":[{"path":"there","tabs":[]}]});
            this.publish(here.clone());
            other.publish(there.clone());
            assert_eq!(state_of(&phone.read().await.unwrap()), here);
            assert_eq!(state_of(&from_other.recv().await.unwrap()), there);
            let send = |message: &str| {
                this.client
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .try_send(message.into())
                    .unwrap();
            };
            send(r#"{"type":"no-such-message"}"#);
            let reply = from_other.recv().await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&reply[1..]).unwrap()["message"],
                "不明なメッセージです。"
            );

            // Disconnecting from the other PC leaves the device connected here.
            this.client.lock().unwrap().take();
            while from_other.recv().await.unwrap() != [2] {}
            let later = json!({"workspaces":[]});
            this.publish(later.clone());
            assert_eq!(state_of(&phone.read().await.unwrap()), later);

            // Connecting out again while the device stays connected.
            let saved = trust::list(&this)
                .unwrap()
                .into_iter()
                .find(|d| !d.incoming)
                .unwrap();
            let link = identity::client(selected(other_addr, &saved.id).await, &saved.key, true)
                .await
                .unwrap();
            let (packets, mut from_other) = mpsc::unbounded_channel();
            let (_unlocked, guard) = tokio::sync::watch::channel(true);
            relay(
                this.clone(),
                link,
                "other".into(),
                move |packet| packets.send(packet).is_ok(),
                guard,
            )
            .unwrap();
            from_other.recv().await.unwrap();
            this.publish(here.clone());
            assert_eq!(state_of(&phone.read().await.unwrap()), here);
            send(r#"{"type":"no-such-message"}"#);
            assert_ne!(from_other.recv().await.unwrap(), [2]);

            // Hosting stayed up the whole time.
            let mut statuses = Vec::new();
            while let Ok((event, payload)) = received.try_recv() {
                if event == "pc-status" {
                    statuses.push(payload["connected"].clone());
                }
            }
            assert_eq!(statuses, [json!(true)]);

            // The emergency stop ends both.
            this.emergency().await.unwrap();
            stop.notified().await;
            while from_other.recv().await.unwrap() != [2] {}
            assert!(this.client.lock().unwrap().is_none());
            drop(phone);
            server.abort();
            other_server.abort();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn encrypted_input_reaches_a_live_cmd_pane() {
        live_pane(false).await;
    }

    #[tokio::test]
    async fn android_input_and_legacy_resize_preserve_host_size() {
        live_pane(true).await;
    }

    async fn live_pane(android: bool) {
        let profile = tempfile::tempdir().unwrap();
        let terminals = crate::terminal::Terminals::default();
        let remote = Remote::new(
            profile.path().into(),
            terminals.clone(),
            Arc::new(|_, _| {}),
        );
        let responder = terminals.clone();
        let output = Channel::new(move |message| {
            if let InvokeResponseBody::Raw(bytes) = message
                && bytes.windows(4).any(|chunk| chunk == b"\x1b[6n")
            {
                responder.write("test", "\x1b[1;1R".into());
            }
            Ok(())
        });
        let system =
            std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        terminals
            .clone()
            .start(
                "test".into(),
                profile.path().into(),
                system,
                Shell::Cmd,
                portable_pty::PtySize {
                    cols: 90,
                    rows: 24,
                    ..Default::default()
                },
                output,
            )
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let device = saved_device(
            &remote,
            if android {
                identity::android_identity()
            } else {
                identity::windows_identity()
            },
        );
        let access = Access::saved(&remote).unwrap();
        let server = tokio::spawn(async move { run(&remote, listener, access).await });
        let success = timeout(Duration::from_secs(15), async {
            let stream = selected(addr, &device.id).await;
            let mut client = if android {
                identity::android_client(stream, &device.key).await
            } else {
                identity::client(stream, &device.key, true).await
            }
            .unwrap();
            if android {
                // 0.6.0 sends no "width" feature: none of these may change the PC's size.
                for message in [
                    &br#"{"type":"resize","pane":"test","cols":32,"rows":12}"#[..],
                    br#"{"type":"input","pane":"test","claim":true,"data":""}"#,
                    br#"{"type":"claim","pane":"test","cols":32,"rows":12}"#,
                ] {
                    client.write(message).await.unwrap();
                }
            }
            client.read().await.unwrap();
            client
                .write(br#"{"type":"attach","pane":"test"}"#)
                .await
                .unwrap();
            let attached = client.read().await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&attached[1..]).unwrap()["type"],
                "attached"
            );
            client
                .write(br#"{"type":"input","pane":"test","data":"echo cmdn-%OS%\r","claim":true}"#)
                .await
                .unwrap();
            let mut output = Vec::new();
            loop {
                let packet = client.read().await.unwrap();
                if packet[0] == 1 {
                    output.extend_from_slice(&packet[1..]);
                }
                if String::from_utf8_lossy(&output).contains("cmdn-Windows_NT") {
                    break;
                }
            }
        })
        .await;
        if android {
            assert_eq!(applied(&terminals), (90, 24));
        }
        terminals.close_all();
        server.abort();
        success.unwrap();
    }
    /// What the program in the pane sees: its console's columns and rows.
    /// Each call prints under its own tag: a resize repaints the earlier answers.
    async fn program_size(client: &mut Link, tag: &str) -> (u16, u16) {
        let command = format!(
            r#"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe -NoProfile -Command "'{tag}='+[Console]::WindowWidth+'x'+[Console]::WindowHeight""#
        );
        let input = json!({"type":"input","pane":"test","data":format!("{command}\r")});
        client.write(input.to_string().as_bytes()).await.unwrap();
        // The typed command line also has the tag, but never with digits after it.
        let marker = format!("{tag}=");
        let found = |text: &str| {
            text.split(&marker).skip(1).find_map(|rest| {
                let (cols, rest) = rest.split_once('x')?;
                let rows: String = rest.chars().take_while(char::is_ascii_digit).collect();
                // Complete only once something follows the digits.
                rest.len().gt(&rows.len()).then_some(())?;
                Some((cols.parse().ok()?, rows.parse().ok()?))
            })
        };
        let mut output = Vec::new();
        loop {
            let packet = client.read().await.unwrap();
            if packet[0] == 1 {
                output.extend_from_slice(&packet[1..]);
            }
            let text = String::from_utf8_lossy(&output).replace(['\r', '\n'], "");
            if let Some(size) = found(&text) {
                return size;
            }
        }
    }

    fn applied(terminals: &crate::terminal::Terminals) -> (u16, u16) {
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let view = terminals.attach("test", tx).unwrap();
        terminals.detach("test", view.subscriber);
        (view.size.cols, view.size.rows)
    }

    /// Android 0.6.1 takes the width of the pane it shows, the PC takes it back
    /// on its own input, and leaving, going to the background or disconnecting
    /// returns it to the PC.
    #[tokio::test]
    async fn android_takes_the_width_and_gives_it_back() {
        let profile = tempfile::tempdir().unwrap();
        let terminals = crate::terminal::Terminals::default();
        let (events, mut received) = mpsc::unbounded_channel();
        let remote = Remote::new(
            profile.path().into(),
            terminals.clone(),
            Arc::new(move |event, payload| {
                if event == "terminal-size" {
                    let _ = events.send(payload);
                }
            }),
        );
        let listener = remote.clone();
        terminals.set_listener(Arc::new(move |event| listener.on_terminal_event(event)));
        let responder = terminals.clone();
        let output = Channel::new(move |message| {
            if let InvokeResponseBody::Raw(bytes) = message
                && bytes.windows(4).any(|chunk| chunk == b"\x1b[6n")
            {
                responder.write("test", "\x1b[1;1R".into());
            }
            Ok(())
        });
        let system =
            std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        terminals
            .clone()
            .start(
                "test".into(),
                profile.path().into(),
                system,
                Shell::Cmd,
                portable_pty::PtySize {
                    cols: 90,
                    rows: 24,
                    ..Default::default()
                },
                output,
            )
            .unwrap();
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let device = saved_device(&remote, identity::android_identity());
        let access = Access::saved(&remote).unwrap();
        let host = remote.clone();
        let server = tokio::spawn(async move { run(&host, tcp, access).await });
        let send = async |client: &mut Link, message: Value| {
            client.write(message.to_string().as_bytes()).await.unwrap();
        };
        let result = timeout(Duration::from_secs(60), async {
            let mut client = identity::android_client_with(
                selected(addr, &device.id).await,
                &device.key,
                &["width"],
            )
            .await
            .unwrap();
            let state = client.read().await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&state[1..]).unwrap()["width"],
                true
            );
            send(&mut client, json!({"type":"attach","pane":"test"})).await;
            while serde_json::from_slice::<Value>(&client.read().await.unwrap()[1..])
                .map_or(true, |m| m["type"] != "attached")
            {}

            // Opening the pane takes it at the phone's size; the PC's pane shows whose it is.
            send(
                &mut client,
                json!({"type":"claim","pane":"test","cols":40,"rows":12}),
            )
            .await;
            let event = received.recv().await.unwrap();
            assert_eq!(
                (&event["owner"], &event["device"], &event["cols"]),
                (&json!("remote"), &json!("laptop"), &json!(40))
            );
            assert_eq!(program_size(&mut client, "SIZE1").await, (40, 12));

            // Typing on the PC takes it back at the PC's size.
            terminals.claim("test", Owner::Desktop);
            assert_eq!(received.recv().await.unwrap()["owner"], "desktop");
            assert_eq!(program_size(&mut client, "SIZE2").await, (90, 24));

            // The phone's next input takes it again.
            send(
                &mut client,
                json!({"type":"input","pane":"test","data":"","claim":true}),
            )
            .await;
            assert_eq!(received.recv().await.unwrap()["cols"], 40);
            assert_eq!(program_size(&mut client, "SIZE3").await, (40, 12));

            // A rotation while it owns the pane applies at once.
            send(
                &mut client,
                json!({"type":"resize","pane":"test","cols":70,"rows":8}),
            )
            .await;
            assert_eq!(received.recv().await.unwrap()["cols"], 70);
            assert_eq!(program_size(&mut client, "SIZE4").await, (70, 8));

            // Going to the background gives it back.
            send(&mut client, json!({"type":"release","pane":"test"})).await;
            assert_eq!(received.recv().await.unwrap()["owner"], "desktop");
            assert_eq!(program_size(&mut client, "SIZE5").await, (90, 24));

            // Never below the minimum; leaving the pane gives it back.
            send(
                &mut client,
                json!({"type":"claim","pane":"test","cols":4,"rows":2}),
            )
            .await;
            let event = received.recv().await.unwrap();
            assert_eq!((&event["cols"], &event["rows"]), (&json!(20), &json!(5)));
            send(&mut client, json!({"type":"detach"})).await;
            assert_eq!(received.recv().await.unwrap()["owner"], "desktop");

            // Disconnecting gives it back too.
            send(
                &mut client,
                json!({"type":"claim","pane":"test","cols":40,"rows":12}),
            )
            .await;
            assert_eq!(received.recv().await.unwrap()["owner"], "remote");
            drop(client);
            assert_eq!(received.recv().await.unwrap()["owner"], "desktop");
            assert_eq!(applied(&terminals), (90, 24));
        })
        .await;
        terminals.close_all();
        server.abort();
        result.unwrap();
    }

    fn test_remote(profile: &tempfile::TempDir) -> Arc<Remote> {
        Remote::new(
            profile.path().into(),
            crate::terminal::Terminals::default(),
            Arc::new(|_, _| {}),
        )
    }

    fn device(identity: Option<identity::Identity>, idle_days: u64) -> trust::Device {
        trust::Device {
            id: auth::new_id(),
            key: auth::random_bytes(),
            name: "laptop".into(),
            address: Ipv4Addr::LOCALHOST,
            incoming: true,
            identity,
            last_used: crate::remote::now_ms() - idle_days * crate::remote::DAY,
        }
    }

    /// A device registered with this host, as if enrolled earlier.
    fn saved_device(remote: &Remote, identity: identity::Identity) -> trust::Device {
        let saved = device(Some(identity), 0);
        trust::add(remote, 0, saved.clone()).unwrap();
        saved
    }

    /// A connection that names a saved device, as each reconnect starts.
    async fn selected(addr: std::net::SocketAddr, id: &str) -> TcpStream {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(id.as_bytes()).await.unwrap();
        stream
    }

    #[tokio::test]
    async fn registration_persists_reconnects_and_can_be_revoked() {
        timeout(Duration::from_secs(25), async {
            let host_dir = tempfile::tempdir().unwrap();
            let client_dir = tempfile::tempdir().unwrap();
            let host = test_remote(&host_dir);
            let client = test_remote(&client_dir);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let key = auth::random_bytes();
            let approver = host.clone();
            tokio::spawn(async move {
                loop {
                    if let Some((_, tx)) = approver.pc_approval.lock().unwrap().take() {
                        tx.send(true).unwrap();
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            });
            let server =
                tokio::spawn(async move { run(&host, listener, Access::Enroll(key)).await });
            let mut link = identity::client(TcpStream::connect(addr).await.unwrap(), &key, true)
                .await
                .unwrap();
            trust::enroll_client(&client, &mut link, Ipv4Addr::LOCALHOST)
                .await
                .unwrap();
            assert_eq!(link.read().await.unwrap()[0], 0);
            drop(link);
            let host = test_remote(&host_dir);
            let client = test_remote(&client_dir);
            let saved = trust::list(&client).unwrap().pop().unwrap();
            let allowed = trust::list(&host).unwrap().pop().unwrap();
            assert!(!saved.incoming && allowed.incoming);
            assert_eq!(saved.id, allowed.id);
            assert_eq!(saved.key, allowed.key);
            assert_ne!(saved.key, key);
            assert!(devices(&host).unwrap()[0].get("key").is_none());
            assert!(Access::saved(&client).is_err());
            // First try a valid selector with the original, now spent invitation key.
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream.write_all(saved.id.as_bytes()).await.unwrap();
            assert!(identity::client(stream, &key, true).await.is_err());
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream.write_all(saved.id.as_bytes()).await.unwrap();
            let mut link = identity::client(stream, &saved.key, true).await.unwrap();
            assert_eq!(link.read().await.unwrap()[0], 0);
            drop(link);
            server.abort();
            let _ = server.await;
            let stop = Arc::new(Notify::new());
            *host.pc.lock().unwrap() = Some(stop.clone());
            forget(&host, &saved.id).unwrap();
            stop.notified().await;
            assert!(Access::saved(&test_remote(&host_dir)).is_err());
            assert_eq!(trust::list(&client).unwrap().len(), 1);
            forget(&client, &saved.id).unwrap();
            assert!(trust::list(&client).unwrap().is_empty());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn both_ends_of_a_link_probe_an_idle_peer() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let key = auth::random_bytes();
        let (host, client) = tokio::join!(
            async {
                let (stream, _) = listener.accept().await.unwrap();
                Link::handshake(stream, &key, false).await.unwrap()
            },
            async {
                let stream = TcpStream::connect(addr).await.unwrap();
                Link::handshake(stream, &key, true).await.unwrap()
            },
        );
        for link in [&host, &client] {
            let socket = socket2::SockRef::from(link.wire.get_ref());
            assert!(socket.keepalive().unwrap());
            assert_eq!(socket.tcp_keepalive_retries().unwrap(), 3);
        }
    }

    #[tokio::test]
    async fn a_saved_device_replaces_only_its_own_session() {
        timeout(Duration::from_secs(40), async {
            let host_dir = tempfile::tempdir().unwrap();
            let client_dir = tempfile::tempdir().unwrap();
            let host = test_remote(&host_dir);
            let client = test_remote(&client_dir);
            // Another saved device: it has to wait, not replace the session.
            let keys = json!({"tpm":vec![4u8;65],"id":[1],"hello":vec![4u8;65]});
            let other = device(Some(serde_json::from_value(keys).unwrap()), 0);
            trust::add(&host, 0, other.clone()).unwrap();
            let approver = host.clone();
            tokio::spawn(async move {
                loop {
                    if let Some((_, tx)) = approver.pc_approval.lock().unwrap().take() {
                        tx.send(true).unwrap();
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            });
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let key = auth::random_bytes();
            let serving = host.clone();
            let server =
                tokio::spawn(async move { run(&serving, listener, Access::Enroll(key)).await });
            let mut stale = identity::client(TcpStream::connect(addr).await.unwrap(), &key, true)
                .await
                .unwrap();
            trust::enroll_client(&client, &mut stale, Ipv4Addr::LOCALHOST)
                .await
                .unwrap();
            assert_eq!(stale.read().await.unwrap()[0], 0);
            let saved = trust::list(&client).unwrap().pop().unwrap();
            let selected = |id: String| async move {
                let mut stream = TcpStream::connect(addr).await.unwrap();
                stream.write_all(id.as_bytes()).await.unwrap();
                stream
            };

            // None of these may end the open session.
            let attempts = [
                identity::client(selected(other.id.clone()).await, &other.key, true).await,
                identity::client(
                    selected(saved.id.clone()).await,
                    &auth::random_bytes(),
                    true,
                )
                .await,
                identity::client(selected(auth::new_id()).await, &saved.key, true).await,
                // The right key with another device's proof.
                identity::android_client(selected(saved.id.clone()).await, &saved.key).await,
            ];
            assert!(attempts.iter().all(Result::is_err));
            let tree = json!({"workspaces":[{"path":"still","tabs":[]}]});
            host.publish(tree.clone());
            loop {
                let packet = stale.read().await.unwrap();
                if serde_json::from_slice::<Value>(&packet[1..]).unwrap()["state"] == tree {
                    break;
                }
            }

            // The same device, fully authenticated, replaces it: first the
            // session that began with registration, then a saved-key one.
            let mut fresh = identity::client(selected(saved.id.clone()).await, &saved.key, true)
                .await
                .unwrap();
            assert_eq!(fresh.read().await.unwrap()[0], 0);
            while stale.read().await.is_ok() {}
            let mut fresher = identity::client(selected(saved.id.clone()).await, &saved.key, true)
                .await
                .unwrap();
            assert_eq!(fresher.read().await.unwrap()[0], 0);
            while fresh.read().await.is_ok() {}

            let rows = history(&host).unwrap();
            let count = |event: &str| rows.iter().filter(|row| row["event"] == event).count();
            // The waiting saved device is not counted as a failure.
            assert_eq!(count("認証失敗"), 3);
            assert_eq!((count("接続"), count("切断")), (3, 2));
            drop(fresher);
            server.abort();
            let _ = server.await;
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn registration_saved_with_a_share_scope_loads_and_sees_everything() {
        timeout(Duration::from_secs(25), async {
            let host_dir = tempfile::tempdir().unwrap();
            let client_dir = tempfile::tempdir().unwrap();
            let (events, mut received) = mpsc::unbounded_channel();
            let host = Remote::new(
                host_dir.path().into(),
                crate::terminal::Terminals::default(),
                Arc::new(move |event, payload| {
                    let _ = events.send((event.to_string(), payload));
                }),
            );
            let client = test_remote(&client_dir);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let key = auth::random_bytes();
            let approver = host.clone();
            tokio::spawn(async move {
                loop {
                    if let Some((_, tx)) = approver.pc_approval.lock().unwrap().take() {
                        tx.send(true).unwrap();
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            });
            let enrolling = host.clone();
            let server =
                tokio::spawn(async move { run(&enrolling, listener, Access::Enroll(key)).await });
            let mut link = identity::client(TcpStream::connect(addr).await.unwrap(), &key, true)
                .await
                .unwrap();
            trust::enroll_client(&client, &mut link, Ipv4Addr::LOCALHOST)
                .await
                .unwrap();
            drop(link);
            server.abort();
            let _ = server.await;

            // Rewrite the record as earlier builds saved it: limited to one tab.
            let path = host_dir.path().join("pc-trust.dat");
            let mut records: Value = serde_json::from_slice(
                &trust::dpapi(&std::fs::read(&path).unwrap(), false).unwrap(),
            )
            .unwrap();
            records["devices"][0]["scope"] =
                json!({"all":false,"folders":[],"tabs":[["work","a"]]});
            trust::save_file(&host, "pc-trust.dat", &records).unwrap();
            assert_eq!(trust::list(&host).unwrap().len(), 1);
            assert!(devices(&host).unwrap()[0].get("scope").is_none());

            let tree = json!({"activeWorkspace":"work","workspaces":[
                {"path":"work","tabs":[
                    {"shareId":"a","panes":[{"id":"first","activity":""}]},
                    {"shareId":"b","panes":[{"id":"second","activity":""}]}
                ]},
                {"path":"other","tabs":[{"shareId":"a","panes":[{"id":"third","activity":""}]}]}
            ]});
            host.publish(tree.clone());
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let access = Access::saved(&host).unwrap();
            let waiting = host.clone();
            let server = tokio::spawn(async move { run(&waiting, listener, access).await });
            let saved = trust::list(&client).unwrap().pop().unwrap();
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream.write_all(saved.id.as_bytes()).await.unwrap();
            let mut link = identity::client(stream, &saved.key, true).await.unwrap();
            let state = link.read().await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&state[1..]).unwrap()["state"],
                tree
            );
            link.write(br#"{"type":"open-tab","workspace":"other","shell":"cmd"}"#)
                .await
                .unwrap();
            loop {
                let (event, payload) = received.recv().await.unwrap();
                if event == "remote-open-tab" {
                    assert_eq!(payload["workspace"], "other");
                    break;
                }
            }
            drop(link);
            server.abort();
            let _ = server.await;
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn android_0_5_0_can_still_register() {
        let profile = tempfile::tempdir().unwrap();
        let host = test_remote(&profile);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let key = auth::random_bytes();
        let approver = host.clone();
        tokio::spawn(async move {
            loop {
                if let Some((_, tx)) = approver.pc_approval.lock().unwrap().take() {
                    tx.send(true).unwrap();
                    break;
                }
                tokio::task::yield_now().await;
            }
        });
        let serving = host.clone();
        let server =
            tokio::spawn(async move { run(&serving, listener, Access::Enroll(key)).await });
        let mut phone = identity::android_client(TcpStream::connect(addr).await.unwrap(), &key)
            .await
            .unwrap();
        phone.write(b"Pixel").await.unwrap();
        let grant: Value = serde_json::from_slice(&phone.read().await.unwrap()).unwrap();
        // 0.5.0 reads these, and offers the PC only until `expires`.
        assert_eq!(grant["id"].as_str().unwrap().len(), 12);
        assert_eq!(grant["key"].as_array().unwrap().len(), 32);
        assert!(grant["name"].is_string());
        let left = grant["expires"].as_u64().unwrap() - crate::remote::now_ms();
        assert!(left > 29 * crate::remote::DAY);
        assert_eq!(grant["read_only"], false);
        phone.write(b"stored").await.unwrap();
        assert_eq!(phone.read().await.unwrap(), b"registered");
        assert_eq!(phone.read().await.unwrap()[0], 0);
        let listed = devices(&host).unwrap();
        assert_eq!(listed["devices"][0]["name"], "Pixel");
        assert_eq!(listed["devices"][0]["android"], true);
        drop(phone);
        server.abort();
    }

    #[tokio::test]
    async fn rejecting_registration_prevents_access() {
        let profile = tempfile::tempdir().unwrap();
        let remote = test_remote(&profile);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let key = auth::random_bytes();
        let host = remote.clone();
        let task = tokio::spawn(async move { run(&host, listener, Access::Enroll(key)).await });
        let mut client = identity::client(TcpStream::connect(addr).await.unwrap(), &key, true)
            .await
            .unwrap();
        client.write(b"laptop").await.unwrap();
        timeout(AUTH_TIMEOUT, async {
            loop {
                if let Some((_, sender)) = remote.pc_approval.lock().unwrap().take() {
                    sender.send(false).unwrap();
                    break;
                }
                tokio::task::yield_now().await;
            }
            assert!(client.read().await.is_err());
            task.await.unwrap();
        })
        .await
        .unwrap();
        assert!(trust::list(&remote).unwrap().is_empty());
        assert_eq!(history(&remote).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn history_records_sessions_but_not_input() {
        let profile = tempfile::tempdir().unwrap();
        let remote = test_remote(&profile);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let saved = saved_device(&remote, identity::windows_identity());
        let access = Access::saved(&remote).unwrap();
        let host = remote.clone();
        let task = tokio::spawn(async move { run(&host, listener, access).await });
        let mut client = identity::client(selected(addr, &saved.id).await, &saved.key, true)
            .await
            .unwrap();
        client.read().await.unwrap();
        let input = json!({"type":"input","pane":"x","data":"private-command","claim":true});
        client.write(input.to_string().as_bytes()).await.unwrap();
        drop(client);
        let rows = timeout(AUTH_TIMEOUT, async {
            loop {
                let rows = history(&remote).unwrap();
                if rows.len() == 2 {
                    break rows;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(rows[0]["event"], "切断");
        assert!(!format!("{rows:?}").contains("private-command"));
        task.abort();
    }

    #[test]
    fn use_keeps_a_device_registered_and_idleness_removes_it() {
        let profile = tempfile::tempdir().unwrap();
        let remote = test_remote(&profile);
        let identity = Some(identity::windows_identity());
        let recent = device(identity.clone(), 29);
        let idle = device(identity.clone(), 31);
        let outgoing = trust::Device {
            incoming: false,
            ..device(identity, 400)
        };
        for saved in [&recent, &idle, &outgoing] {
            trust::add(&remote, 0, saved.clone()).unwrap();
        }
        // The host decides for the PCs this one connects to.
        let ids = |remote: &Remote| -> Vec<String> {
            trust::list(remote)
                .unwrap()
                .into_iter()
                .map(|d| d.id)
                .collect()
        };
        assert_eq!(ids(&remote), [recent.id.clone(), outgoing.id.clone()]);
        let Ok(Access::Saved { devices, until, .. }) = Access::saved(&remote) else {
            panic!("the recently used device is still registered");
        };
        assert_eq!(devices.len(), 1);
        assert!(until < crate::remote::now_ms() + crate::remote::DAY);

        // A use restarts its 30 days, here and in a reloaded store.
        assert!(trust::touch(&remote, &recent.id, None));
        assert!(!trust::touch(&remote, &idle.id, None));
        let used = trust::list(&test_remote(&profile)).unwrap()[0].last_used;
        assert!(used + 1000 > crate::remote::now_ms());
        let Ok(Access::Saved { until, .. }) = Access::saved(&remote) else {
            panic!("still registered");
        };
        assert!(until > crate::remote::now_ms() + 29 * crate::remote::DAY);
    }

    #[tokio::test]
    async fn a_shorter_period_removes_idle_devices_at_once_and_ends_sharing() {
        let profile = tempfile::tempdir().unwrap();
        let remote = test_remote(&profile);
        let identity = Some(identity::android_identity());
        let idle = device(identity.clone(), 10);
        let recent = device(identity.clone(), 2);
        let outgoing = trust::Device {
            incoming: false,
            ..device(identity, 10)
        };
        for saved in [&idle, &recent, &outgoing] {
            trust::add(&remote, 0, saved.clone()).unwrap();
        }
        assert_eq!(devices(&remote).unwrap()["days"], 30);
        assert!(set_days(&remote, 8).is_err());
        let stop = Arc::new(Notify::new());
        *remote.pc.lock().unwrap() = Some(stop.clone());
        set_days(&remote, 7).unwrap();
        let listed = devices(&test_remote(&profile)).unwrap();
        assert_eq!(listed["days"], 7);
        let ids: Vec<_> = listed["devices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids, [recent.id.clone(), outgoing.id.clone()]);
        assert_eq!(listed["devices"][0]["android"], true);
        // The session and the listener's snapshot end, as with 登録解除.
        assert!(timeout(AUTH_TIMEOUT, stop.notified()).await.is_ok());
        // A longer period removes nothing, so sharing goes on.
        let stop = Arc::new(Notify::new());
        *remote.pc.lock().unwrap() = Some(stop.clone());
        set_days(&remote, 90).unwrap();
        let ended = timeout(Duration::from_millis(100), stop.notified()).await;
        assert!(ended.is_err());
    }

    #[test]
    fn records_with_a_deadline_or_read_only_migrate_or_are_dropped() {
        let profile = tempfile::tempdir().unwrap();
        let remote = test_remote(&profile);
        let now = crate::remote::now_ms();
        let record = |name: &str, incoming: bool, expires: Option<u64>, read_only: bool| {
            let mut record = json!({"id":auth::new_id(),"key":vec![7u8; 32],"name":name,
                "address":"192.168.0.5","incoming":incoming,"identity":null});
            if let Some(expires) = expires {
                record["expires"] = json!(expires);
                record["read_only"] = json!(read_only);
            }
            record
        };
        let legacy = json!([
            record("valid", true, Some(now + crate::remote::DAY), false),
            record("lapsed", true, Some(now - 1), false),
            record("viewer", true, Some(now + crate::remote::DAY), true),
            record("target", false, Some(now + crate::remote::DAY), false),
            record("watched", false, Some(now + crate::remote::DAY), true),
            record("oldest", true, None, false),
        ]);
        trust::save_file(&remote, "pc-trust.dat", &legacy).unwrap();
        let names = |remote: &Remote| -> Vec<String> {
            trust::list(remote)
                .unwrap()
                .into_iter()
                .map(|d| d.name)
                .collect()
        };
        assert_eq!(names(&remote), ["valid", "target", "oldest"]);
        assert!(
            trust::list(&remote)
                .unwrap()
                .iter()
                .all(|d| d.last_used >= now)
        );
        // Saved once in the new form; reloading changes nothing.
        let saved: Value = serde_json::from_slice(
            &trust::dpapi(
                &std::fs::read(profile.path().join("pc-trust.dat")).unwrap(),
                false,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(saved["days"], 30);
        assert!(saved["devices"][0].get("expires").is_none());
        assert!(saved["devices"][0].get("read_only").is_none());
        assert_eq!(names(&test_remote(&profile)), ["valid", "target", "oldest"]);
    }

    #[tokio::test]
    async fn emergency_clears_saved_pcs_and_invalidates_pending_registration() {
        let dir = tempfile::tempdir().unwrap();
        let remote = test_remote(&dir);
        let device = device(None, 0);
        trust::add(&remote, 0, device.clone()).unwrap();
        let stop = Arc::new(Notify::new());
        *remote.pc.lock().unwrap() = Some(stop.clone());
        remote.emergency().await.unwrap();
        timeout(AUTH_TIMEOUT, stop.notified()).await.unwrap();
        assert!(trust::add(&remote, 0, device).is_err());
        assert!(trust::list(&test_remote(&dir)).unwrap().is_empty());
    }

    #[test]
    fn failures_expire_and_do_not_block_unrelated_devices() {
        let mut failures = Failures::default();
        let ip = Ipv4Addr::LOCALHOST;
        for _ in 0..5 {
            assert!(!failures.blocked(ip));
            failures.failed(ip);
        }
        assert!(failures.blocked(ip));
        assert!(!failures.blocked(Ipv4Addr::new(10, 0, 0, 1)));
        failures.0.get_mut(&ip).unwrap().0 -= Duration::from_secs(61);
        assert!(!failures.blocked(ip));
    }

    #[test]
    fn unreadable_store_cannot_silently_reset_trust() {
        let dir = tempfile::tempdir().unwrap();
        let host = test_remote(&dir);
        let path = dir.path().join("pc-trust.dat");
        std::fs::write(&path, b"broken").unwrap();
        assert!(Access::saved(&host).is_err());
        assert!(forget(&host, "x").is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"broken");
    }
}
