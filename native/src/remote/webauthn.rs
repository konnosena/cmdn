//! WebAuthn relying-party checks for ES256 passkeys, following WebAuthn
//! Level 2 §7.1 (registration) and §7.2 (authentication). The phone is asked
//! for attestation "none" and attestation is never used for trust, so an
//! attestation statement is not verified.

use base64ct::{Base64UrlUnpadded, Encoding};
use ciborium::Value;
use p256::ecdsa::{Signature, VerifyingKey, signature::Verifier};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// COSE algorithm identifier of ECDSA with P-256 and SHA-256.
pub const ES256: i64 = -7;
const MAX_CREDENTIAL_ID: usize = 1023;

const FLAG_UP: u8 = 0x01;
const FLAG_UV: u8 = 0x04;
const FLAG_BE: u8 = 0x08;
const FLAG_BS: u8 = 0x10;
const FLAG_AT: u8 = 0x40;
const FLAG_ED: u8 = 0x80;

/// This relying party: the RP ID and the one origin it accepts.
pub struct Party<'a> {
    pub id: &'a str,
    pub origin: &'a str,
}

/// A registered passkey.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credential {
    pub id: Vec<u8>,
    /// Uncompressed SEC1 point.
    pub public_key: Vec<u8>,
    pub sign_count: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Malformed,
    Type,
    Challenge,
    Origin,
    RpId,
    UserPresence,
    UserVerification,
    Algorithm,
    Credential,
    Signature,
    Counter,
}

/// The browser's `PublicKeyCredential` fields that every ceremony shares,
/// already decoded from base64url.
pub struct Response<'a> {
    pub id: &'a str,
    pub raw_id: &'a [u8],
    pub kind: &'a str,
    pub client_data_json: &'a [u8],
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClientData {
    r#type: String,
    challenge: String,
    origin: String,
    #[serde(default)]
    cross_origin: Option<bool>,
    #[serde(default)]
    top_origin: Option<String>,
    #[serde(default)]
    token_binding: Option<TokenBinding>,
}

#[derive(Deserialize)]
struct TokenBinding {
    status: String,
}

fn same(a: &[u8], b: &[u8]) -> bool {
    bool::from(a.ct_eq(b))
}

/// Checks the credential's own fields and the client data (§7.1 steps 5-10,
/// §7.2 steps 10-14).
fn check_client(
    party: &Party,
    response: &Response,
    expected_type: &str,
    challenge: &[u8],
) -> Result<(), Failure> {
    if response.kind != "public-key"
        || response.id != Base64UrlUnpadded::encode_string(response.raw_id)
    {
        return Err(Failure::Credential);
    }
    let data: ClientData =
        serde_json::from_slice(response.client_data_json).map_err(|_| Failure::Malformed)?;
    if data.r#type != expected_type {
        return Err(Failure::Type);
    }
    let presented =
        Base64UrlUnpadded::decode_vec(&data.challenge).map_err(|_| Failure::Challenge)?;
    if !same(&presented, challenge) {
        return Err(Failure::Challenge);
    }
    if data.origin != party.origin || data.cross_origin == Some(true) || data.top_origin.is_some() {
        return Err(Failure::Origin);
    }
    if data
        .token_binding
        .is_some_and(|binding| binding.status == "present")
    {
        return Err(Failure::Malformed);
    }
    Ok(())
}

/// The challenge a login response claims to answer, to look up which
/// outstanding challenge to verify it against. Nothing is checked here.
pub fn client_challenge(client_data_json: &[u8]) -> Option<Vec<u8>> {
    #[derive(Deserialize)]
    struct Claimed {
        challenge: String,
    }
    let claimed: Claimed = serde_json::from_slice(client_data_json).ok()?;
    Base64UrlUnpadded::decode_vec(&claimed.challenge).ok()
}

struct AuthData<'a> {
    rp_id_hash: &'a [u8],
    flags: u8,
    sign_count: u32,
    attested: Option<(&'a [u8], Vec<u8>)>,
}

fn take<'a>(data: &mut &'a [u8], count: usize) -> Result<&'a [u8], Failure> {
    if data.len() < count {
        return Err(Failure::Malformed);
    }
    let (head, rest) = data.split_at(count);
    *data = rest;
    Ok(head)
}

/// Reads one CBOR item and advances `data` past it.
fn read_cbor(data: &mut &[u8]) -> Result<Value, Failure> {
    ciborium::from_reader(&mut *data).map_err(|_| Failure::Malformed)
}

fn integer(value: &Value) -> Option<i128> {
    value.as_integer().map(i128::from)
}

/// Reads an EC2 P-256 COSE key for ES256 and returns its uncompressed point.
fn cose_key(value: &Value) -> Result<Vec<u8>, Failure> {
    let entries = value.as_map().ok_or(Failure::Malformed)?;
    let mut seen = Vec::new();
    let (mut kty, mut alg, mut crv, mut x, mut y) = (None, None, None, None, None);
    for (label, value) in entries {
        let label = integer(label).ok_or(Failure::Malformed)?;
        if seen.contains(&label) {
            return Err(Failure::Malformed);
        }
        seen.push(label);
        match label {
            1 => kty = integer(value),
            3 => alg = integer(value),
            -1 => crv = integer(value),
            -2 => x = value.as_bytes(),
            -3 => y = value.as_bytes(),
            // A private key has no place here.
            -4 => return Err(Failure::Malformed),
            _ => {}
        }
    }
    if alg != Some(ES256.into()) || kty != Some(2) || crv != Some(1) {
        return Err(Failure::Algorithm);
    }
    let (Some(x), Some(y)) = (x, y) else {
        return Err(Failure::Malformed);
    };
    if x.len() != 32 || y.len() != 32 {
        return Err(Failure::Malformed);
    }
    let point = [&[0x04][..], x.as_slice(), y.as_slice()].concat();
    // Rejects points that are not on the curve.
    VerifyingKey::from_sec1_bytes(&point).map_err(|_| Failure::Malformed)?;
    Ok(point)
}

fn parse_auth_data(mut data: &[u8]) -> Result<AuthData<'_>, Failure> {
    let rp_id_hash = take(&mut data, 32)?;
    let flags = take(&mut data, 1)?[0];
    let count = take(&mut data, 4)?;
    let sign_count = u32::from_be_bytes([count[0], count[1], count[2], count[3]]);
    let attested = if flags & FLAG_AT != 0 {
        take(&mut data, 16)?;
        let length = take(&mut data, 2)?;
        let length = usize::from(u16::from_be_bytes([length[0], length[1]]));
        if length == 0 || length > MAX_CREDENTIAL_ID {
            return Err(Failure::Malformed);
        }
        let id = take(&mut data, length)?;
        let key = cose_key(&read_cbor(&mut data)?)?;
        Some((id, key))
    } else {
        None
    };
    if flags & FLAG_ED != 0 && !read_cbor(&mut data)?.is_map() {
        return Err(Failure::Malformed);
    }
    if !data.is_empty() {
        return Err(Failure::Malformed);
    }
    Ok(AuthData {
        rp_id_hash,
        flags,
        sign_count,
        attested,
    })
}

/// The checks on authenticator data that both ceremonies share.
fn check_auth_data(party: &Party, data: &AuthData) -> Result<(), Failure> {
    if !same(data.rp_id_hash, &Sha256::digest(party.id.as_bytes())) {
        return Err(Failure::RpId);
    }
    if data.flags & FLAG_UP == 0 {
        return Err(Failure::UserPresence);
    }
    if data.flags & FLAG_UV == 0 {
        return Err(Failure::UserVerification);
    }
    if data.flags & FLAG_BS != 0 && data.flags & FLAG_BE == 0 {
        return Err(Failure::Malformed);
    }
    Ok(())
}

/// Verifies a `navigator.credentials.create()` result and returns the new
/// credential (§7.1).
pub fn verify_registration(
    party: &Party,
    challenge: &[u8],
    response: &Response,
    attestation_object: &[u8],
) -> Result<Credential, Failure> {
    check_client(party, response, "webauthn.create", challenge)?;

    let mut rest = attestation_object;
    let object = read_cbor(&mut rest)?;
    if !rest.is_empty() {
        return Err(Failure::Malformed);
    }
    let entries = object.as_map().ok_or(Failure::Malformed)?;
    let (mut format, mut statement, mut auth_data) = (None, None, None);
    for (key, value) in entries {
        let slot = match key.as_text() {
            Some("fmt") => &mut format,
            Some("attStmt") => &mut statement,
            Some("authData") => &mut auth_data,
            _ => continue,
        };
        if slot.replace(value).is_some() {
            return Err(Failure::Malformed);
        }
    }
    let format = format.and_then(Value::as_text).ok_or(Failure::Malformed)?;
    let statement = statement
        .and_then(Value::as_map)
        .ok_or(Failure::Malformed)?;
    let auth_data = auth_data
        .and_then(Value::as_bytes)
        .ok_or(Failure::Malformed)?;
    if format == "none" && !statement.is_empty() {
        return Err(Failure::Malformed);
    }

    let data = parse_auth_data(auth_data)?;
    check_auth_data(party, &data)?;
    let (id, public_key) = data.attested.ok_or(Failure::Malformed)?;
    if !same(id, response.raw_id) {
        return Err(Failure::Credential);
    }
    Ok(Credential {
        id: id.to_vec(),
        public_key,
        sign_count: data.sign_count,
    })
}

/// A `navigator.credentials.get()` result, decoded from base64url.
pub struct Assertion<'a> {
    pub response: Response<'a>,
    pub authenticator_data: &'a [u8],
    pub signature: &'a [u8],
    pub user_handle: Option<&'a [u8]>,
}

/// Verifies an assertion against the stored credential of the user
/// `user_handle` and returns the new signature counter (§7.2).
pub fn verify_assertion(
    party: &Party,
    challenge: &[u8],
    credential: &Credential,
    user_handle: &[u8],
    assertion: &Assertion,
) -> Result<u32, Failure> {
    let response = &assertion.response;
    if !same(response.raw_id, &credential.id) {
        return Err(Failure::Credential);
    }
    if assertion
        .user_handle
        .is_some_and(|user| !user.is_empty() && !same(user, user_handle))
    {
        return Err(Failure::Credential);
    }
    check_client(party, response, "webauthn.get", challenge)?;
    let data = parse_auth_data(assertion.authenticator_data)?;
    if data.attested.is_some() {
        return Err(Failure::Malformed);
    }
    check_auth_data(party, &data)?;
    verify_signature(
        &credential.public_key,
        assertion.authenticator_data,
        response.client_data_json,
        assertion.signature,
    )?;
    let (stored, new) = (credential.sign_count, data.sign_count);
    if (stored != 0 || new != 0) && new <= stored {
        return Err(Failure::Counter);
    }
    Ok(new)
}

/// Checks an ASN.1 DER ECDSA signature over authenticatorData followed by
/// the SHA-256 hash of clientDataJSON.
fn verify_signature(
    public_key: &[u8],
    authenticator_data: &[u8],
    client_data_json: &[u8],
    signature: &[u8],
) -> Result<(), Failure> {
    let key = VerifyingKey::from_sec1_bytes(public_key).map_err(|_| Failure::Signature)?;
    let signature = Signature::from_der(signature).map_err(|_| Failure::Signature)?;
    let message = [
        authenticator_data,
        Sha256::digest(client_data_json).as_slice(),
    ]
    .concat();
    key.verify(&message, &signature)
        .map_err(|_| Failure::Signature)
}

/// A software authenticator that builds what a browser would send.
#[cfg(test)]
pub mod authenticator {
    use super::*;
    use p256::ecdsa::{SigningKey, signature::Signer};
    use serde_json::json;

    pub const UP: u8 = FLAG_UP;
    pub const UV: u8 = FLAG_UV;
    pub const AT: u8 = FLAG_AT;
    pub const ED: u8 = FLAG_ED;

    pub struct Authenticator {
        pub key: SigningKey,
        pub id: Vec<u8>,
        pub count: u32,
    }

    pub fn client_data(kind: &str, challenge: &[u8], origin: &str) -> Vec<u8> {
        json!({
            "type": kind,
            "challenge": Base64UrlUnpadded::encode_string(challenge),
            "origin": origin,
            "crossOrigin": false,
        })
        .to_string()
        .into_bytes()
    }

    pub fn cbor(value: &Value) -> Vec<u8> {
        let mut bytes = Vec::new();
        ciborium::into_writer(value, &mut bytes).unwrap();
        bytes
    }

    impl Authenticator {
        pub fn new() -> Self {
            Self {
                key: SigningKey::from_slice(&crate::remote::auth::random_bytes::<32>()).unwrap(),
                id: crate::remote::auth::random_bytes::<16>().to_vec(),
                count: 0,
            }
        }

        pub fn cose_key(&self) -> Value {
            let point = self.key.verifying_key().to_encoded_point(false);
            Value::Map(vec![
                (1.into(), 2.into()),
                (3.into(), ES256.into()),
                ((-1).into(), 1.into()),
                ((-2).into(), Value::Bytes(point.x().unwrap().to_vec())),
                ((-3).into(), Value::Bytes(point.y().unwrap().to_vec())),
            ])
        }

        pub fn auth_data(&self, rp_id: &str, flags: u8, attested: bool) -> Vec<u8> {
            let mut data = Sha256::digest(rp_id.as_bytes()).to_vec();
            data.push(flags | if attested { FLAG_AT } else { 0 });
            data.extend(self.count.to_be_bytes());
            if attested {
                data.extend([0; 16]);
                data.extend((self.id.len() as u16).to_be_bytes());
                data.extend(&self.id);
                data.extend(cbor(&self.cose_key()));
            }
            data
        }

        pub fn attestation_object(&self, auth_data: Vec<u8>) -> Vec<u8> {
            cbor(&Value::Map(vec![
                ("fmt".into(), "none".into()),
                ("attStmt".into(), Value::Map(vec![])),
                ("authData".into(), Value::Bytes(auth_data)),
            ]))
        }

        /// clientDataJSON and attestationObject for a registration.
        pub fn create(&self, rp_id: &str, origin: &str, challenge: &[u8]) -> (Vec<u8>, Vec<u8>) {
            (
                client_data("webauthn.create", challenge, origin),
                self.attestation_object(self.auth_data(rp_id, FLAG_UP | FLAG_UV, true)),
            )
        }

        pub fn sign(&self, auth_data: &[u8], client_data_json: &[u8]) -> Vec<u8> {
            let message = [auth_data, Sha256::digest(client_data_json).as_slice()].concat();
            let signature: Signature = self.key.sign(&message);
            signature.to_der().as_bytes().to_vec()
        }

        /// clientDataJSON, authenticatorData and signature for a login.
        pub fn get(
            &mut self,
            rp_id: &str,
            origin: &str,
            challenge: &[u8],
        ) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
            self.count = self.count.wrapping_add(1);
            let client = client_data("webauthn.get", challenge, origin);
            let data = self.auth_data(rp_id, FLAG_UP | FLAG_UV, false);
            let signature = self.sign(&data, &client);
            (client, data, signature)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{authenticator::*, *};

    const RP_ID: &str = "pc.tailnet.ts.net";
    const ORIGIN: &str = "https://pc.tailnet.ts.net:8443";
    const PARTY: Party = Party {
        id: RP_ID,
        origin: ORIGIN,
    };
    const USER: &[u8] = b"device-1";

    fn response<'a>(raw_id: &'a [u8], id: &'a str, client_data_json: &'a [u8]) -> Response<'a> {
        Response {
            id,
            raw_id,
            kind: "public-key",
            client_data_json,
        }
    }

    fn register(
        authenticator: &Authenticator,
        challenge: &[u8],
        client: &[u8],
        object: &[u8],
    ) -> Result<Credential, Failure> {
        let id = Base64UrlUnpadded::encode_string(&authenticator.id);
        verify_registration(
            &PARTY,
            challenge,
            &response(&authenticator.id, &id, client),
            object,
        )
    }

    fn login(
        authenticator: &Authenticator,
        credential: &Credential,
        challenge: &[u8],
        (client, data, signature): &(Vec<u8>, Vec<u8>, Vec<u8>),
    ) -> Result<u32, Failure> {
        let id = Base64UrlUnpadded::encode_string(&authenticator.id);
        verify_assertion(
            &PARTY,
            challenge,
            credential,
            USER,
            &Assertion {
                response: response(&authenticator.id, &id, client),
                authenticator_data: data,
                signature,
                user_handle: Some(USER),
            },
        )
    }

    fn registered() -> (Authenticator, Credential) {
        let authenticator = Authenticator::new();
        let challenge = [9; 32];
        let (client, object) = authenticator.create(RP_ID, ORIGIN, &challenge);
        let credential = register(&authenticator, &challenge, &client, &object).unwrap();
        (authenticator, credential)
    }

    #[test]
    fn registers_and_logs_in() {
        let (mut authenticator, credential) = registered();
        assert_eq!(credential.id, authenticator.id);
        assert_eq!(credential.public_key.len(), 65);
        assert_eq!(credential.sign_count, 0);
        let challenge = [5; 32];
        let signed = authenticator.get(RP_ID, ORIGIN, &challenge);
        assert_eq!(
            login(&authenticator, &credential, &challenge, &signed),
            Ok(1)
        );
    }

    #[test]
    fn registration_rejects_wrong_ceremony_data() {
        let authenticator = Authenticator::new();
        let challenge = [9; 32];
        let (client, object) = authenticator.create(RP_ID, ORIGIN, &challenge);
        let check =
            |client: &[u8], object: &[u8]| register(&authenticator, &challenge, client, object);
        assert!(check(&client, &object).is_ok());

        assert_eq!(
            register(&authenticator, &[8; 32], &client, &object),
            Err(Failure::Challenge)
        );
        let wrong_type = client_data("webauthn.get", &challenge, ORIGIN);
        assert_eq!(check(&wrong_type, &object), Err(Failure::Type));
        for origin in [
            "https://pc.tailnet.ts.net",
            "https://pc.tailnet.ts.net:8444",
            "http://pc.tailnet.ts.net:8443",
            "https://evil.example:8443",
            "https://sub.pc.tailnet.ts.net:8443",
        ] {
            let wrong_origin = client_data("webauthn.create", &challenge, origin);
            assert_eq!(
                check(&wrong_origin, &object),
                Err(Failure::Origin),
                "{origin}"
            );
        }
        let cross = String::from_utf8(client.clone())
            .unwrap()
            .replace("\"crossOrigin\":false", "\"crossOrigin\":true");
        assert_eq!(check(cross.as_bytes(), &object), Err(Failure::Origin));
        let duplicated = String::from_utf8(client.clone())
            .unwrap()
            .replace("{", "{\"type\":\"webauthn.create\",");
        assert_eq!(
            check(duplicated.as_bytes(), &object),
            Err(Failure::Malformed)
        );

        let object_for = |rp_id: &str, flags: u8| {
            authenticator.attestation_object(authenticator.auth_data(rp_id, flags, true))
        };
        assert_eq!(
            check(&client, &object_for("evil.example", UP | UV)),
            Err(Failure::RpId)
        );
        assert_eq!(
            check(&client, &object_for(RP_ID, UP)),
            Err(Failure::UserVerification)
        );
        assert_eq!(
            check(&client, &object_for(RP_ID, UV)),
            Err(Failure::UserPresence)
        );
        // Attested credential data is required.
        let unattested =
            authenticator.attestation_object(authenticator.auth_data(RP_ID, UP | UV, false));
        assert_eq!(check(&client, &unattested), Err(Failure::Malformed));
        // Trailing bytes after the key, without the extension flag.
        let mut trailing = authenticator.auth_data(RP_ID, UP | UV, true);
        trailing.push(0);
        assert_eq!(
            check(&client, &authenticator.attestation_object(trailing.clone())),
            Err(Failure::Malformed)
        );
        // With the flag, the extensions must be one CBOR map.
        let mut extended = authenticator.auth_data(RP_ID, UP | UV | ED, true);
        extended.extend(cbor(&Value::Map(vec![("credProtect".into(), 2.into())])));
        assert!(check(&client, &authenticator.attestation_object(extended)).is_ok());
        let mut trailing_object = object.clone();
        trailing_object.push(0);
        assert_eq!(check(&client, &trailing_object), Err(Failure::Malformed));
    }

    #[test]
    fn registration_needs_matching_credential_and_es256() {
        let authenticator = Authenticator::new();
        let challenge = [9; 32];
        let (client, object) = authenticator.create(RP_ID, ORIGIN, &challenge);
        let other = [1u8; 16];
        let other_id = Base64UrlUnpadded::encode_string(&other);
        assert_eq!(
            verify_registration(
                &PARTY,
                &challenge,
                &response(&other, &other_id, &client),
                &object
            ),
            Err(Failure::Credential)
        );
        // `id` must be the base64url form of `rawId`.
        assert_eq!(
            verify_registration(
                &PARTY,
                &challenge,
                &response(&authenticator.id, &other_id, &client),
                &object
            ),
            Err(Failure::Credential)
        );

        let with_key = |key: Value| {
            let mut data = authenticator.auth_data(RP_ID, UP | UV, false);
            data[32] |= AT;
            data.extend([0; 16]);
            data.extend((authenticator.id.len() as u16).to_be_bytes());
            data.extend(&authenticator.id);
            data.extend(cbor(&key));
            check_key(&authenticator, &challenge, &client, data)
        };
        fn check_key(
            authenticator: &Authenticator,
            challenge: &[u8],
            client: &[u8],
            data: Vec<u8>,
        ) -> Result<Credential, Failure> {
            register(
                authenticator,
                challenge,
                client,
                &authenticator.attestation_object(data),
            )
        }
        let edit = |label: i64, value: Value| {
            let Value::Map(mut entries) = authenticator.cose_key() else {
                unreachable!()
            };
            for (key, slot) in &mut entries {
                if integer(key) == Some(label.into()) {
                    *slot = value.clone();
                }
            }
            Value::Map(entries)
        };
        assert!(with_key(authenticator.cose_key()).is_ok());
        assert_eq!(with_key(edit(3, (-257).into())), Err(Failure::Algorithm));
        assert_eq!(with_key(edit(3, (-8).into())), Err(Failure::Algorithm));
        assert_eq!(with_key(edit(-1, 2.into())), Err(Failure::Algorithm));
        assert_eq!(with_key(edit(1, 3.into())), Err(Failure::Algorithm));
        assert_eq!(
            with_key(edit(-2, Value::Bytes(vec![1; 32]))),
            Err(Failure::Malformed),
            "a point off the curve"
        );
        let Value::Map(mut duplicated) = authenticator.cose_key() else {
            unreachable!()
        };
        duplicated.push((3.into(), ES256.into()));
        assert_eq!(with_key(Value::Map(duplicated)), Err(Failure::Malformed));
    }

    #[test]
    fn login_rejects_bad_assertions() {
        let (mut authenticator, credential) = registered();
        let challenge = [5; 32];
        let signed = authenticator.get(RP_ID, ORIGIN, &challenge);
        let check = |signed: &(Vec<u8>, Vec<u8>, Vec<u8>)| {
            login(&authenticator, &credential, &challenge, signed)
        };
        assert_eq!(check(&signed), Ok(1));
        assert_eq!(
            login(&authenticator, &credential, &[4; 32], &signed),
            Err(Failure::Challenge)
        );

        let resign = |client: Vec<u8>, data: Vec<u8>| {
            let signature = authenticator.sign(&data, &client);
            (client, data, signature)
        };
        let data = |rp_id: &str, flags: u8| authenticator.auth_data(rp_id, flags, false);
        let client = |kind: &str, origin: &str| client_data(kind, &challenge, origin);
        assert_eq!(
            check(&resign(
                client("webauthn.get", "https://evil.example:8443"),
                data(RP_ID, UP | UV)
            )),
            Err(Failure::Origin)
        );
        assert_eq!(
            check(&resign(
                client("webauthn.create", ORIGIN),
                data(RP_ID, UP | UV)
            )),
            Err(Failure::Type)
        );
        assert_eq!(
            check(&resign(
                client("webauthn.get", ORIGIN),
                data("evil.example", UP | UV)
            )),
            Err(Failure::RpId)
        );
        assert_eq!(
            check(&resign(client("webauthn.get", ORIGIN), data(RP_ID, UP))),
            Err(Failure::UserVerification)
        );
        assert_eq!(
            check(&resign(client("webauthn.get", ORIGIN), data(RP_ID, UV))),
            Err(Failure::UserPresence)
        );

        // The signature must cover exactly these bytes.
        let (client_json, auth_data, signature) = signed.clone();
        let mut flipped = auth_data.clone();
        flipped[36] ^= 0x02;
        assert_eq!(
            check(&(client_json.clone(), flipped, signature.clone())),
            Err(Failure::Signature)
        );
        let other = Authenticator::new().sign(&auth_data, &client_json);
        assert_eq!(
            check(&(client_json.clone(), auth_data.clone(), other)),
            Err(Failure::Signature)
        );
        assert_eq!(
            check(&(client_json, auth_data, vec![0x30, 0x00])),
            Err(Failure::Signature)
        );
    }

    #[test]
    fn login_checks_the_credential_and_user() {
        let (mut authenticator, credential) = registered();
        let challenge = [5; 32];
        let (client, data, signature) = authenticator.get(RP_ID, ORIGIN, &challenge);
        let other = [2u8; 16];
        let other_id = Base64UrlUnpadded::encode_string(&other);
        let verify = |raw_id: &[u8], id: &str, user: Option<&[u8]>| {
            verify_assertion(
                &PARTY,
                &challenge,
                &credential,
                USER,
                &Assertion {
                    response: response(raw_id, id, &client),
                    authenticator_data: &data,
                    signature: &signature,
                    user_handle: user,
                },
            )
        };
        let id = Base64UrlUnpadded::encode_string(&authenticator.id);
        assert_eq!(verify(&other, &other_id, None), Err(Failure::Credential));
        assert_eq!(
            verify(&authenticator.id, &other_id, None),
            Err(Failure::Credential)
        );
        assert_eq!(
            verify(&authenticator.id, &id, Some(b"device-2")),
            Err(Failure::Credential)
        );
        assert_eq!(verify(&authenticator.id, &id, Some(b"")), Ok(1));
        assert_eq!(verify(&authenticator.id, &id, None), Ok(1));
    }

    #[test]
    fn signature_counter_must_grow() {
        let (mut authenticator, mut credential) = registered();
        let challenge = [5; 32];
        authenticator.count = 4;
        let signed = authenticator.get(RP_ID, ORIGIN, &challenge);
        credential.sign_count = login(&authenticator, &credential, &challenge, &signed).unwrap();
        assert_eq!(credential.sign_count, 5);
        // The same response again, an older one, and zero after non-zero.
        assert_eq!(
            login(&authenticator, &credential, &challenge, &signed),
            Err(Failure::Counter)
        );
        authenticator.count = 2;
        let older = authenticator.get(RP_ID, ORIGIN, &challenge);
        assert_eq!(
            login(&authenticator, &credential, &challenge, &older),
            Err(Failure::Counter)
        );
        authenticator.count = u32::MAX;
        let zero = authenticator.get(RP_ID, ORIGIN, &challenge);
        assert_eq!(
            login(&authenticator, &credential, &challenge, &zero),
            Err(Failure::Counter)
        );
        // Authenticators without a counter always send zero.
        credential.sign_count = 0;
        assert_eq!(login(&authenticator, &credential, &challenge, &zero), Ok(0));
    }

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&text[index..index + 2], 16).unwrap())
            .collect()
    }

    /// The "none-es256" vector of WebAuthn Level 3 §16 (rp.id example.org).
    /// Its flags carry user presence but not user verification.
    #[test]
    fn w3c_test_vector() {
        let party = Party {
            id: "example.org",
            origin: "https://example.org",
        };
        let raw_id = hex("f91f391db4c9b2fde0ea70189cba3fb63f579ba6122b33ad94ff3ec330084be4");
        let id = Base64UrlUnpadded::encode_string(&raw_id);
        let challenge = hex("00c30fb78531c464d2b6771dab8d7b603c01162f2fa486bea70f283ae556e130");
        let client = hex(
            "7b2274797065223a22776562617574686e2e637265617465222c226368616c6c656e6765223a22414d4d507434557878475453746e63647134313759447742466938767049612d7077386f4f755657345441222c226f726967696e223a2268747470733a2f2f6578616d706c652e6f7267222c2263726f73734f726967696e223a66616c73652c22657874726144617461223a22636c69656e74446174614a534f4e206d617920626520657874656e6465642077697468206164646974696f6e616c206669656c647320696e20746865206675747572652c207375636820617320746869733a20426b5165446a646354427258426941774a544c453551227d",
        );
        let object = hex(
            "a363666d74646e6f6e656761747453746d74a068617574684461746158a4bfabc37432958b063360d3ad6461c9c4735ae7f8edd46592a5e0f01452b2e4b559000000008446ccb9ab1db374750b2367ff6f3a1f0020f91f391db4c9b2fde0ea70189cba3fb63f579ba6122b33ad94ff3ec330084be4a5010203262001215820afefa16f97ca9b2d23eb86ccb64098d20db90856062eb249c33a9b672f26df61225820930a56b87a2fca66334b03458abf879717c12cc68ed73290af2e2664796b9220",
        );
        // Every earlier step passes; only the missing UV flag fails.
        assert_eq!(
            verify_registration(
                &party,
                &challenge,
                &response(&raw_id, &id, &client),
                &object
            ),
            Err(Failure::UserVerification)
        );
        let mut rest = object.as_slice();
        let auth_data = read_cbor(&mut rest).unwrap();
        let auth_data = auth_data.as_map().unwrap()[2].1.as_bytes().unwrap().clone();
        let parsed = parse_auth_data(&auth_data).unwrap();
        assert_eq!(
            check_auth_data(&party, &parsed),
            Err(Failure::UserVerification)
        );
        let (parsed_id, public_key) = parsed.attested.unwrap();
        assert_eq!(parsed_id, raw_id.as_slice());
        assert_eq!(
            &public_key[1..33],
            hex("afefa16f97ca9b2d23eb86ccb64098d20db90856062eb249c33a9b672f26df61")
        );

        let authenticator_data =
            hex("bfabc37432958b063360d3ad6461c9c4735ae7f8edd46592a5e0f01452b2e4b51900000000");
        let client = hex(
            "7b2274797065223a22776562617574686e2e676574222c226368616c6c656e6765223a224f63446e55685158756c5455506f334a5558543049393770767a7a59425039745a63685879617630314167222c226f726967696e223a2268747470733a2f2f6578616d706c652e6f7267222c2263726f73734f726967696e223a66616c73657d",
        );
        // A high-S signature, as authenticators often produce.
        let signature = hex(
            "3046022100f50a4e2e4409249c4a853ba361282f09841df4dd4547a13a87780218deffcd380221008480ac0f0b93538174f575bf11a1dd5d78c6e486013f937295ea13653e331e87",
        );
        assert_eq!(
            verify_signature(&public_key, &authenticator_data, &client, &signature),
            Ok(())
        );
        let mut tampered = client.clone();
        tampered[10] ^= 1;
        assert_eq!(
            verify_signature(&public_key, &authenticator_data, &tampered, &signature),
            Err(Failure::Signature)
        );
        let credential = Credential {
            id: raw_id.clone(),
            public_key,
            sign_count: 0,
        };
        let challenge = hex("39c0e7521417ba54d43e8dc95174f423dee9bf3cd804ff6d65c857c9abf4d408");
        assert_eq!(
            verify_assertion(
                &party,
                &challenge,
                &credential,
                USER,
                &Assertion {
                    response: response(&raw_id, &id, &client),
                    authenticator_data: &authenticator_data,
                    signature: &signature,
                    user_handle: None,
                },
            ),
            Err(Failure::UserVerification)
        );
    }

    #[test]
    fn long_credential_ids_are_bounded() {
        let mut authenticator = Authenticator::new();
        authenticator.id = vec![7; MAX_CREDENTIAL_ID];
        let challenge = [9; 32];
        let (client, object) = authenticator.create(RP_ID, ORIGIN, &challenge);
        assert!(register(&authenticator, &challenge, &client, &object).is_ok());
        authenticator.id = vec![7; MAX_CREDENTIAL_ID + 1];
        let (client, object) = authenticator.create(RP_ID, ORIGIN, &challenge);
        assert_eq!(
            register(&authenticator, &challenge, &client, &object),
            Err(Failure::Malformed)
        );
    }
}
