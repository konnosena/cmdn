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

const MAX_ENDPOINT: usize = 2048;
/// The push services of Chrome, Safari, Firefox and Edge.
const PUSH_HOSTS: [&str; 2] = ["fcm.googleapis.com", "updates.push.services.mozilla.com"];
const PUSH_DOMAINS: [&str; 2] = [".push.apple.com", ".notify.windows.com"];

#[derive(Debug, PartialEq, Eq)]
pub enum Rejected {
    Malformed,
    /// The endpoint is not a known browser push service.
    Service,
}

fn push_service(endpoint: &str) -> bool {
    let Ok(url) = url::Url::parse(endpoint) else {
        return false;
    };
    let Some(url::Host::Domain(host)) = url.host() else {
        return false;
    };
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && (PUSH_HOSTS.contains(&host) || PUSH_DOMAINS.iter().any(|domain| host.ends_with(domain)))
}

fn key_of_length(value: &Value, length: usize) -> Option<String> {
    let text = value.as_str()?.trim_end_matches('=');
    let bytes = Base64UrlUnpadded::decode_vec(text).ok()?;
    (bytes.len() == length).then(|| text.to_string())
}

/// Keeps only what a push needs from a browser's PushSubscription JSON:
/// the endpoint and the keys, checked.
pub fn sanitize(value: &Value) -> Result<Value, Rejected> {
    let endpoint = value
        .get("endpoint")
        .and_then(Value::as_str)
        .filter(|endpoint| endpoint.len() <= MAX_ENDPOINT)
        .ok_or(Rejected::Malformed)?;
    let keys = value.get("keys").ok_or(Rejected::Malformed)?;
    let p256dh = keys
        .get("p256dh")
        .and_then(|key| key_of_length(key, 65))
        .ok_or(Rejected::Malformed)?;
    let auth = keys
        .get("auth")
        .and_then(|key| key_of_length(key, 16))
        .ok_or(Rejected::Malformed)?;
    if !push_service(endpoint) {
        return Err(Rejected::Service);
    }
    Ok(json!({ "endpoint": endpoint, "keys": { "p256dh": p256dh, "auth": auth } }))
}

fn subscription(value: &Value) -> Option<WebPushBuilder> {
    serde_json::from_value(sanitize(value).ok()?).ok()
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
            "endpoint": "https://fcm.googleapis.com/fcm/send/abc",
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

    fn keys() -> Value {
        let secret = SecretKey::from_slice(&[7; 32]).unwrap();
        json!({
            "p256dh": Base64UrlUnpadded::encode_string(
                secret.public_key().to_encoded_point(false).as_bytes()
            ),
            "auth": Base64UrlUnpadded::encode_string(&[3; 16]),
        })
    }

    #[test]
    fn only_browser_push_services_are_accepted() {
        let with = |endpoint: &str| sanitize(&json!({ "endpoint": endpoint, "keys": keys() }));
        for endpoint in [
            "https://fcm.googleapis.com/fcm/send/abc",
            "https://web.push.apple.com/QGx",
            "https://api.push.apple.com/x",
            "https://updates.push.services.mozilla.com/wpush/v2/gAAA",
            "https://wns2-par02p.notify.windows.com/w/?token=BQY",
            "https://FCM.googleapis.com/fcm/send/abc",
        ] {
            assert!(with(endpoint).is_ok(), "{endpoint}");
        }
        for endpoint in [
            "http://fcm.googleapis.com/fcm/send/abc",
            "https://fcm.googleapis.com.evil.example/x",
            "https://evil.example/fcm.googleapis.com",
            "https://fcm.googleapis.com@evil.example/x",
            "https://user@fcm.googleapis.com/x",
            "https://fcm.googleapis.com:444/x",
            "https://push.apple.com/x",
            "https://evilnotify.windows.com/x",
            "https://127.0.0.1/x",
            "https://localhost/x",
            "not a url",
        ] {
            assert_eq!(with(endpoint), Err(Rejected::Service), "{endpoint}");
        }
    }

    #[test]
    fn subscriptions_keep_only_checked_keys() {
        let endpoint = "https://fcm.googleapis.com/fcm/send/abc";
        let clean = sanitize(&json!({
            "endpoint": endpoint,
            "expirationTime": null,
            "keys": keys(),
            "extra": "x".repeat(100),
        }))
        .unwrap();
        assert_eq!(clean, json!({ "endpoint": endpoint, "keys": keys() }));
        let mut short = keys();
        short["auth"] = Base64UrlUnpadded::encode_string(&[3; 15]).into();
        let mut long = keys();
        long["p256dh"] = Base64UrlUnpadded::encode_string(&[4; 66]).into();
        for keys in [short, long, json!({}), json!({ "p256dh": 1, "auth": [] })] {
            assert_eq!(
                sanitize(&json!({ "endpoint": endpoint, "keys": keys })),
                Err(Rejected::Malformed)
            );
        }
        let huge = format!("{endpoint}/{}", "a".repeat(MAX_ENDPOINT));
        assert_eq!(
            sanitize(&json!({ "endpoint": huge, "keys": keys() })),
            Err(Rejected::Malformed)
        );
        assert_eq!(
            sanitize(&json!({ "endpoint": endpoint })),
            Err(Rejected::Malformed)
        );
        // A stored subscription to anything else is never sent to.
        let stored = json!({ "endpoint": "https://push.example.com/x", "keys": keys() });
        assert!(matches!(
            encrypt(&Vapid::generate(), &stored, b"x"),
            Err(Failure::Gone)
        ));
    }
}
