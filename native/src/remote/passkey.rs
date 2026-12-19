//! Passkey registration and login, and the sessions they unlock. The
//! passkey is the device's identity: after registering, a phone logs in with
//! a discoverable credential and nothing else.

use std::{sync::Arc, time::Instant};

use base64ct::{Base64UrlUnpadded, Encoding};
use serde::Deserialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use windows_sys::Win32::{Foundation::SYSTEMTIME, System::SystemInformation::GetLocalTime};

use super::{
    Device, Remote, StoredPasskey, now_ms,
    unlock::SESSION_IDLE,
    webauthn::{self, Assertion, Credential, Failure, Party, Response},
};

const TIMEOUT_MS: u64 = 120_000;

#[derive(Debug, PartialEq, Eq)]
pub enum PasskeyError {
    /// The registration ticket is wrong or expired: pair again.
    Ticket,
    /// The credential belongs to no device (revoked or expired).
    UnknownCredential,
    /// Too many failed checks recently.
    Limited,
    /// No unused, unexpired challenge.
    Challenge,
    Failed(Failure),
}

/// A phone that proved its passkey.
#[derive(Debug, PartialEq, Eq)]
pub struct Unlocked {
    pub session: String,
    pub id: String,
    pub name: String,
}

impl Unlocked {
    pub fn to_json(&self) -> Value {
        json!({
            "session": self.session,
            "idleMs": SESSION_IDLE.as_millis() as u64,
            "device": { "id": self.id, "name": self.name },
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistrationRequest {
    id: String,
    raw_id: String,
    r#type: String,
    response: AttestationResponse,
}

#[derive(Deserialize)]
struct AttestationResponse {
    #[serde(rename = "clientDataJSON")]
    client_data_json: String,
    #[serde(rename = "attestationObject")]
    attestation_object: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginRequest {
    id: String,
    raw_id: String,
    r#type: String,
    response: AssertionResponse,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AssertionResponse {
    #[serde(rename = "clientDataJSON")]
    client_data_json: String,
    authenticator_data: String,
    signature: String,
    #[serde(default)]
    user_handle: Option<String>,
}

fn decode(text: &str) -> Result<Vec<u8>, Failure> {
    Base64UrlUnpadded::decode_vec(text).map_err(|_| Failure::Malformed)
}

fn encode(bytes: &[u8]) -> String {
    Base64UrlUnpadded::encode_string(bytes)
}

/// The WebAuthn user handle of a device.
fn user_handle(device: &str) -> &[u8] {
    device.as_bytes()
}

fn verify_registration(
    party: &Party,
    challenge: &[u8],
    request: &RegistrationRequest,
) -> Result<Credential, Failure> {
    let raw_id = decode(&request.raw_id)?;
    let client_data_json = decode(&request.response.client_data_json)?;
    let attestation_object = decode(&request.response.attestation_object)?;
    webauthn::verify_registration(
        party,
        challenge,
        &Response {
            id: &request.id,
            raw_id: &raw_id,
            kind: &request.r#type,
            client_data_json: &client_data_json,
        },
        &attestation_object,
    )
}

struct DecodedLogin {
    raw_id: Vec<u8>,
    client_data_json: Vec<u8>,
    authenticator_data: Vec<u8>,
    signature: Vec<u8>,
    user_handle: Vec<u8>,
}

impl DecodedLogin {
    fn new(request: &LoginRequest) -> Result<Self, Failure> {
        // A discoverable credential always names its user.
        let user_handle = decode(request.response.user_handle.as_deref().unwrap_or_default())?;
        if user_handle.is_empty() {
            return Err(Failure::Credential);
        }
        Ok(Self {
            raw_id: decode(&request.raw_id)?,
            client_data_json: decode(&request.response.client_data_json)?,
            authenticator_data: decode(&request.response.authenticator_data)?,
            signature: decode(&request.response.signature)?,
            user_handle,
        })
    }
}

fn verify_login(
    party: &Party,
    challenge: &[u8],
    device: &Device,
    stored: &StoredPasskey,
    request: &LoginRequest,
    login: &DecodedLogin,
) -> Result<u32, Failure> {
    let credential = Credential {
        id: decode(&stored.id)?,
        public_key: decode(&stored.public_key)?,
        sign_count: stored.sign_count,
    };
    webauthn::verify_assertion(
        party,
        challenge,
        &credential,
        user_handle(&device.id),
        &Assertion {
            response: Response {
                id: &request.id,
                raw_id: &login.raw_id,
                kind: &request.r#type,
                client_data_json: &login.client_data_json,
            },
            authenticator_data: &login.authenticator_data,
            signature: &login.signature,
            user_handle: Some(&login.user_handle),
        },
    )
}

/// "cmdn (<first label of the PC's host name>)", so that passkeys of
/// several PCs can be told apart.
fn credential_name(party: &Party, device: &str, date: &str) -> String {
    let host = party.id.split('.').next().unwrap_or(party.id);
    format!("cmdn ({host}) - {device} {date}")
}

/// Today's local date as YYYY/MM/DD.
fn today() -> String {
    let mut time: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut time) };
    format!("{:04}/{:02}/{:02}", time.wYear, time.wMonth, time.wDay)
}

impl Remote {
    pub(super) fn register_options(
        &self,
        device: &str,
        party: &Party,
    ) -> Result<Value, PasskeyError> {
        let mut inner = self.lock();
        let pending = inner
            .pending
            .iter()
            .find(|pending| pending.id == device)
            .ok_or(PasskeyError::Ticket)?;
        // Distinct per registration, so a phone registered again does not
        // show two identical entries in the passkey picker.
        let name = credential_name(party, &pending.name, &today());
        let challenge = inner.unlock.issue_register(device, Instant::now());
        Ok(json!({ "publicKey": {
            "challenge": encode(&challenge),
            "rp": { "id": party.id, "name": "cmdn" },
            "user": { "id": encode(user_handle(device)), "name": name, "displayName": name },
            "pubKeyCredParams": [{ "type": "public-key", "alg": webauthn::ES256 }],
            "timeout": TIMEOUT_MS,
            "attestation": "none",
            "authenticatorSelection": {
                "userVerification": "required",
                "residentKey": "required",
                "requireResidentKey": true,
            },
            "excludeCredentials": [],
        }}))
    }

    /// Verifies the pending device's new passkey, makes it a registered
    /// device and burns its ticket.
    pub(super) fn register_passkey(
        &self,
        device: &str,
        party: &Party,
        request: &RegistrationRequest,
    ) -> Result<Unlocked, PasskeyError> {
        let now = Instant::now();
        let unlocked = {
            let mut inner = self.lock();
            let index = inner
                .pending
                .iter()
                .position(|pending| pending.id == device)
                .ok_or(PasskeyError::Ticket)?;
            let limited = inner.unlock.limited(device, now);
            let challenge = inner.unlock.take_register(device, now);
            if limited {
                return Err(PasskeyError::Limited);
            }
            let verified = match challenge {
                None => Err(PasskeyError::Challenge),
                Some(challenge) => verify_registration(party, &challenge, request)
                    .map_err(PasskeyError::Failed)
                    .and_then(|credential| {
                        let id = encode(&credential.id);
                        let taken = inner.config.devices.iter().any(|other| {
                            other
                                .passkey
                                .as_ref()
                                .is_some_and(|passkey| passkey.id == id)
                        });
                        if taken {
                            Err(PasskeyError::Failed(Failure::Credential))
                        } else {
                            Ok(credential)
                        }
                    }),
            };
            let credential = match verified {
                Ok(credential) => credential,
                Err(error) => {
                    // Only the ticket holder gets this far.
                    if matches!(error, PasskeyError::Failed(_)) {
                        inner.unlock.fail(device, now);
                    }
                    return Err(error);
                }
            };
            inner.unlock.forget(device);
            let pending = inner.pending.remove(index);
            inner.config.devices.push(Device {
                id: pending.id.clone(),
                name: pending.name.clone(),
                created: pending.created,
                last_seen: now_ms(),
                push_subscriptions: Vec::new(),
                passkey: Some(StoredPasskey {
                    id: encode(&credential.id),
                    public_key: encode(&credential.public_key),
                    sign_count: credential.sign_count,
                }),
            });
            let _ = self.save(&inner.config);
            Unlocked {
                session: inner.unlock.open(device, now),
                id: pending.id,
                name: pending.name,
            }
        };
        self.notify_status();
        self.announce(&unlocked.name);
        Ok(unlocked)
    }

    pub(super) fn login_options(&self, party: &Party) -> Value {
        let challenge = self.lock().unlock.issue_login(Instant::now());
        json!({ "publicKey": {
            "challenge": encode(&challenge),
            "rpId": party.id,
            "userVerification": "required",
            "timeout": TIMEOUT_MS,
        }})
    }

    /// Verifies a discoverable passkey login and returns a session for the
    /// device the credential belongs to.
    pub(super) fn login(
        &self,
        party: &Party,
        request: &LoginRequest,
    ) -> Result<Unlocked, PasskeyError> {
        self.sweep();
        let now = Instant::now();
        let unlocked = {
            let mut inner = self.lock();
            let (index, sign_count) = self.check_login(&mut inner, party, request, now)?;
            let entry = &mut inner.config.devices[index];
            if let Some(passkey) = &mut entry.passkey {
                passkey.sign_count = sign_count;
            }
            entry.last_seen = now_ms();
            let (id, name) = (entry.id.clone(), entry.name.clone());
            let _ = self.save(&inner.config);
            Unlocked {
                session: inner.unlock.open(&id, now),
                id,
                name,
            }
        };
        self.notify_status();
        Ok(unlocked)
    }

    /// Returns the index of the device that logged in, and its new counter.
    /// Only a bad signature or counter for a known credential counts as a
    /// failure, and only against that credential, so nobody without the
    /// credential id can lock its phone out.
    fn check_login(
        &self,
        inner: &mut super::Inner,
        party: &Party,
        request: &LoginRequest,
        now: Instant,
    ) -> Result<(usize, u32), PasskeyError> {
        let login = DecodedLogin::new(request).map_err(PasskeyError::Failed)?;
        // The challenge is spent by this attempt whatever happens next.
        let answered = webauthn::client_challenge(&login.client_data_json)
            .filter(|challenge| inner.unlock.take_login(challenge, now));
        let challenge = answered.ok_or(PasskeyError::Challenge)?;
        let mut found = None;
        for (index, device) in inner.config.devices.iter().enumerate() {
            let Some(passkey) = &device.passkey else {
                continue;
            };
            let stored = decode(&passkey.id).unwrap_or_default();
            if bool::from(stored.ct_eq(&login.raw_id)) && found.is_none() {
                found = Some(index);
            }
        }
        let index = found.ok_or(PasskeyError::UnknownCredential)?;
        let device = &inner.config.devices[index];
        let stored = device
            .passkey
            .as_ref()
            .ok_or(PasskeyError::UnknownCredential)?;
        let id = device.id.clone();
        if inner.unlock.limited(&id, now) {
            return Err(PasskeyError::Limited);
        }
        match verify_login(party, &challenge, device, stored, request, &login) {
            Ok(sign_count) => Ok((index, sign_count)),
            Err(failure) => {
                if matches!(failure, Failure::Signature | Failure::Counter) {
                    inner.unlock.fail(&id, now);
                }
                Err(PasskeyError::Failed(failure))
            }
        }
    }

    /// Checks the session of an API request and counts it as use.
    pub(super) fn unlocked(&self, session: Option<&str>) -> Option<String> {
        self.sweep();
        let device = self.lock().unlock.touch(session?, Instant::now())?;
        if !self.has_device(&device) {
            return None;
        }
        self.seen(&device);
        Some(device)
    }

    /// Admits a WebSocket. The session does not go idle while the connection
    /// is open, but still ends at its lifetime.
    pub(super) fn connect(self: &Arc<Self>, session: &str) -> Option<Connection> {
        self.sweep();
        let (device, ends, first) = {
            let mut inner = self.lock();
            let (device, ends) = inner.unlock.attach(session, Instant::now())?;
            if !inner.config.devices.iter().any(|known| known.id == device) {
                inner.unlock.detach(session, Instant::now());
                return None;
            }
            let count = inner.connections.entry(device.clone()).or_default();
            *count += 1;
            (device, ends, *count == 1)
        };
        self.seen(&device);
        if first {
            self.notify_status();
        }
        Some(Connection {
            remote: self.clone(),
            device,
            session: session.into(),
            ends: ends.into(),
        })
    }
}

/// An unlocked WebSocket. Dropping it releases its session.
pub struct Connection {
    remote: Arc<Remote>,
    pub device: String,
    session: String,
    /// When the session ends even if the phone stays active.
    pub ends: tokio::time::Instant,
}

impl Connection {
    /// The phone did something, which also counts as use of the device.
    /// Returns false when the session no longer exists.
    pub fn activity(&self) -> bool {
        let live = {
            let mut inner = self.remote.lock();
            inner
                .unlock
                .touch(&self.session, Instant::now())
                .is_some_and(|device| device == self.device)
                && inner
                    .config
                    .devices
                    .iter()
                    .any(|known| known.id == self.device)
        };
        if live {
            self.remote.seen(&self.device);
        }
        live
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let last = {
            let mut inner = self.remote.lock();
            inner.unlock.detach(&self.session, Instant::now());
            match inner.connections.get_mut(&self.device) {
                Some(count) if *count > 1 => {
                    *count -= 1;
                    false
                }
                Some(_) => {
                    inner.connections.remove(&self.device);
                    true
                }
                None => false,
            }
        };
        if last {
            self.remote.notify_status();
        }
    }
}
