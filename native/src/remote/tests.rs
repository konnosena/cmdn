use super::*;
use webauthn::authenticator::Authenticator;

fn state() -> Value {
    json!({
        "activeWorkspace": "C:\\work",
        "workspaces": [{
            "path": "C:\\work", "name": "work",
            "tabs": [
                { "key": "a", "name": "", "number": 1, "active": true, "panes": [
                    { "id": "t1", "number": 1, "shell": "cmd", "label": "cmd", "activity": "working", "running": true },
                    { "id": "t2", "number": 2, "shell": "wsl", "label": "WSL", "activity": "", "running": false }
                ]},
                { "key": "b", "name": "server", "number": 2, "active": false, "panes": [
                    { "id": "t3", "number": 1, "shell": "powershell", "label": "PowerShell", "activity": "", "running": true }
                ]}
            ]
        }]
    })
}

#[test]
fn activity_from_rust_replaces_the_renderers() {
    let mut state = state();
    let activities = HashMap::from([("t3".to_string(), PaneActivity::Blocked)]);
    overlay_activity(&mut state, &activities);
    let panes: Vec<_> = panes_mut(&mut state)
        .map(|pane| pane["activity"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(panes, ["", "", "blocked"]);
    // Everything else passes through untouched.
    assert_eq!(state["workspaces"][0]["tabs"][1]["number"], 2);
    assert_eq!(
        state["workspaces"][0]["tabs"][0]["panes"][1]["running"],
        false
    );
    let mut empty = Value::Null;
    overlay_activity(&mut empty, &activities);
    assert_eq!(empty, Value::Null);
}

#[test]
fn notification_titles_name_the_workspace_and_tab() {
    let state = state();
    assert_eq!(pane_title(&state, "t1").as_deref(), Some("work · cmd"));
    assert_eq!(pane_title(&state, "t3").as_deref(), Some("work · server"));
    assert_eq!(pane_title(&state, "missing"), None);
}

#[test]
fn qr_code_is_inline_svg() {
    let svg = qr_svg("https://pc.tailnet.ts.net:8443/#pair=ABCD2345").unwrap();
    assert!(svg.starts_with("<svg"));
}

#[test]
fn feature_is_off_until_enabled() {
    let profile = tempfile::tempdir().unwrap();
    let remote = Remote::new(
        profile.path().into(),
        Terminals::default(),
        Arc::new(|_, _| {}),
    );
    let status = remote.status();
    assert!(!status.enabled && !status.running && status.url.is_none());
    assert!(remote.pairing_code().is_err());
    assert!(!profile.path().join(CONFIG_FILE).exists());
}

#[test]
fn retries_until_running_or_turned_off() {
    use TailscaleState::*;
    let delay = retry_delay;
    assert_eq!(delay(true, false, false, Stopped, 0), Some(RETRY_FIRST));
    assert_eq!(delay(true, false, false, Nohttps, 1), Some(RETRY_INTERVAL));
    assert_eq!(delay(true, false, false, Running, 7), Some(RETRY_INTERVAL));
    assert_eq!(delay(false, false, false, Stopped, 0), None);
    assert_eq!(delay(true, true, false, Running, 0), None);
    assert_eq!(delay(true, false, true, Stopped, 0), None);
    // Installing Tailscale needs the user, who can then turn it on again.
    assert_eq!(delay(true, false, false, Missing, 0), None);
}

fn counting_remote() -> (tempfile::TempDir, Arc<Remote>, Arc<Mutex<usize>>) {
    let profile = tempfile::tempdir().unwrap();
    let count = Arc::new(Mutex::new(0));
    let counter = count.clone();
    let remote = Remote::new(
        profile.path().into(),
        Terminals::default(),
        Arc::new(move |name, _| {
            if name == "remote-status" {
                *counter.lock().unwrap() += 1;
            }
        }),
    );
    (profile, remote, count)
}

#[test]
fn repeated_failures_are_reported_once() {
    let (_profile, remote, count) = counting_remote();
    let stopped = || "Tailscale に接続していません。".to_string();
    remote.fail(TailscaleState::Stopped, stopped());
    remote.fail(TailscaleState::Stopped, stopped());
    assert_eq!(*count.lock().unwrap(), 1);
    remote.fail(TailscaleState::Nohttps, stopped());
    remote.fail(TailscaleState::Nohttps, "HTTPS".into());
    assert_eq!(*count.lock().unwrap(), 3);
}

#[test]
fn only_one_retry_loop_runs() {
    let (_profile, remote, _count) = counting_remote();
    remote.lock().config.enabled = true;
    remote.lock().tailscale = TailscaleState::Missing;
    assert!(!remote.ensure_retry());
    remote.lock().tailscale = TailscaleState::Stopped;
    assert!(remote.ensure_retry());
    assert!(!remote.ensure_retry());
    assert!(remote.lock().retrying);
    // The loop holds only a weak reference, so dropping `remote` ends it
    // before it tries Tailscale.
    remote.lock().config.enabled = false;
}

#[test]
fn nothing_starts_after_shutdown() {
    let (_profile, remote, _count) = counting_remote();
    remote.lock().config.enabled = true;
    remote.shutdown();
    tauri::async_runtime::block_on(remote.start());
    let status = remote.status();
    assert!(!status.running && status.error.is_none(), "{status:?}");
    assert!(!remote.ensure_retry());
}

#[test]
fn expiry_defaults_to_thirty_days() {
    let parse = |json: &str| serde_json::from_str::<Config>(json).unwrap().expiry_days;
    assert_eq!(parse("{}"), Some(30));
    assert_eq!(parse(r#"{"expiryDays":null}"#), None);
    assert_eq!(parse(r#"{"expiryDays":90}"#), Some(90));
    assert_eq!(Config::default().expiry_days, Some(30));
    // "No limit" survives a save.
    let saved = serde_json::to_string(&Config {
        expiry_days: None,
        ..Config::default()
    })
    .unwrap();
    assert_eq!(parse(&saved), None);
}

fn device(id: &str, last_seen: u64) -> Device {
    Device {
        id: id.into(),
        name: id.into(),
        token_hash: auth::hash_token(id),
        created: last_seen,
        last_seen,
        push_subscription: None,
        passkey: None,
    }
}

#[test]
fn devices_expire_after_last_use() {
    let (profile, remote, count) = counting_remote();
    let now = now_ms();
    {
        let mut inner = remote.lock();
        inner.config.devices = vec![
            device("old", now - 31 * DAY),
            device("recent", now - 29 * DAY),
            device("new", now),
        ];
    }
    let session = remote.lock().unlock.open("old", Instant::now());
    let mut revoked = remote.broadcast.subscribe();
    let status = remote.status();
    assert_eq!(status.expiry_days, Some(30));
    assert_eq!(status.devices[2].expires_at, Some(now + 30 * DAY));

    remote.sweep();
    let ids = |remote: &Remote| -> Vec<String> {
        remote
            .status()
            .devices
            .into_iter()
            .map(|device| device.id)
            .collect()
    };
    assert_eq!(ids(&remote), ["recent", "new"]);
    assert!(matches!(revoked.try_recv(), Ok(Broadcast::Revoked(id, _)) if id == "old"));
    assert!(!remote.lock().unlock.touch(&session, "old", Instant::now()));
    assert_eq!(*count.lock().unwrap(), 1);
    let saved: Config =
        serde_json::from_slice(&fs::read(profile.path().join(CONFIG_FILE)).unwrap()).unwrap();
    assert_eq!(saved.devices.len(), 2);
    // A token of a removed device no longer works.
    assert_eq!(remote.token_device("old"), None);
    assert_eq!(remote.token_device("new").as_deref(), Some("new"));

    // Without a limit nothing expires.
    let status = remote.set_expiry(None).unwrap();
    assert_eq!(status.expiry_days, None);
    assert!(
        status
            .devices
            .iter()
            .all(|device| device.expires_at.is_none())
    );
    remote.lock().config.devices.push(device("ancient", 0));
    remote.sweep();
    assert_eq!(ids(&remote), ["recent", "new", "ancient"]);

    // A shorter limit applies at once.
    assert!(remote.set_expiry(Some(8)).is_err());
    assert_eq!(remote.status().expiry_days, None);
    remote.set_expiry(Some(7)).unwrap();
    assert_eq!(ids(&remote), ["new"]);
}

const RP_ID: &str = "pc.tailnet.ts.net";
const ORIGIN: &str = "https://pc.tailnet.ts.net:8443";
const PARTY: webauthn::Party = webauthn::Party {
    id: RP_ID,
    origin: ORIGIN,
};

fn b64(bytes: &[u8]) -> String {
    base64ct::Base64UrlUnpadded::encode_string(bytes)
}

use base64ct::Encoding;

fn challenge(options: &Value) -> Vec<u8> {
    base64ct::Base64UrlUnpadded::decode_vec(options["publicKey"]["challenge"].as_str().unwrap())
        .unwrap()
}

fn registration(authenticator: &Authenticator, options: &Value) -> passkey::RegistrationRequest {
    let (client, object) = authenticator.create(RP_ID, ORIGIN, &challenge(options));
    serde_json::from_value(json!({
        "id": b64(&authenticator.id),
        "rawId": b64(&authenticator.id),
        "type": "public-key",
        "response": { "clientDataJSON": b64(&client), "attestationObject": b64(&object) },
    }))
    .unwrap()
}

fn assertion(
    authenticator: &mut Authenticator,
    options: &Value,
    user: &str,
) -> passkey::LoginRequest {
    let (client, data, signature) = authenticator.get(RP_ID, ORIGIN, &challenge(options));
    serde_json::from_value(json!({
        "id": b64(&authenticator.id),
        "rawId": b64(&authenticator.id),
        "type": "public-key",
        "response": {
            "clientDataJSON": b64(&client),
            "authenticatorData": b64(&data),
            "signature": b64(&signature),
            "userHandle": b64(user.as_bytes()),
        },
    }))
    .unwrap()
}

struct Paired {
    _profile: tempfile::TempDir,
    remote: Arc<Remote>,
    statuses: Arc<Mutex<usize>>,
    toasts: Arc<Mutex<Vec<String>>>,
    token: String,
    id: String,
}

/// A remote with one paired phone.
fn paired() -> Paired {
    let (profile, remote, statuses) = counting_remote();
    let toasts = Arc::new(Mutex::new(Vec::new()));
    let shown = toasts.clone();
    remote.set_toast(Arc::new(move |body| shown.lock().unwrap().push(body)));
    let pairing = auth::Pairing::new(Instant::now());
    let code = pairing.code().to_string();
    remote.lock().pairing = Some(pairing);
    let (token, id, _) = remote.pair(&code, "<Pixel> & 9").unwrap();
    Paired {
        _profile: profile,
        remote,
        statuses,
        toasts,
        token,
        id,
    }
}

#[test]
fn pairing_shows_a_notification() {
    let Paired { toasts, .. } = paired();
    let deadline = Instant::now() + Duration::from_secs(5);
    while toasts.lock().unwrap().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        *toasts.lock().unwrap(),
        ["新しいスマホ「<Pixel> & 9」を登録しました"]
    );
}

#[test]
fn passkey_unlocks_a_paired_phone() {
    use passkey::{Denied, PasskeyError};
    let Paired {
        remote, token, id, ..
    } = paired();
    // The token alone opens nothing.
    assert_eq!(remote.unlocked(&token, None), Err(Denied::Session));
    assert_eq!(remote.unlocked(&token, Some("guess")), Err(Denied::Session));
    assert_eq!(remote.unlocked("wrong", None), Err(Denied::Token));
    assert_eq!(
        remote.login_options(&id, &PARTY),
        Err(PasskeyError::Missing)
    );
    assert!(!remote.status().devices[0].passkey);

    let options = remote.register_options(&id, &PARTY).unwrap();
    let key = &options["publicKey"];
    assert_eq!(key["rp"]["id"], RP_ID);
    assert_eq!(key["pubKeyCredParams"][0]["alg"], -7);
    assert_eq!(
        key["authenticatorSelection"]["userVerification"],
        "required"
    );
    assert_eq!(key["user"]["id"], b64(id.as_bytes()));
    let mut authenticator = Authenticator::new();
    let request = registration(&authenticator, &options);
    let session = remote.register_passkey(&id, &PARTY, &request).unwrap();
    assert!(remote.status().devices[0].passkey);
    assert_eq!(remote.unlocked(&token, Some(&session)), Ok(id.clone()));
    // The same response again, and another registration over the passkey.
    assert_eq!(
        remote.register_passkey(&id, &PARTY, &request),
        Err(PasskeyError::Exists)
    );
    assert_eq!(
        remote.register_options(&id, &PARTY),
        Err(PasskeyError::Exists)
    );

    let options = remote.login_options(&id, &PARTY).unwrap();
    assert_eq!(options["publicKey"]["rpId"], RP_ID);
    assert_eq!(
        options["publicKey"]["allowCredentials"][0]["id"],
        b64(&authenticator.id)
    );
    let request = assertion(&mut authenticator, &options, &id);
    let second = remote.login(&id, &PARTY, &request).unwrap();
    assert_ne!(second, session);
    assert_eq!(remote.unlocked(&token, Some(&second)), Ok(id.clone()));
    // A replayed login has no challenge left.
    assert_eq!(
        remote.login(&id, &PARTY, &request),
        Err(PasskeyError::Challenge)
    );
    // Revoking drops the sessions with the device.
    remote.revoke(&id).unwrap();
    assert_eq!(remote.unlocked(&token, Some(&second)), Err(Denied::Token));
}

#[test]
fn challenges_are_bound_to_their_ceremony() {
    use passkey::PasskeyError;
    let Paired { remote, id, .. } = paired();
    let mut authenticator = Authenticator::new();
    let options = remote.register_options(&id, &PARTY).unwrap();
    remote
        .register_passkey(&id, &PARTY, &registration(&authenticator, &options))
        .unwrap();
    // A login answered with a challenge issued for another device or
    // after a newer one replaced it fails.
    let stale = remote.login_options(&id, &PARTY).unwrap();
    let fresh = remote.login_options(&id, &PARTY).unwrap();
    assert_eq!(
        remote.login(&id, &PARTY, &assertion(&mut authenticator, &stale, &id)),
        Err(PasskeyError::Failed(webauthn::Failure::Challenge))
    );
    // That attempt spent the fresh challenge too.
    assert_eq!(
        remote.login(&id, &PARTY, &assertion(&mut authenticator, &fresh, &id)),
        Err(PasskeyError::Challenge)
    );
    // An expired challenge.
    let options = remote.login_options(&id, &PARTY).unwrap();
    remote.lock().unlock = unlock::Unlock::default();
    assert_eq!(
        remote.login(&id, &PARTY, &assertion(&mut authenticator, &options, &id)),
        Err(PasskeyError::Challenge)
    );
}

#[test]
fn failed_checks_are_rate_limited() {
    use passkey::PasskeyError;
    let Paired { remote, id, .. } = paired();
    let mut authenticator = Authenticator::new();
    let options = remote.register_options(&id, &PARTY).unwrap();
    remote
        .register_passkey(&id, &PARTY, &registration(&authenticator, &options))
        .unwrap();
    let mut impostor = Authenticator::new();
    impostor.id = authenticator.id.clone();
    for _ in 0..10 {
        let options = remote.login_options(&id, &PARTY).unwrap();
        assert_eq!(
            remote.login(&id, &PARTY, &assertion(&mut impostor, &options, &id)),
            Err(PasskeyError::Failed(webauthn::Failure::Signature))
        );
    }
    let options = remote.login_options(&id, &PARTY).unwrap();
    assert_eq!(
        remote.login(&id, &PARTY, &assertion(&mut authenticator, &options, &id)),
        Err(PasskeyError::Limited)
    );
}

#[test]
fn open_sockets_are_reported() {
    use passkey::Denied;
    let Paired {
        _profile,
        remote,
        statuses,
        token,
        id,
        ..
    } = paired();
    let authenticator = Authenticator::new();
    let options = remote.register_options(&id, &PARTY).unwrap();
    let session = remote
        .register_passkey(&id, &PARTY, &registration(&authenticator, &options))
        .unwrap();
    let connected = || remote.status().devices[0].connected;
    let emitted = || *statuses.lock().unwrap();
    assert!(matches!(
        remote.connect("wrong", &session),
        Err(Denied::Token)
    ));
    assert!(matches!(
        remote.connect(&token, "wrong"),
        Err(Denied::Session)
    ));
    assert!(!connected());
    let before = emitted();
    let first = remote.connect(&token, &session).unwrap();
    let second = remote.connect(&token, &session).unwrap();
    assert!(connected());
    assert_eq!(emitted(), before + 1);
    drop(first);
    assert!(connected());
    second.activity();
    drop(second);
    assert!(!connected());
    assert_eq!(emitted(), before + 2);
    // The session outlives the sockets until it is idle.
    assert_eq!(remote.unlocked(&token, Some(&session)), Ok(id));
}

/// Publishes a cmd terminal through `tailscale serve` for an outside client to
/// drive. Set CMDN_REMOTE_E2E to a folder: the test writes `info.json` there,
/// revokes every device when `revoke` appears, and stops when `done` appears.
#[test]
#[ignore = "publishes through tailscale serve; run by hand"]
fn serves_through_tailscale() {
    use std::{env, path::Path, sync::mpsc, time::Duration};
    use tauri::ipc::{Channel, InvokeResponseBody};

    let Some(folder) = env::var_os("CMDN_REMOTE_E2E").map(PathBuf::from) else {
        return;
    };
    let profile = tempfile::tempdir().unwrap();
    let terminals = Terminals::default();
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let log = events.clone();
    let remote = Remote::new(
        profile.path().into(),
        terminals.clone(),
        Arc::new(move |name, payload| {
            log.lock()
                .unwrap()
                .push(json!({ "event": name, "payload": payload }))
        }),
    );
    let listener = remote.clone();
    terminals.set_listener(Arc::new(move |event| listener.on_terminal_event(event)));

    let system = PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32");
    let responder = terminals.clone();
    let (ready, started) = mpsc::channel();
    let output = Channel::new(move |message| {
        if let InvokeResponseBody::Raw(bytes) = message
            && let Some((&0, data)) = bytes.split_first()
        {
            // The desktop xterm answers ConPTY's cursor query.
            if data.windows(4).any(|chunk| chunk == b"\x1b[6n") {
                responder.write("t1", "\x1b[1;1R".into());
            }
            let _ = ready.send(());
        }
        Ok(())
    });
    terminals
        .clone()
        .start(
            "t1".into(),
            folder.clone(),
            system,
            if env::var_os("CMDN_REMOTE_E2E_WSL").is_some() {
                Shell::Wsl
            } else {
                Shell::Cmd
            },
            crate::terminal::pty_size(100, 30),
            output,
        )
        .unwrap();
    started.recv_timeout(Duration::from_secs(10)).unwrap();
    remote.publish(json!({
        "activeWorkspace": folder,
        "workspaces": [{ "path": folder, "name": "e2e", "tabs": [{
            "key": "a", "name": "", "number": 1, "active": true,
            "panes": [{ "id": "t1", "number": 1, "shell": "cmd", "label": "cmd", "activity": "", "running": true }]
        }]}]
    }));

    let status = tauri::async_runtime::block_on(remote.set_enabled(true)).unwrap();
    assert!(status.running, "{status:?}");
    let pairing = remote.pairing_code().unwrap();
    fs::write(
        folder.join("info.json"),
        json!({ "url": status.url, "code": pairing.code, "pairUrl": pairing.url, "qr": pairing.qr_svg.len() })
            .to_string(),
    )
    .unwrap();

    let wait = |name: &str| {
        let deadline = Instant::now() + Duration::from_secs(300);
        while !Path::new(&folder.join(name)).exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(100));
        }
    };
    wait("revoke");
    for device in remote.status().devices {
        remote.revoke(&device.id).unwrap();
    }
    wait("done");
    let toggle = |enabled| tauri::async_runtime::block_on(remote.set_enabled(enabled)).unwrap();
    assert!(!toggle(false).running);
    // Turning it on again binds the port and starts `tailscale serve` again.
    let status = toggle(true);
    assert!(status.running, "{status:?}");

    // `tailscale serve` ending on its own is reported.
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let mut system = System::new().unwrap();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let parent = Pid::from_u32(std::process::id());
    let killed = system
        .processes()
        .values()
        .filter(|process| {
            process.parent() == Some(parent) && process.name().eq_ignore_ascii_case("tailscale.exe")
        })
        .filter(|process| process.kill())
        .count();
    assert_eq!(killed, 1);
    let wait_running = |running: bool, seconds| {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        while remote.status().running != running && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(100));
        }
        remote.status()
    };
    let status = wait_running(false, 10);
    assert!(
        !status.running && status.enabled && status.error.is_some(),
        "{status:?}"
    );
    // It comes back on its own.
    let status = wait_running(true, 30);
    assert!(status.running && status.error.is_none(), "{status:?}");

    // A failed start is retried too.
    assert!(!toggle(false).running);
    let busy = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, PORT)).unwrap();
    let status = toggle(true);
    assert!(!status.running && status.error.is_some(), "{status:?}");
    // The first retry fails the same way without reporting it again.
    let reported = events.lock().unwrap().len();
    thread::sleep(Duration::from_secs(8));
    assert_eq!(events.lock().unwrap().len(), reported);
    assert!(!remote.status().running && remote.lock().retrying);
    drop(busy);
    let status = wait_running(true, 40);
    assert!(status.running && status.error.is_none(), "{status:?}");

    let status = toggle(false);
    assert!(!status.running);
    fs::write(
        folder.join("events.json"),
        serde_json::to_string_pretty(&*events.lock().unwrap()).unwrap(),
    )
    .unwrap();
    terminals.close_all();
}
