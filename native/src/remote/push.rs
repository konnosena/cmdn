//! Web Push (RFC 8291 encryption, RFC 8292 VAPID) through web-push-native.

use std::time::Duration;

use axum::http::{HeaderValue, header};
use base64ct::{Base64UrlUnpadded, Encoding};
use serde_json::{Value, json};
use ureq::{
    Agent,
    tls::{RootCerts, TlsConfig, TlsProvider},
};
use web_push_native::{
    WebPushBuilder,
    jwt_simple::algorithms::{ECDSAP256PublicKeyLike, ES256KeyPair},
};
use windows_sys::Win32::{
    System::SystemInformation::GetTickCount,
    UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
};

const TTL: Duration = Duration::from_secs(60 * 60);
// Push services ask for a contact; this names the project, not the user.
const CONTACT: &str = "https://github.com/konnosena/cmdn";

pub struct Vapid(ES256KeyPair);

impl Vapid {
    pub fn generate() -> Self {
        Self(ES256KeyPair::generate())
    }

    pub fn from_saved(saved: &str) -> Option<Self> {
        let bytes = Base64UrlUnpadded::decode_vec(saved).ok()?;
        ES256KeyPair::from_bytes(&bytes).ok().map(Self)
    }

    pub fn to_saved(&self) -> String {
        Base64UrlUnpadded::encode_string(&self.0.to_bytes())
    }

    /// The application server key a browser subscribes with.
    pub fn public_key(&self) -> String {
        let key = self.0.public_key();
        Base64UrlUnpadded::encode_string(&key.public_key().to_bytes_uncompressed())
    }
}

/// Reads the parts of a browser's PushSubscription JSON that a push needs.
pub fn subscription(value: &Value) -> Option<WebPushBuilder> {
    let endpoint = value.get("endpoint")?.as_str()?;
    if !endpoint.starts_with("https://") {
        return None;
    }
    let keys = value.get("keys")?;
    serde_json::from_value(json!({
        "endpoint": endpoint,
        "keys": { "p256dh": keys.get("p256dh")?, "auth": keys.get("auth")? },
    }))
    .ok()
}

#[derive(Debug)]
pub enum Failure {
    /// The subscription no longer exists and should be forgotten.
    Gone,
    Other(String),
}

fn agent() -> Agent {
    Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .https_only(true)
        .http_status_as_error(false)
        .user_agent("cmdn")
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into()
}

pub fn encrypt(
    vapid: &Vapid,
    subscription: &Value,
    payload: &[u8],
) -> Result<axum::http::Request<Vec<u8>>, Failure> {
    let builder = self::subscription(subscription).ok_or(Failure::Gone)?;
    let mut request = builder
        .with_valid_duration(TTL)
        .with_vapid(&vapid.0, CONTACT)
        .build(payload.to_vec())
        .map_err(|error| Failure::Other(error.to_string()))?;
    let headers = request.headers_mut();
    headers.insert("urgency", HeaderValue::from_static("high"));
    headers.remove(header::CONTENT_LENGTH);
    Ok(request)
}

pub fn send(vapid: &Vapid, subscription: &Value, payload: &[u8]) -> Result<(), Failure> {
    let request = encrypt(vapid, subscription, payload)?;
    let response = agent()
        .run(request)
        .map_err(|error| Failure::Other(error.to_string()))?;
    match response.status().as_u16() {
        200..=299 => Ok(()),
        404 | 410 => Err(Failure::Gone),
        status => Err(Failure::Other(format!("HTTP {status}"))),
    }
}

/// Time since the last keyboard or mouse input on this PC.
pub fn idle_time() -> Duration {
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    if unsafe { GetLastInputInfo(&mut info) } == 0 {
        return Duration::MAX;
    }
    let now = unsafe { GetTickCount() };
    Duration::from_millis(u64::from(now.wrapping_sub(info.dwTime)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use web_push_native::{
        Auth, decrypt,
        p256::{SecretKey, elliptic_curve::sec1::ToEncodedPoint},
    };

    #[test]
    fn payload_decrypts_with_the_subscription_keys() {
        let vapid = Vapid::from_saved(&Vapid::generate().to_saved()).unwrap();
        assert_eq!(
            Base64UrlUnpadded::decode_vec(&vapid.public_key())
                .unwrap()
                .len(),
            65
        );
        let secret = SecretKey::from_slice(&[7; 32]).unwrap();
        let auth = [3u8; 16];
        let subscription = json!({
            "endpoint": "https://push.example.com/send/abc",
            "expirationTime": null,
            "keys": {
                "p256dh": Base64UrlUnpadded::encode_string(
                    secret.public_key().to_encoded_point(false).as_bytes()
                ),
                "auth": Base64UrlUnpadded::encode_string(&auth),
            },
        });
        let request = encrypt(&vapid, &subscription, b"{\"title\":\"t\"}").unwrap();
        assert_eq!(request.headers()["urgency"], "high");
        assert_eq!(request.headers()["ttl"], "3600");
        assert_eq!(request.headers()["content-encoding"], "aes128gcm");
        let authorization = request.headers()["authorization"].to_str().unwrap();
        assert!(authorization.starts_with("vapid t="));
        assert!(authorization.ends_with(&format!("k={}", vapid.public_key())));
        let plain = decrypt(request.into_body(), &secret, Auth::from_slice(&auth)).unwrap();
        assert_eq!(plain, b"{\"title\":\"t\"}");
    }

    #[test]
    fn rejects_unusable_subscriptions() {
        assert!(subscription(&json!({"endpoint": "http://example.com", "keys": {}})).is_none());
        assert!(subscription(&json!({"endpoint": "https://example.com"})).is_none());
    }
}
