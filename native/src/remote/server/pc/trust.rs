//! The host and controller keep separate, directional records. Only metadata leaves Rust.
use super::*;
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, ptr};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};

const FILE: &str = "pc-trust.dat";

pub(super) fn dpapi(data: &[u8], protect: bool) -> std::io::Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into().map_err(std::io::Error::other)?,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // DPAPI owns the output allocation. No machine-wide scope or interactive prompts.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &input,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(result)
    }
}

// Records from earlier builds may carry a `scope`; it is ignored.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Device {
    pub id: String,
    pub key: [u8; 32],
    pub name: String,
    pub address: Ipv4Addr,
    // True only on the machine granting access.
    pub incoming: bool,
    #[serde(default)]
    pub identity: Option<identity::Identity>,
    /// Milliseconds since the Unix epoch. Incoming: the last session. Outgoing:
    /// the last successful connection, shown only; the host decides what has lapsed.
    #[serde(default)]
    pub last_used: u64,
}

const DEFAULT_DAYS: u32 = 30;

/// This PC's registrations. Incoming devices lapse `days` after their last use.
#[derive(Serialize, Deserialize)]
struct Store {
    days: u32,
    devices: Vec<Device>,
}

impl Store {
    fn lapsed(&self, device: &Device, now: u64) -> bool {
        device.incoming && lapsed(device, self.days, now)
    }
}

fn lapsed(device: &Device, days: u32, now: u64) -> bool {
    device
        .last_used
        .saturating_add(u64::from(days) * crate::remote::DAY)
        <= now
}

/// Earlier builds saved a bare list, each device with a fixed deadline and
/// possibly read-only. A read-only registration must not turn into full
/// control, and a lapsed one stays lapsed: both are dropped.
fn migrate(records: Vec<Value>, now: u64) -> Result<Store, Error> {
    let mut devices = Vec::new();
    for record in records {
        let expires = record.get("expires").and_then(Value::as_u64).unwrap_or(0);
        let read_only = record.get("read_only").and_then(Value::as_bool) == Some(true);
        let mut device: Device = serde_json::from_value(record)?;
        if read_only || (expires != 0 && expires <= now) {
            continue;
        }
        device.last_used = now;
        devices.push(device);
    }
    Ok(Store {
        days: DEFAULT_DAYS,
        devices,
    })
}

/// The store as saved, migrated and without lapsed devices, and whether that
/// differs from the file.
fn load(remote: &Remote) -> Result<(Store, bool), Error> {
    let bytes = match fs::read(remote.profile.join(FILE)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((
                Store {
                    days: DEFAULT_DAYS,
                    devices: Vec::new(),
                },
                false,
            ));
        }
        Err(e) => return Err(e.into()),
    };
    let now = crate::remote::now_ms();
    let (mut store, mut changed) = match serde_json::from_slice(&dpapi(&bytes, false)?)? {
        Value::Array(records) => (migrate(records, now)?, true),
        value => (serde_json::from_value::<Store>(value)?, false),
    };
    if !crate::remote::EXPIRY_CHOICES.contains(&store.days) {
        store.days = DEFAULT_DAYS;
        changed = true;
    }
    let before = store.devices.len();
    let devices = std::mem::take(&mut store.devices);
    store.devices = devices
        .into_iter()
        .filter(|device| !store.lapsed(device, now))
        .collect();
    let removed = store.devices.len() != before;
    Ok((store, changed || removed))
}

fn read(remote: &Remote) -> Result<Store, String> {
    let _guard = remote.pc_store.lock().unwrap();
    let (store, changed) = load(remote).map_err(|e| format!("PCの登録情報を開けません。{e}"))?;
    // Persist the migration once, so that reloading never revives a lapsed device.
    if changed {
        save_file(remote, FILE, &store).map_err(|e| e.to_string())?;
    }
    Ok(store)
}

pub(super) fn list(remote: &Remote) -> Result<Vec<Device>, String> {
    Ok(read(remote)?.devices)
}

/// Days without use after which an incoming device lapses.
pub(super) fn days(remote: &Remote) -> Result<u32, String> {
    Ok(read(remote)?.days)
}

pub(super) fn save_file(remote: &Remote, file: &str, value: &impl Serialize) -> Result<(), Error> {
    let bytes = dpapi(&serde_json::to_vec(value)?, true)?;
    fs::create_dir_all(&remote.profile)?;
    let mut temp = tempfile::NamedTempFile::new_in(&remote.profile)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(remote.profile.join(file))?;
    Ok(())
}

const HISTORY: &str = "pc-history.dat";
fn read_history(remote: &Remote) -> Result<Vec<Value>, Error> {
    match fs::read(remote.profile.join(HISTORY)) {
        Ok(bytes) => Ok(serde_json::from_slice(&dpapi(&bytes, false)?)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

pub(in crate::remote) fn history(remote: &Remote) -> Result<Vec<Value>, String> {
    let _guard = remote.pc_store.lock().unwrap();
    read_history(remote).map_err(|e| e.to_string())
}

pub(in crate::remote) fn log(remote: &Remote, peer: &str, event: &str, incoming: bool) {
    let record = || -> Result<(), Error> {
        let _guard = remote.pc_store.lock().unwrap();
        let mut rows = read_history(remote)?;
        rows.insert(
            0,
            json!({"time":crate::remote::now_ms(),"peer":peer,"event":event,"incoming":incoming}),
        );
        rows.truncate(100);
        save_file(remote, HISTORY, &rows)
    };
    let failed = record().is_err();
    if let Some(toast) = remote.toast.get() {
        let direction = if incoming { "受信" } else { "送信" };
        let warn = if failed {
            "（履歴の保存に失敗）"
        } else {
            ""
        };
        toast(format!("cmdn・{direction}　{peer}　{event}{warn}"));
    }
}

fn update(
    remote: &Remote,
    change: impl FnOnce(&mut Store, u64) -> Result<(), Error>,
) -> Result<(), String> {
    let _guard = remote.pc_store.lock().unwrap();
    let save = || -> Result<(), Error> {
        let (mut store, _) = load(remote)?;
        change(&mut store, *_guard)?;
        save_file(remote, FILE, &store)
    };
    save().map_err(|e| format!("PCの登録情報を保存できません。{e}"))
}

pub(super) fn add(remote: &Remote, generation: u64, device: Device) -> Result<(), String> {
    update(remote, |store, current| {
        if generation != current {
            return Err("緊急停止により登録を中止しました。".into());
        }
        if store.devices.iter().any(|d| d.id == device.id) {
            return Err("登録IDが重複しています。".into());
        }
        store.devices.push(device);
        Ok(())
    })
}

/// Records a use of a saved device now, and where it was reached. False when
/// the device is no longer registered (removed or lapsed).
pub(super) fn touch(remote: &Remote, id: &str, address: Option<Ipv4Addr>) -> bool {
    let mut found = false;
    let saved = update(remote, |store, _| {
        if let Some(device) = store.devices.iter_mut().find(|d| d.id == id) {
            device.last_used = crate::remote::now_ms();
            if let Some(address) = address {
                device.address = address;
            }
            found = true;
        }
        Ok(())
    });
    saved.is_ok() && found
}

// Ends sharing, discarding the listener's snapshot of the saved keys and any
// pending handshakes along with the active session.
fn stop_sharing(remote: &Remote) {
    if let Some(stop) = remote.pc.lock().unwrap().as_ref() {
        stop.notify_one();
    }
}

/// Applies a new period to every incoming device at once.
pub(in crate::remote) fn set_days(remote: &Remote, days: u32) -> Result<(), String> {
    if !crate::remote::EXPIRY_CHOICES.contains(&days) {
        return Err("登録の期限は 7 日、30 日、90 日のいずれかです。".into());
    }
    let mut removed = false;
    update(remote, |store, _| {
        let now = crate::remote::now_ms();
        let before = store.devices.len();
        store.days = days;
        store
            .devices
            .retain(|device| !(device.incoming && lapsed(device, days, now)));
        removed = store.devices.len() != before;
        Ok(())
    })?;
    if removed {
        stop_sharing(remote);
    }
    Ok(())
}

pub(in crate::remote) fn clear_trust(remote: &Remote) -> Result<(), String> {
    let mut current = remote.pc_store.lock().unwrap();
    *current = current.wrapping_add(1);
    crate::pc_security::cancel_sessions();
    let days = load(remote).map_or(DEFAULT_DAYS, |(store, _)| store.days);
    let empty = Store {
        days,
        devices: Vec::new(),
    };
    save_file(remote, FILE, &empty).map_err(|e| e.to_string())
}

pub(in crate::remote) fn devices(remote: &Remote) -> Result<Value, String> {
    let store = read(remote)?;
    let devices = store.devices.iter().map(|d| {
        let android = d.identity.as_ref().is_some_and(identity::Identity::android);
        // Android registrations are named "Android・<model>"; the list says Android itself.
        let name = if android {
            d.name.strip_prefix("Android・").unwrap_or(&d.name)
        } else {
            &d.name
        };
        json!({
            "id":d.id,"name":name,"address":d.address,"incoming":d.incoming,
            "legacy":d.identity.is_none(),"android":android,"lastUsed":d.last_used
        })
    });
    Ok(json!({"days":store.days,"devices":devices.collect::<Vec<_>>()}))
}

pub(in crate::remote) fn forget(remote: &Remote, id: &str) -> Result<(), String> {
    let mut incoming = false;
    update(remote, |store, _| {
        let index = store
            .devices
            .iter()
            .position(|d| d.id == id)
            .ok_or("登録がありません。")?;
        incoming = store.devices.remove(index).incoming;
        Ok(())
    })?;
    if incoming {
        stop_sharing(remote);
    }
    Ok(())
}

fn name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into())
}

fn label(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(63)
        .collect()
}

#[derive(Deserialize)]
struct Grant {
    id: String,
    key: [u8; 32],
    name: String,
}

pub(super) async fn enroll_host(
    remote: &Remote,
    link: &mut Link,
    ip: Ipv4Addr,
) -> Result<String, Error> {
    let generation = *remote.pc_store.lock().unwrap();
    let mut peer = label(std::str::from_utf8(&link.read().await?)?);
    if peer.is_empty() {
        return Err("missing name".into());
    }
    if link
        .identity
        .as_ref()
        .is_some_and(identity::Identity::android)
    {
        peer = format!("Android・{peer}");
    }
    approve(remote, format!("{peer} ({ip})")).await?;
    let (id, key) = (auth::new_id(), auth::random_bytes::<32>());
    let now = crate::remote::now_ms();
    let days = days(remote)?;
    // Android 0.5.0 and earlier Windows builds require `expires` and
    // `read_only`. 0.5.0 stops offering this PC once `expires` passes; it is
    // updated over its first session long before that.
    let grant = json!({
        "id": id, "key": key, "name": name(),
        "expires": now + u64::from(days) * crate::remote::DAY, "read_only": false,
    });
    link.write(&serde_json::to_vec(&grant)?).await?;
    if link.read().await? != b"stored" {
        return Err("not saved".into());
    }
    add(
        remote,
        generation,
        Device {
            id: id.clone(),
            key,
            name: peer.clone(),
            address: ip,
            incoming: true,
            identity: link.identity.clone(),
            last_used: now,
        },
    )?;
    link.device = Some(id);
    link.write(b"registered").await?;
    Ok(peer)
}

pub(super) async fn enroll_client(
    remote: &Remote,
    link: &mut Link,
    ip: Ipv4Addr,
) -> Result<(), Error> {
    let generation = *remote.pc_store.lock().unwrap();
    link.write(name().as_bytes()).await?;
    let grant: Grant = serde_json::from_slice(&link.read().await?)?;
    if grant.id.len() != 12 || !grant.id.is_ascii() {
        return Err("invalid id".into());
    }
    let id = grant.id;
    add(
        remote,
        generation,
        Device {
            id: id.clone(),
            key: grant.key,
            name: label(&grant.name),
            address: ip,
            incoming: false,
            identity: link.identity.clone(),
            last_used: crate::remote::now_ms(),
        },
    )?;
    let confirmed = async {
        link.write(b"stored").await?;
        if link.read().await? != b"registered" {
            return Err("not registered".into());
        }
        Ok::<_, Error>(())
    }
    .await;
    if confirmed.is_err() {
        let _ = forget(remote, &id);
    }
    confirmed
}

pub(in crate::remote::server) async fn approve(
    remote: &Remote,
    display: String,
) -> Result<(), Error> {
    let id = auth::new_id();
    let (tx, rx) = tokio::sync::oneshot::channel();
    {
        let mut pending = remote.pc_approval.lock().unwrap();
        if pending.as_ref().is_some_and(|(_, tx)| !tx.is_closed()) {
            return Err("busy".into());
        }
        *pending = Some((id.clone(), tx));
    }

    if let Some(toast) = remote.toast.get() {
        toast(format!(
            "{display} からの登録依頼をcmdnで確認してください。"
        ));
    }
    (remote.emit)("pc-approval", json!({"id":id,"peer":display}));
    struct Prompt<'a>(&'a Remote, &'a str);
    impl Drop for Prompt<'_> {
        fn drop(&mut self) {
            (self.0.emit)("approval-ended", json!({"id":self.1}));
        }
    }
    let _prompt = Prompt(remote, &id);
    let approved = matches!(timeout(Duration::from_secs(90), rx).await, Ok(Ok(true)));

    if !approved {
        log(remote, &display, "登録拒否・時間切れ", true);
        return Err("approval denied".into());
    }
    Ok(())
}
