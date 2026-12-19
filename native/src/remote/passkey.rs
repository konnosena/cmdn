//! Passkey registration and login, and the sessions they unlock.

use std::{sync::Arc, time::Instant};

use base64ct::{Base64UrlUnpadded, Encoding};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Remote, StoredPasskey, now_ms,
    unlock::{Ceremony, SESSION_IDLE},
    webauthn::{self, Assertion, Credential, Failure, Party, Response},
};

const TIMEOUT_MS: u64 = 120_000;

#[derive(Debug, PartialEq, Eq)]
pub enum PasskeyError {
    /// The device is gone (revoked or expired).
    Unpaired,
    /// Registering, but the device already has a passkey.
    Exists,
    /// Logging in, but the device has no passkey yet.
    Missing,
    /// Too many failed checks recently.
    Limited,
    /// No unused, unexpired challenge for this ceremony.
    Challenge,
    Failed(Failure),
}

/// Why a request that needs an unlocked phone was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum Denied {
    /// The token is wrong, revoked or expired: pair again.
    Token,
    /// The session is missing or expired, or there is no passkey: unlock again.
    Session,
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

fn verify_login(
    party: &Party,
    challenge: &[u8],
    device: &str,
    stored: &StoredPasskey,
    request: &LoginRequest,
) -> Result<u32, Failure> {
    let credential = Credential {
        id: decode(&stored.id)?,
        public_key: decode(&stored.public_key)?,
        sign_count: stored.sign_count,
    };
    let raw_id = decode(&request.raw_id)?;
    let client_data_json = decode(&request.response.client_data_json)?;
    let authenticator_data = decode(&request.response.authenticator_data)?;
    let signature = decode(&request.response.signature)?;
    let presented_user = request
        .response
        .user_handle
        .as_deref()
        .map(decode)
        .transpose()?;
    webauthn::verify_assertion(
        party,
        challenge,
        &credential,
        user_handle(device),
        &Assertion {
            response: Response {
                id: &request.id,
                raw_id: &raw_id,
                kind: &request.r#type,
                client_data_json: &client_data_json,
            },
            authenticator_data: &authenticator_data,
            signature: &signature,
            user_handle: presented_user.as_deref(),
        },
    )
}

/// What a successful ceremony returns to the phone.
pub fn unlocked(session: String) -> Value {
    json!({ "session": session, "idleMs": SESSION_IDLE.as_millis() as u64 })
}

impl Remote {
    pub(super) fn register_options(
        &self,
        device: &str,
        party: &Party,
    ) -> Result<Value, PasskeyError> {
        let mut inner = self.lock();
        let entry = inner
            .config
            .devices
            .iter()
            .find(|candidate| candidate.id == device)
            .ok_or(PasskeyError::Unpaired)?;
        if entry.passkey.is_some() {
            return Err(PasskeyError::Exists);
        }
        let name = entry.name.clone();
        let challenge = inner
            .unlock
            .issue(device, Ceremony::Register, Instant::now());
        Ok(json!({ "publicKey": {
            "challenge": encode(&challenge),
            "rp": { "id": party.id, "name": "cmdn" },
            "user": { "id": encode(user_handle(device)), "name": name, "displayName": name },
            "pubKeyCredParams": [{ "type": "public-key", "alg": webauthn::ES256 }],
            "timeout": TIMEOUT_MS,
            "attestation": "none",
            "authenticatorSelection": {
                "userVerification": "required",
                "residentKey": "discouraged",
                "requireResidentKey": false,
            },
            "excludeCredentials": [],
        }}))
    }

    /// Verifies a new passkey, stores it and returns a session.
    pub(super) fn register_passkey(
        &self,
        device: &str,
        party: &Party,
        request: &RegistrationRequest,
    ) -> Result<String, PasskeyError> {
        let now = Instant::now();
        let session = {
            let mut inner = self.lock();
            let index = inner
                .config
                .devices
                .iter()
                .position(|candidate| candidate.id == device)
                .ok_or(PasskeyError::Unpaired)?;
            // Checked again here so that a stolen token cannot replace the
            // passkey with an options call made before it existed.
            if inner.config.devices[index].passkey.is_some() {
                inner.unlock.take(device, Ceremony::Register, now);
                return Err(PasskeyError::Exists);
            }
            let limited = inner.unlock.limited(device, now);
            let challenge = inner.unlock.take(device, Ceremony::Register, now);
            if limited {
                return Err(PasskeyError::Limited);
            }
            let verified = match challenge {
                None => Err(PasskeyError::Challenge),
                Some(challenge) => verify_registration(party, &challenge, request)
                    .map_err(PasskeyError::Failed)
                    .and_then(|credential| {
                        let taken = inner.config.devices.iter().any(|other| {
                            other
                                .passkey
                                .as_ref()
                                .is_some_and(|passkey| passkey.id == encode(&credential.id))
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
                    inner.unlock.fail(device, now);
                    return Err(error);
                }
            };
            let entry = &mut inner.config.devices[index];
            entry.passkey = Some(StoredPasskey {
                id: encode(&credential.id),
                public_key: encode(&credential.public_key),
                sign_count: credential.sign_count,
            });
            entry.last_seen = now_ms();
            let _ = self.save(&inner.config);
            inner.unlock.open(device, now)
        };
        self.notify_status();
        Ok(session)
    }

    pub(super) fn login_options(&self, device: &str, party: &Party) -> Result<Value, PasskeyError> {
        let mut inner = self.lock();
        let entry = inner
            .config
            .devices
            .iter()
            .find(|candidate| candidate.id == device)
            .ok_or(PasskeyError::Unpaired)?;
        let id = entry
            .passkey
            .as_ref()
            .ok_or(PasskeyError::Missing)?
            .id
            .clone();
        let challenge = inner.unlock.issue(device, Ceremony::Login, Instant::now());
        Ok(json!({ "publicKey": {
            "challenge": encode(&challenge),
            "rpId": party.id,
            "allowCredentials": [{ "type": "public-key", "id": id }],
            "userVerification": "required",
            "timeout": TIMEOUT_MS,
        }}))
    }

    /// Verifies a passkey login and returns a session.
    pub(super) fn login(
        &self,
        device: &str,
        party: &Party,
        request: &LoginRequest,
    ) -> Result<String, PasskeyError> {
        let now = Instant::now();
        let session = {
            let mut inner = self.lock();
            let index = inner
                .config
                .devices
                .iter()
                .position(|candidate| candidate.id == device)
                .ok_or(PasskeyError::Unpaired)?;
            let Some(stored) = inner.config.devices[index].passkey.clone() else {
                inner.unlock.take(device, Ceremony::Login, now);
                return Err(PasskeyError::Missing);
            };
            let limited = inner.unlock.limited(device, now);
            let challenge = inner.unlock.take(device, Ceremony::Login, now);
            if limited {
                return Err(PasskeyError::Limited);
            }
            let verified = match challenge {
                None => Err(PasskeyError::Challenge),
                Some(challenge) => verify_login(party, &challenge, device, &stored, request)
                    .map_err(PasskeyError::Failed),
            };
            let sign_count = match verified {
                Ok(sign_count) => sign_count,
                Err(error) => {
                    inner.unlock.fail(device, now);
                    return Err(error);
                }
            };
            let entry = &mut inner.config.devices[index];
            if let Some(passkey) = &mut entry.passkey {
                passkey.sign_count = sign_count;
            }
            entry.last_seen = now_ms();
            let _ = self.save(&inner.config);
            inner.unlock.open(device, now)
        };
        self.notify_status();
        Ok(session)
    }

    fn has_passkey(&self, device: &str) -> bool {
        self.lock()
            .config
            .devices
            .iter()
            .any(|candidate| candidate.id == device && candidate.passkey.is_some())
    }

    /// Checks the token and session of an API request and counts it as use.
    pub(super) fn unlocked(&self, token: &str, session: Option<&str>) -> Result<String, Denied> {
        let device = self.token_device(token).ok_or(Denied::Token)?;
        let session = session.ok_or(Denied::Session)?;
        if !self.has_passkey(&device) || !self.lock().unlock.touch(session, &device, Instant::now())
        {
            return Err(Denied::Session);
        }
        self.seen(&device);
        Ok(device)
    }

    /// Admits a WebSocket. The session stays alive while the connection does.
    pub(super) fn connect(
        self: &Arc<Self>,
        token: &str,
        session: &str,
    ) -> Result<Connection, Denied> {
        let device = self.token_device(token).ok_or(Denied::Token)?;
        if !self.has_passkey(&device) {
            return Err(Denied::Session);
        }
        let first = {
            let mut inner = self.lock();
            if !inner.unlock.attach(session, &device, Instant::now()) {
                return Err(Denied::Session);
            }
            let count = inner.connections.entry(device.clone()).or_default();
            *count += 1;
            *count == 1
        };
        self.seen(&device);
        if first {
            self.notify_status();
        }
        Ok(Connection {
            remote: self.clone(),
            device,
            session: session.into(),
        })
    }
}

/// An unlocked WebSocket. Dropping it releases its session.
pub struct Connection {
    remote: Arc<Remote>,
    pub device: String,
    session: String,
}

impl Connection {
    /// The phone did something, which also counts as use of the device.
    pub fn activity(&self) {
        self.remote
            .lock()
            .unlock
            .touch(&self.session, &self.device, Instant::now());
        self.remote.seen(&self.device);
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
