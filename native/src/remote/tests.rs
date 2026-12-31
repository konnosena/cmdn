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
fn notification_titles_use_the_program_title_after_the_tab_name() {
    let mut state = state();
    state["workspaces"][0]["tabs"][0]["title"] = "Fix the login bug".into();
    state["workspaces"][0]["tabs"][1]["title"] = "npm test".into();
    assert_eq!(
        pane_title(&state, "t1").as_deref(),
        Some("work · Fix the login bug")
    );
    assert_eq!(pane_title(&state, "t3").as_deref(), Some("work · server"));
    state["workspaces"][0]["tabs"][0]["title"] = "".into();
    assert_eq!(pane_title(&state, "t1").as_deref(), Some("work · cmd"));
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
fn phone_input_is_reported_for_known_terminals_only() {
    use std::env;
    use tauri::ipc::Channel;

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
    remote.write_input("missing", "x".into());
    assert!(events.lock().unwrap().is_empty());

    let system = PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32");
    terminals
        .clone()
        .start(
            "t1".into(),
            profile.path().into(),
            system,
            Shell::Cmd,
            crate::terminal::pty_size(80, 24),
            Channel::new(|_| Ok(())),
        )
        .unwrap();
    remote.write_input("t1", "x".into());
    remote.write_input("missing", "x".into());
    terminals.close_all();
    assert_eq!(
        *events.lock().unwrap(),
        [json!({ "event": "remote-input", "payload": { "pane": "t1" } })]
    );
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

#[test]
fn settings_with_the_removed_security_options_still_load() {
    let config: Config = serde_json::from_str(
        r#"{"security":{"readOnly":true,"deviceBound":true},"enabled":true,"expiryDays":7,
            "devices":[{"id":"a","name":"phone","created":1,"lastSeen":2,
            "passkey":{"backup":{"eligible":true,"synced":true},"id":"aWQ","publicKey":"","signCount":0}}]}"#,
    )
    .unwrap();
    assert!(config.enabled);
    assert_eq!(config.expiry_days, Some(7));
    assert!(config.devices[0].passkey.is_some());
    assert!(!serde_json::to_string(&config).unwrap().contains("security"));
}

fn device(id: &str, last_seen: u64) -> Device {
    Device {
        id: id.into(),
        name: id.into(),
        created: last_seen,
        last_seen,
        push_subscriptions: Vec::new(),
        passkey: Some(StoredPasskey {
            id: b64(id.as_bytes()),
            public_key: String::new(),
            sign_count: 0,
        }),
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
    assert_eq!(remote.unlocked(Some(&session)), None);
    assert_eq!(*count.lock().unwrap(), 1);
    let saved: Config =
        serde_json::from_slice(&fs::read(profile.path().join(CONFIG_FILE)).unwrap()).unwrap();
    assert_eq!(saved.devices.len(), 2);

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

#[test]
fn devices_without_a_passkey_are_dropped_on_load() {
    let profile = tempfile::tempdir().unwrap();
    let now = now_ms();
    fs::write(
        profile.path().join(CONFIG_FILE),
        json!({
            "enabled": false,
            "devices": [
                { "id": "old", "name": "old", "tokenHash": "x", "created": now, "lastSeen": now },
                serde_json::to_value(device("new", now)).unwrap(),
            ],
        })
        .to_string(),
    )
    .unwrap();
    let remote = Remote::new(
        profile.path().into(),
        Terminals::default(),
        Arc::new(|_, _| {}),
    );
    let ids: Vec<_> = remote.status().devices.into_iter().map(|d| d.id).collect();
    assert_eq!(ids, ["new"]);
    let saved: Config =
        serde_json::from_slice(&fs::read(profile.path().join(CONFIG_FILE)).unwrap()).unwrap();
    assert_eq!(saved.devices.len(), 1);
}

#[test]
fn push_subscriptions_are_a_short_list() {
    let (_profile, remote, _count) = counting_remote();
    remote.lock().config.devices.push(device("a", now_ms()));
    let subscription = |n: usize| json!({ "endpoint": format!("https://push.example/{n}") });
    for n in 0..7 {
        remote.add_push("a", subscription(n));
    }
    // The same endpoint again replaces the earlier entry.
    remote.add_push("a", subscription(6));
    let endpoints = |remote: &Remote| -> Vec<String> {
        remote.lock().config.devices[0]
            .push_subscriptions
            .iter()
            .map(|s| s["endpoint"].as_str().unwrap().to_string())
            .collect()
    };
    let expected: Vec<String> = (2..7)
        .map(|n| format!("https://push.example/{n}"))
        .collect();
    assert_eq!(endpoints(&remote), expected);
    remote.remove_push("a", "https://push.example/4");
    remote.forget_subscription("a", &subscription(2));
    assert_eq!(
        endpoints(&remote),
        [
            "https://push.example/3",
            "https://push.example/5",
            "https://push.example/6"
        ]
    );
    assert!(remote.status().devices[0].push);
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
use passkey::{LoginRequest, PasskeyError, RegistrationRequest};

fn challenge(options: &Value) -> Vec<u8> {
    base64ct::Base64UrlUnpadded::decode_vec(options["publicKey"]["challenge"].as_str().unwrap())
        .unwrap()
}

fn registration(authenticator: &Authenticator, options: &Value) -> RegistrationRequest {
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
    user: Option<&str>,
) -> LoginRequest {
    let (client, data, signature) = authenticator.get(RP_ID, ORIGIN, &challenge(options));
    serde_json::from_value(json!({
        "id": b64(&authenticator.id),
        "rawId": b64(&authenticator.id),
        "type": "public-key",
        "response": {
            "clientDataJSON": b64(&client),
            "authenticatorData": b64(&data),
            "signature": b64(&signature),
            "userHandle": user.map(|user| b64(user.as_bytes())),
        },
    }))
    .unwrap()
}

struct Paired {
    _profile: tempfile::TempDir,
    remote: Arc<Remote>,
    statuses: Arc<Mutex<usize>>,
    toasts: Arc<Mutex<Vec<String>>>,
    ticket: String,
    id: String,
}

/// A remote with one phone that redeemed a pairing code.
fn paired() -> Paired {
    let (profile, remote, statuses) = counting_remote();
    let toasts = Arc::new(Mutex::new(Vec::new()));
    let shown = toasts.clone();
    remote.set_toast(Arc::new(move |body| shown.lock().unwrap().push(body)));
    let pairing = auth::Pairing::new(Instant::now());
    let code = pairing.code().to_string();
    remote.lock().pairing = Some(pairing);
    let (ticket, id, _) = remote.pair(&code, "<Pixel> & 9").unwrap();
    Paired {
        _profile: profile,
        remote,
        statuses,
        toasts,
        ticket,
        id,
    }
}

/// Registers a passkey for the paired phone and returns the first session.
fn register(paired: &Paired, authenticator: &Authenticator) -> passkey::Unlocked {
    let device = paired.remote.ticket_device(&paired.ticket).unwrap();
    let options = paired.remote.register_options(&device, &PARTY).unwrap();
    paired
        .remote
        .register_passkey(&device, &PARTY, &registration(authenticator, &options))
        .unwrap()
}

#[test]
fn synced_phone_passkeys_register_and_log_in() {
    let paired = paired();
    let auth = Authenticator::new();
    let remote = &paired.remote;
    // Backup eligible and backed up, as Google Password Manager and iCloud Keychain report.
    let options = remote.register_options(&paired.id, &PARTY).unwrap();
    let mut req = serde_json::json!({
        "id": b64(&auth.id),"rawId":b64(&auth.id),"type":"public-key",
        "response":{"clientDataJSON":b64(&auth.create(RP_ID,ORIGIN,&challenge(&options)).0)}
    });
    req["response"]["attestationObject"] = json!(b64(
        &auth.attestation_object(auth.auth_data(RP_ID, 0x1d, true))
    ));
    remote
        .register_passkey(&paired.id, &PARTY, &serde_json::from_value(req).unwrap())
        .unwrap();
    let attempt = || {
        let client = webauthn::authenticator::client_data(
            "webauthn.get",
            &challenge(&remote.login_options(&PARTY)),
            ORIGIN,
        );
        let data = auth.auth_data(RP_ID, 0x0d, false);
        let req = json!({"id":b64(&auth.id),"rawId":b64(&auth.id),"type":"public-key",
            "response":{"clientDataJSON":b64(&client),"authenticatorData":b64(&data),"signature":b64(&auth.sign(&data,&client)),"userHandle":b64(paired.id.as_bytes())}});
        remote.login(&PARTY, &serde_json::from_value(req).unwrap())
    };
    attempt().unwrap();
}

fn wait_for_toast(toasts: &Mutex<Vec<String>>) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while toasts.lock().unwrap().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    toasts.lock().unwrap().clone()
}

#[test]
fn ticket_registers_a_passkey_once() {
    let paired = paired();
    let remote = &paired.remote;
    // Pending until the passkey exists, and no notification yet.
    let status = remote.status();
    assert_eq!(status.devices.len(), 1);
    assert!(!status.devices[0].passkey);
    assert!(status.devices[0].expires_at.is_some());
    assert!(paired.toasts.lock().unwrap().is_empty());
    assert_eq!(remote.ticket_device("wrong"), None);
    assert_eq!(
        remote.ticket_device(&paired.ticket).as_deref(),
        Some(paired.id.as_str())
    );
    // The ticket is no session.
    assert_eq!(remote.unlocked(Some(&paired.ticket)), None);
    assert!(remote.connect(&paired.ticket).is_none());

    let options = remote.register_options(&paired.id, &PARTY).unwrap();
    let key = &options["publicKey"];
    assert_eq!(key["rp"]["id"], RP_ID);
    assert_eq!(key["pubKeyCredParams"][0]["alg"], -7);
    assert_eq!(key["authenticatorSelection"]["residentKey"], "required");
    assert_eq!(
        key["authenticatorSelection"]["userVerification"],
        "required"
    );
    assert_eq!(key["user"]["id"], b64(paired.id.as_bytes()));
    let name = key["user"]["name"].as_str().unwrap();
    let date = name.strip_prefix("cmdn (pc) - <Pixel> & 9 ").unwrap();
    assert!(
        date.len() == 10 && date.as_bytes()[4] == b'/' && date.as_bytes()[7] == b'/',
        "{name}"
    );
    assert_eq!(key["user"]["displayName"], name);
    let authenticator = Authenticator::new();
    let request = registration(&authenticator, &options);
    let unlocked = remote
        .register_passkey(&paired.id, &PARTY, &request)
        .unwrap();
    assert_eq!(unlocked.id, paired.id);
    assert_eq!(unlocked.name, "<Pixel> & 9");
    assert_eq!(unlocked.to_json()["idleMs"], 900_000);
    assert_eq!(unlocked.to_json()["device"]["id"], paired.id.as_str());
    assert_eq!(
        remote.unlocked(Some(&unlocked.session)),
        Some(paired.id.clone())
    );
    let status = remote.status();
    assert!(status.devices[0].passkey);
    assert_eq!(
        wait_for_toast(&paired.toasts),
        ["ブラウザーから操作に「<Pixel> & 9」を登録しました"]
    );

    // The ticket is burnt: it cannot register again or replace the passkey.
    assert_eq!(remote.ticket_device(&paired.ticket), None);
    assert_eq!(
        remote.register_options(&paired.id, &PARTY),
        Err(PasskeyError::Ticket)
    );
    assert_eq!(
        remote.register_passkey(&paired.id, &PARTY, &request),
        Err(PasskeyError::Ticket)
    );
}

#[test]
fn tickets_expire_with_their_pending_device() {
    let paired = paired();
    let remote = &paired.remote;
    let options = remote.register_options(&paired.id, &PARTY).unwrap();
    remote.lock().pending[0].expires = Instant::now();
    assert_eq!(remote.ticket_device(&paired.ticket), None);
    assert!(remote.status().devices.is_empty());
    assert_eq!(
        remote.register_passkey(
            &paired.id,
            &PARTY,
            &registration(&Authenticator::new(), &options)
        ),
        Err(PasskeyError::Ticket)
    );
}

#[test]
fn registration_is_verified() {
    let paired = paired();
    let remote = &paired.remote;
    let authenticator = Authenticator::new();
    // A response to a stale challenge fails and spends the current one.
    let stale = remote.register_options(&paired.id, &PARTY).unwrap();
    let fresh = remote.register_options(&paired.id, &PARTY).unwrap();
    assert_eq!(
        remote.register_passkey(&paired.id, &PARTY, &registration(&authenticator, &stale)),
        Err(PasskeyError::Failed(webauthn::Failure::Challenge))
    );
    assert_eq!(
        remote.register_passkey(&paired.id, &PARTY, &registration(&authenticator, &fresh)),
        Err(PasskeyError::Challenge)
    );
    // Still pending, so a correct attempt works.
    register(&paired, &authenticator);
}

#[test]
fn discoverable_login_finds_the_device() {
    let paired = paired();
    let remote = &paired.remote;
    let mut authenticator = Authenticator::new();
    let first = register(&paired, &authenticator);

    let options = remote.login_options(&PARTY);
    assert_eq!(options["publicKey"]["rpId"], RP_ID);
    assert!(options["publicKey"].get("allowCredentials").is_none());
    let request = assertion(&mut authenticator, &options, Some(&paired.id));
    let unlocked = remote.login(&PARTY, &request).unwrap();
    assert_eq!(unlocked.id, paired.id);
    assert_ne!(unlocked.session, first.session);
    assert_eq!(
        remote.unlocked(Some(&unlocked.session)),
        Some(paired.id.clone())
    );
    assert_eq!(
        remote.lock().config.devices[0]
            .passkey
            .as_ref()
            .unwrap()
            .sign_count,
        1
    );

    // A replayed login has no challenge left.
    assert_eq!(remote.login(&PARTY, &request), Err(PasskeyError::Challenge));
    // The user handle must name the credential's device.
    let options = remote.login_options(&PARTY);
    assert_eq!(
        remote.login(
            &PARTY,
            &assertion(&mut authenticator, &options, Some("someone"))
        ),
        Err(PasskeyError::Failed(webauthn::Failure::Credential))
    );
    let options = remote.login_options(&PARTY);
    assert_eq!(
        remote.login(&PARTY, &assertion(&mut authenticator, &options, None)),
        Err(PasskeyError::Failed(webauthn::Failure::Credential))
    );
    // A passkey nobody registered.
    let options = remote.login_options(&PARTY);
    assert_eq!(
        remote.login(
            &PARTY,
            &assertion(&mut Authenticator::new(), &options, Some(&paired.id))
        ),
        Err(PasskeyError::UnknownCredential)
    );

    // Revoking drops the sessions; the passkey is then unknown.
    remote.revoke(&paired.id).unwrap();
    assert_eq!(remote.unlocked(Some(&unlocked.session)), None);
    let options = remote.login_options(&PARTY);
    assert_eq!(
        remote.login(
            &PARTY,
            &assertion(&mut authenticator, &options, Some(&paired.id))
        ),
        Err(PasskeyError::UnknownCredential)
    );
}

/// Adds a second registered phone and returns its passkey.
fn second_phone(paired: &Paired) -> (String, Authenticator) {
    let pairing = auth::Pairing::new(Instant::now());
    let code = pairing.code().to_string();
    paired.remote.lock().pairing = Some(pairing);
    let (ticket, id, _) = paired.remote.pair(&code, "other").unwrap();
    let authenticator = Authenticator::new();
    let device = paired.remote.ticket_device(&ticket).unwrap();
    let options = paired.remote.register_options(&device, &PARTY).unwrap();
    paired
        .remote
        .register_passkey(&device, &PARTY, &registration(&authenticator, &options))
        .unwrap();
    (id, authenticator)
}

#[test]
fn failed_logins_are_limited_per_credential() {
    let paired = paired();
    let remote = &paired.remote;
    let mut authenticator = Authenticator::new();
    register(&paired, &authenticator);
    let (other, mut other_authenticator) = second_phone(&paired);
    // Garbage, unknown passkeys and missing challenges never count.
    for _ in 0..20 {
        let options = remote.login_options(&PARTY);
        assert_eq!(
            remote.login(
                &PARTY,
                &assertion(&mut Authenticator::new(), &options, Some(&paired.id))
            ),
            Err(PasskeyError::UnknownCredential)
        );
        let garbage: LoginRequest = serde_json::from_value(json!({
            "id": "x", "rawId": "!", "type": "public-key",
            "response": {
                "clientDataJSON": "!", "authenticatorData": "", "signature": "",
                "userHandle": b64(paired.id.as_bytes()),
            },
        }))
        .unwrap();
        assert_eq!(
            remote.login(&PARTY, &garbage),
            Err(PasskeyError::Failed(webauthn::Failure::Malformed))
        );
        let forged = json!({ "publicKey": { "challenge": b64(&[0; unlock::LOGIN_CHALLENGE]) } });
        assert_eq!(
            remote.login(
                &PARTY,
                &assertion(&mut authenticator, &forged, Some(&paired.id))
            ),
            Err(PasskeyError::Challenge)
        );
    }
    let options = remote.login_options(&PARTY);
    let fine = remote.login(
        &PARTY,
        &assertion(&mut authenticator, &options, Some(&paired.id)),
    );
    assert!(fine.is_ok(), "{fine:?}");

    // Bad signatures for one credential limit only that credential.
    let mut impostor = Authenticator::new();
    impostor.id = authenticator.id.clone();
    for _ in 0..10 {
        let options = remote.login_options(&PARTY);
        assert_eq!(
            remote.login(
                &PARTY,
                &assertion(&mut impostor, &options, Some(&paired.id))
            ),
            Err(PasskeyError::Failed(webauthn::Failure::Signature))
        );
    }
    let options = remote.login_options(&PARTY);
    assert_eq!(
        remote.login(
            &PARTY,
            &assertion(&mut authenticator, &options, Some(&paired.id))
        ),
        Err(PasskeyError::Limited)
    );
    let options = remote.login_options(&PARTY);
    assert!(
        remote
            .login(
                &PARTY,
                &assertion(&mut other_authenticator, &options, Some(&other))
            )
            .is_ok()
    );
    // The limited attempt spent its challenge too.
    remote.lock().unlock.forget(&paired.id);
    assert_eq!(
        remote.login(
            &PARTY,
            &assertion(&mut authenticator, &options, Some(&paired.id))
        ),
        Err(PasskeyError::Challenge)
    );
}

#[test]
fn polling_options_locks_no_one_out() {
    let paired = paired();
    let remote = &paired.remote;
    // The create screen refreshes its options; only the newest counts.
    for _ in 0..20 {
        remote.register_options(&paired.id, &PARTY).unwrap();
    }
    let mut authenticator = Authenticator::new();
    let session = register(&paired, &authenticator).session;
    let seen = remote.lock().config.devices[0].last_seen;
    remote.lock().config.devices[0].last_seen = seen - 5 * DAY;
    // The lock screen refreshes too, and anyone can ask for options: none
    // of them pushes out the phone's own challenge.
    let early = remote.login_options(&PARTY);
    for _ in 0..1000 {
        remote.login_options(&PARTY);
    }
    assert_eq!(remote.lock().config.devices[0].last_seen, seen - 5 * DAY);
    assert!(
        remote
            .login(
                &PARTY,
                &assertion(&mut authenticator, &early, Some(&paired.id))
            )
            .is_ok()
    );
    assert!(remote.unlocked(Some(&session)).is_some());
}

/// Marks the remote as running without starting anything.
fn pretend_running(remote: &Remote) {
    remote.lock().running = Some(Running {
        generation: 1,
        node: Node {
            host: RP_ID.into(),
            login: "me@example.com".into(),
        },
        shutdown: Arc::new(Notify::new()),
        serve: tailscale::Serve::detached(),
    });
}

#[test]
fn open_sockets_are_reported() {
    let paired = paired();
    let remote = &paired.remote;
    pretend_running(remote);
    let session = register(&paired, &Authenticator::new()).session;
    let connected = || remote.status().devices[0].connected;
    let emitted = || *paired.statuses.lock().unwrap();
    assert!(remote.connect("wrong").is_none());
    assert!(!connected());
    let before = emitted();
    let first = remote.connect(&session).unwrap();
    let second = remote.connect(&session).unwrap();
    assert_eq!(first.device, paired.id);
    assert!(connected());
    assert_eq!(emitted(), before + 1);
    drop(first);
    assert!(connected());
    assert!(second.activity());
    drop(second);
    assert!(!connected());
    assert_eq!(emitted(), before + 2);
    // The session outlives the sockets until it is idle.
    assert_eq!(remote.unlocked(Some(&session)), Some(paired.id.clone()));
}

#[test]
fn revoking_ends_sessions_even_if_saving_fails() {
    let paired = paired();
    let remote = &paired.remote;
    pretend_running(remote);
    let session = register(&paired, &Authenticator::new()).session;
    let connection = remote.connect(&session).unwrap();
    let mut revoked = remote.broadcast.subscribe();
    // The profile folder becomes a file, so nothing can be saved.
    let profile = remote.profile.clone();
    fs::remove_dir_all(&profile).unwrap();
    fs::write(&profile, "").unwrap();
    assert!(remote.revoke(&paired.id).is_err());
    assert!(matches!(revoked.try_recv(), Ok(Broadcast::Revoked(id, _)) if id == paired.id));
    assert_eq!(remote.unlocked(Some(&session)), None);
    assert!(!connection.activity());
    assert!(remote.status().devices.is_empty());
    fs::remove_file(&profile).unwrap();
}

#[test]
fn turning_off_stops_even_if_saving_fails() {
    let paired = paired();
    let remote = &paired.remote;
    remote.lock().config.enabled = true;
    pretend_running(remote);
    let session = register(&paired, &Authenticator::new()).session;
    let profile = remote.profile.clone();
    fs::remove_dir_all(&profile).unwrap();
    fs::write(&profile, "").unwrap();
    assert!(tauri::async_runtime::block_on(remote.set_enabled(false)).is_err());
    let status = remote.status();
    assert!(!status.enabled && !status.running);
    assert_eq!(remote.unlocked(Some(&session)), None);
    // Turning on without saving does not start anything.
    assert!(tauri::async_runtime::block_on(remote.set_enabled(true)).is_err());
    assert!(!remote.status().enabled);
    fs::remove_file(&profile).unwrap();
}

#[test]
fn stopping_forgets_pending_phones_and_connections() {
    let paired = paired();
    let remote = &paired.remote;
    pretend_running(remote);
    let session = register(&paired, &Authenticator::new()).session;
    let connection = remote.connect(&session).unwrap();
    let pairing = auth::Pairing::new(Instant::now());
    let code = pairing.code().to_string();
    remote.lock().pairing = Some(pairing);
    let (ticket, ..) = remote.pair(&code, "later").unwrap();
    let status = remote.status();
    assert_eq!(status.devices.len(), 2);
    assert!(status.devices[0].connected && !status.devices[0].pending);
    assert!(status.devices[1].pending && status.devices[1].last_seen.is_none());
    let json = serde_json::to_value(&status.devices[1]).unwrap();
    assert_eq!(json["pending"], true);
    assert_eq!(json["lastSeen"], Value::Null);

    remote.stop();
    // The socket has not closed yet, but the phone is no longer connected.
    let status = remote.status();
    assert_eq!(status.devices.len(), 1);
    assert!(!status.devices[0].connected);
    assert_eq!(remote.ticket_device(&ticket), None);
    assert!(!connection.activity());
}

#[test]
fn device_names_lose_control_and_format_characters() {
    assert_eq!(device_name("  Pixel 9  "), "Pixel 9");
    assert_eq!(device_name("a\u{202E}b\u{200B}c\nd\u{7}e\u{FEFF}"), "abcde");
    assert_eq!(device_name("\u{E0041}\u{2066}x\u{2069}"), "x");
    assert_eq!(device_name("\u{200B} \u{0}"), "ブラウザー");
    assert_eq!(device_name(""), "ブラウザー");
    assert_eq!(device_name(&"あ".repeat(100)).chars().count(), MAX_NAME);
    assert_eq!(device_name("<Pixel> & 9"), "<Pixel> & 9");
}

/// Publishes a cmd terminal through `tailscale serve` for an outside client to
/// drive (pair, register a passkey, log in, use the WebSocket). Set
/// CMDN_REMOTE_E2E to a folder: the test writes `info.json` there, checks the
/// device and revokes it when `revoke` appears, and stops when `done` appears.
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
        json!({
            "url": status.url,
            "code": pairing.code,
            "pairUrl": pairing.url,
            "qr": pairing.qr_svg.len(),
            "login": remote.lock().running.as_ref().unwrap().node.login,
        })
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
    // The driver registered a passkey, subscribed to push and keeps a
    // WebSocket open.
    let devices = remote.status().devices;
    assert_eq!(devices.len(), 1, "{devices:?}");
    assert!(
        devices[0].passkey && devices[0].push && devices[0].connected,
        "{devices:?}"
    );
    for device in devices {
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

#[tokio::test]
async fn emergency_forgets_phone_and_invalidates_its_session() {
    let paired = paired();
    let remote = &paired.remote;
    pretend_running(remote);
    let session = register(&paired, &Authenticator::new()).session;
    assert!(remote.unlocked(Some(&session)).is_some());
    remote.emergency().await.unwrap();
    assert!(remote.unlocked(Some(&session)).is_none());
    assert!(!remote.status().enabled && !remote.status().running);
    assert!(remote.status().devices.is_empty());
}

pub(crate) const CLAUDE_SESSION: &str = "3f2a9c1e-7b4d-4e8a-9c21-5d6e7f8a9b01";
pub(crate) const OPENCODE_SESSION: &str = "ses_4Fq9ZrT2mXc8LpB1kD7wQe3NaY";

/// Made-up sessions in place of this PC's, newest first as the scan gives them.
pub(crate) fn scanned_sessions(remote: &Remote) {
    remote.set_session_source(Arc::new(|| {
        vec![
            Session {
                tool: Tool::Claude,
                id: CLAUDE_SESSION.into(),
                title: "ログイン画面の入力チェックを直す".into(),
                cwd: r"C:\work\demo".into(),
                updated: 1_767_100_000_000,
            },
            Session {
                tool: Tool::OpenCode,
                id: OPENCODE_SESSION.into(),
                title: "Refactor the settings dialog".into(),
                cwd: r"C:\Users\me\プロジェクト".into(),
                updated: 1_767_000_000_000,
            },
        ]
    }));
}

/// The list the phone and the Android app get for `scanned_sessions`.
pub(crate) fn listed_sessions() -> Value {
    json!({ "type": "sessions", "items": [
        { "tool": "claude", "id": CLAUDE_SESSION, "title": "ログイン画面の入力チェックを直す",
          "folder": "demo", "path": r"C:\work\demo", "updated": 1_767_100_000_000_u64 },
        { "tool": "opencode", "id": OPENCODE_SESSION, "title": "Refactor the settings dialog",
          "folder": "プロジェクト", "path": r"C:\Users\me\プロジェクト", "updated": 1_767_000_000_000_u64 },
    ]})
}

#[test]
fn the_state_says_sessions_can_be_listed() {
    let profile = tempfile::tempdir().unwrap();
    let remote = Remote::new(
        profile.path().into(),
        Terminals::default(),
        Arc::new(|_, _| {}),
    );
    let message: Value = serde_json::from_str(&remote.state_message()).unwrap();
    assert_eq!(message["type"], "state");
    assert_eq!(message["sessions"], true);
}

#[test]
fn a_folder_name_is_its_last_part() {
    assert_eq!(sessions::folder_name(r"C:\work\demo"), "demo");
    assert_eq!(sessions::folder_name(r"C:\work\demo\"), "demo");
    assert_eq!(
        sessions::folder_name(r"\\server\share\プロジェクト"),
        "プロジェクト"
    );
    assert_eq!(sessions::folder_name(r"C:\"), "C:");
}
