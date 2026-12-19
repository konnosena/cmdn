use super::*;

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
    let deadline = Instant::now() + Duration::from_secs(10);
    while remote.status().running && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    let status = remote.status();
    assert!(
        !status.running && status.enabled && status.error.is_some(),
        "{status:?}"
    );
    let status = toggle(false);
    assert!(!status.running);
    fs::write(
        folder.join("events.json"),
        serde_json::to_string_pretty(&*events.lock().unwrap()).unwrap(),
    )
    .unwrap();
    terminals.close_all();
}
