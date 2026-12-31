//! Both signatures are bound to this Noise channel. The host pins the two public
//! keys on approval. Hardware provenance is local, not remote TPM attestation.
use super::*;
use crate::remote::webauthn::{self, Assertion, Credential, Party, Response};
use p256::ecdsa::{Signature, VerifyingKey, signature::Verifier};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, ptr};
use windows_sys::{
    Win32::{
        Foundation::{HWND, NTE_BAD_KEYSET, NTE_NOT_FOUND},
        Networking::WindowsWebServices::*,
        Security::Cryptography::*,
    },
    core::w,
};

const RP: Party = Party {
    id: "cmdn.invalid",
    origin: "https://cmdn.invalid",
};
const FILE: &str = "pc-hello.dat";

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Identity {
    tpm: Vec<u8>,
    id: Vec<u8>,
    hello: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
struct Proof {
    identity: Identity,
    signature: Vec<u8>,
    client: Vec<u8>,
    data: Vec<u8>,
    hello_signature: Vec<u8>,
}

fn challenge(channel: &[u8], identity: &Identity) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"cmdn desktop proof v2")
        .chain_update(channel)
        .chain_update(&identity.tpm)
        .chain_update(&identity.hello)
        .chain_update(&identity.id)
        .finalize()
        .into()
}

#[derive(Deserialize)]
struct AndroidProof {
    #[serde(default)]
    android_version: u32,
    /// What the app can do beyond 0.6.0: "width" takes a terminal's width.
    #[serde(default)]
    features: Vec<String>,
    android_key: Vec<u8>,
    android_signature: Vec<u8>,
}
impl AndroidProof {
    fn check(self, channel: &[u8], expected: Option<&Identity>) -> Result<Identity, Error> {
        // An empty Hello credential is reserved for Android. A Windows
        // registration can never be resumed with the Android proof type.
        let identity = Identity {
            tpm: self.android_key,
            hello: vec![],
            id: vec![],
        };
        if identity.tpm.len() != 65 || expected.is_some_and(|known| known != &identity) {
            return Err("Android identity mismatch".into());
        }
        let mut message = b"cmdn android proof v1".to_vec();
        message.extend_from_slice(channel);
        VerifyingKey::from_sec1_bytes(&identity.tpm)?
            .verify(&message, &Signature::from_der(&self.android_signature)?)?;
        Ok(identity)
    }
}
impl Identity {
    pub(super) fn android(&self) -> bool {
        self.id.is_empty()
    }
}

impl Proof {
    fn check(self, channel: &[u8], expected: Option<&Identity>) -> Result<Identity, Error> {
        let identity = &self.identity;
        if expected.is_some_and(|known| known != identity)
            || identity.tpm.len() != 65
            || identity.hello.len() != 65
            || identity.id.is_empty()
            || identity.id.len() > 1024
        {
            return Err("device identity mismatch".into());
        }
        let nonce = challenge(channel, identity);
        VerifyingKey::from_sec1_bytes(&identity.tpm)?
            .verify(&nonce, &Signature::from_slice(&self.signature)?)?;
        let id = Base64UrlUnpadded::encode_string(&identity.id);
        let assertion = Assertion {
            response: Response {
                id: &id,
                raw_id: &identity.id,
                kind: "public-key",
                client_data_json: &self.client,
            },
            authenticator_data: &self.data,
            signature: &self.hello_signature,
            user_handle: None,
        };
        let credential = Credential {
            id: identity.id.clone(),
            public_key: identity.hello.clone(),
            sign_count: 0,
        };
        webauthn::verify_assertion(&RP, &nonce, &credential, &[], &assertion)
            .map_err(|_| "Windows Hello verification failed")?;
        Ok(self.identity)
    }
}

struct Handle(usize);
impl Drop for Handle {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                NCryptFreeObject(self.0);
            }
        }
    }
}
fn status(code: i32) -> Result<(), Error> {
    if code == 0 {
        Ok(())
    } else {
        Err(format!("TPM 鍵を使用できません（{code:08X}）。").into())
    }
}

struct Tpm {
    key: Handle,
    _provider: Handle,
    public: Vec<u8>,
}
impl Tpm {
    fn open() -> Result<Self, Error> {
        let mut provider = Handle(0);
        let mut key = Handle(0);
        let name = w!("cmdn.desktop.identity.v2");
        // Create once, in the current user's Platform Crypto Provider, without overwrite or export flags.
        unsafe {
            status(NCryptOpenStorageProvider(
                &mut provider.0,
                MS_PLATFORM_CRYPTO_PROVIDER,
                0,
            ))?;
            match NCryptOpenKey(provider.0, &mut key.0, name, 0, 0) {
                NTE_BAD_KEYSET | NTE_NOT_FOUND => {
                    status(NCryptCreatePersistedKey(
                        provider.0,
                        &mut key.0,
                        NCRYPT_ECDSA_P256_ALGORITHM,
                        name,
                        0,
                        0,
                    ))?;
                    status(NCryptFinalizeKey(key.0, 0))?;
                }
                code => status(code)?,
            }
            let mut size = 0;
            let mut policy = [0u8; 4];
            status(NCryptGetProperty(
                key.0,
                NCRYPT_EXPORT_POLICY_PROPERTY,
                policy.as_mut_ptr(),
                4,
                &mut size,
                0,
            ))?;
            if size != 4 || policy != [0; 4] {
                return Err("TPM 鍵のエクスポート設定を確認できません。".into());
            }
            let mut blob = [0u8; 72];
            status(NCryptExportKey(
                key.0,
                0,
                BCRYPT_ECCPUBLIC_BLOB,
                ptr::null(),
                blob.as_mut_ptr(),
                72,
                &mut size,
                0,
            ))?;
            if size != 72
                || blob[..4] != BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes()
                || blob[4..8] != 32u32.to_le_bytes()
            {
                return Err("TPM の公開鍵が不正です。".into());
            }
            Ok(Self {
                key,
                _provider: provider,
                public: [&[4u8][..], &blob[8..]].concat(),
            })
        }
    }
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, Error> {
        let digest = Sha256::digest(message);
        let mut result = vec![0; 64];
        let mut size = 0;
        unsafe {
            status(NCryptSignHash(
                self.key.0,
                ptr::null(),
                digest.as_ptr(),
                32,
                result.as_mut_ptr(),
                64,
                &mut size,
                0,
            ))?;
        }
        if size != 64 {
            return Err("TPM 署名に失敗しました。".into());
        }
        Ok(result)
    }
}

fn data(kind: &str, nonce: &[u8]) -> Vec<u8> {
    json!({"type":kind,"challenge":Base64UrlUnpadded::encode_string(nonce),"origin":RP.origin,"crossOrigin":false}).to_string().into_bytes()
}
fn client_data(data: &mut [u8]) -> WEBAUTHN_CLIENT_DATA {
    WEBAUTHN_CLIENT_DATA {
        dwVersion: 1,
        cbClientDataJSON: data.len() as u32,
        pbClientDataJSON: data.as_mut_ptr(),
        pwszHashAlgId: WEBAUTHN_HASH_ALGORITHM_SHA_256,
    }
}
fn hello(code: i32) -> Result<(), Error> {
    if code == 0 {
        Ok(())
    } else {
        Err(format!("Windows Hello の本人確認を完了できませんでした（{code:08X}）。").into())
    }
}
// Copy the OS buffers while the enclosing WebAuthn result is still alive.
unsafe fn bytes(p: *mut u8, n: u32) -> Vec<u8> {
    if p.is_null() || n == 0 {
        return vec![];
    }
    unsafe { std::slice::from_raw_parts(p, n as usize).to_vec() }
}
fn register(hwnd: HWND, tpm: &Tpm) -> Result<Identity, Error> {
    let rp = WEBAUTHN_RP_ENTITY_INFORMATION {
        dwVersion: 1,
        pwszId: w!("cmdn.invalid"),
        pwszName: w!("cmdn"),
        ..Default::default()
    };
    let mut user_id = auth::random_bytes::<32>();
    let user = WEBAUTHN_USER_ENTITY_INFORMATION {
        dwVersion: 1,
        cbId: 32,
        pbId: user_id.as_mut_ptr(),
        pwszName: w!("cmdn"),
        pwszDisplayName: w!("cmdn PC connection"),
        ..Default::default()
    };
    let mut algorithm = WEBAUTHN_COSE_CREDENTIAL_PARAMETER {
        dwVersion: 1,
        pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
        lAlg: -7,
    };
    let params = WEBAUTHN_COSE_CREDENTIAL_PARAMETERS {
        cCredentialParameters: 1,
        pCredentialParameters: &mut algorithm,
    };
    let nonce = auth::random_bytes::<32>();
    let mut client = data("webauthn.create", &nonce);
    let opts = WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS {
        dwVersion: 1,
        dwTimeoutMilliseconds: 60000,
        dwAuthenticatorAttachment: WEBAUTHN_AUTHENTICATOR_ATTACHMENT_PLATFORM,
        dwUserVerificationRequirement: WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED,
        dwAttestationConveyancePreference: WEBAUTHN_ATTESTATION_CONVEYANCE_PREFERENCE_NONE,
        ..Default::default()
    };
    let (raw_id, attestation) = unsafe {
        let mut result = ptr::null_mut();
        hello(WebAuthNAuthenticatorMakeCredential(
            hwnd,
            &rp,
            &user,
            &params,
            &client_data(&mut client),
            &opts,
            &mut result,
        ))?;
        let value = result.as_ref().ok_or("missing Windows Hello response")?;
        let parts = (
            bytes(value.pbCredentialId, value.cbCredentialId),
            bytes(value.pbAttestationObject, value.cbAttestationObject),
        );
        WebAuthNFreeCredentialAttestation(result);
        parts
    };
    let id = Base64UrlUnpadded::encode_string(&raw_id);
    let credential = webauthn::verify_registration(
        &RP,
        &nonce,
        &Response {
            id: &id,
            raw_id: &raw_id,
            kind: "public-key",
            client_data_json: &client,
        },
        &attestation,
    )
    .map_err(|_| "Windows Hello の公開鍵を登録できません。")?;
    Ok(Identity {
        tpm: tpm.public.clone(),
        id: raw_id,
        hello: credential.public_key,
    })
}

fn prove(remote: &Remote, hwnd: HWND, channel: &[u8]) -> Result<Proof, Error> {
    let tpm = Tpm::open()?;
    let mut identity: Identity = match fs::read(remote.profile.join(FILE)) {
        Ok(bytes) => serde_json::from_slice(&trust::dpapi(&bytes, false)?)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let new = register(hwnd, &tpm)?;
            trust::save_file(remote, FILE, &new)?;
            new
        }
        Err(e) => return Err(e.into()),
    };
    identity.tpm = tpm.public.clone();
    let nonce = challenge(channel, &identity);
    let mut client = data("webauthn.get", &nonce);
    let mut cred = WEBAUTHN_CREDENTIAL {
        dwVersion: 1,
        cbId: identity.id.len() as u32,
        pbId: identity.id.as_mut_ptr(),
        pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
    };
    let opts = WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS {
        dwVersion: 1,
        dwTimeoutMilliseconds: 60000,
        CredentialList: WEBAUTHN_CREDENTIALS {
            cCredentials: 1,
            pCredentials: &mut cred,
        },
        dwAuthenticatorAttachment: WEBAUTHN_AUTHENTICATOR_ATTACHMENT_PLATFORM,
        dwUserVerificationRequirement: WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED,
        ..Default::default()
    };
    let (data, hello_signature) = unsafe {
        let mut result = ptr::null_mut();
        hello(WebAuthNAuthenticatorGetAssertion(
            hwnd,
            w!("cmdn.invalid"),
            &client_data(&mut client),
            &opts,
            &mut result,
        ))?;
        let value = result.as_ref().ok_or("missing Windows Hello response")?;
        let parts = (
            bytes(value.pbAuthenticatorData, value.cbAuthenticatorData),
            bytes(value.pbSignature, value.cbSignature),
        );
        WebAuthNFreeAssertion(result);
        parts
    };
    Ok(Proof {
        signature: tpm.sign(&nonce)?,
        identity,
        client,
        data,
        hello_signature,
    })
}

pub(super) async fn send(link: &mut Link, remote: Arc<Remote>, hwnd: usize) -> Result<(), String> {
    let channel = link.channel.clone();
    let proof = tokio::task::spawn_blocking(move || prove(&remote, hwnd as HWND, &channel))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    send_proof(link, proof).await.map_err(|_| {
        "接続先が本人確認を承認できませんでした。再登録または両方のPCの更新を確認してください。"
            .into()
    })
}
async fn send_proof(link: &mut Link, proof: Proof) -> Result<(), Error> {
    link.write(&serde_json::to_vec(&proof)?).await?;
    if link.read().await? != b"verified" {
        return Err("verification failed".into());
    }
    link.identity = Some(proof.identity);
    Ok(())
}
pub(super) async fn verify(link: &mut Link, expected: Option<&Identity>) -> Result<(), Error> {
    let packet = link.read().await?;
    if packet.len() > 32768 {
        return Err("oversized proof".into());
    }
    link.identity = Some(match serde_json::from_slice::<Proof>(&packet) {
        Ok(proof) => proof.check(&link.channel, expected)?,
        Err(_) => {
            let proof = serde_json::from_slice::<AndroidProof>(&packet)?;
            link.android_version = proof.android_version;
            link.android_width = proof.features.iter().any(|feature| feature == "width");
            proof.check(&link.channel, expected)?
        }
    });
    link.write(b"verified").await
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::signature::Signer;
    use std::sync::{LazyLock, Mutex};
    use webauthn::authenticator::Authenticator;
    static KEYS: LazyLock<Mutex<(Authenticator, Authenticator)>> =
        LazyLock::new(|| Mutex::new((Authenticator::new(), Authenticator::new())));
    // The test Android device's key, like the one in its keystore.
    static ANDROID: LazyLock<p256::ecdsa::SigningKey> = LazyLock::new(|| Authenticator::new().key);
    /// What the host pins for the test Windows PC of `client`.
    pub(in crate::remote::server::pc) fn windows_identity() -> Identity {
        proof(b"").identity
    }
    /// What the host pins for the test Android device of `android_client`.
    pub(in crate::remote::server::pc) fn android_identity() -> Identity {
        Identity {
            tpm: ANDROID
                .verifying_key()
                .to_encoded_point(false)
                .as_bytes()
                .to_vec(),
            hello: vec![],
            id: vec![],
        }
    }
    #[test]
    fn android_signature_is_specific_to_the_device_and_session() {
        let key = Authenticator::new().key;
        let make = || {
            let sig: Signature = key.sign(b"cmdn android proof v1nonce");
            AndroidProof {
                android_version: 2,
                features: vec![],
                android_key: key
                    .verifying_key()
                    .to_encoded_point(false)
                    .as_bytes()
                    .to_vec(),
                android_signature: sig.to_der().as_bytes().to_vec(),
            }
        };
        let enrolled = make().check(b"nonce", None).unwrap();
        assert!(enrolled.android());
        assert!(make().check(b"nonce", Some(&enrolled)).is_ok());
        assert!(make().check(b"other", Some(&enrolled)).is_err());
        let windows = proof(b"nonce").identity;
        assert!(make().check(b"nonce", Some(&windows)).is_err());
        assert!(proof(b"nonce").check(b"nonce", Some(&enrolled)).is_err());
    }
    fn proof(channel: &[u8]) -> Proof {
        let (tpm, hello) = &mut *KEYS.lock().unwrap();
        let identity = Identity {
            tpm: tpm
                .key
                .verifying_key()
                .to_encoded_point(false)
                .as_bytes()
                .to_vec(),
            hello: hello
                .key
                .verifying_key()
                .to_encoded_point(false)
                .as_bytes()
                .to_vec(),
            id: hello.id.clone(),
        };
        let nonce = challenge(channel, &identity);
        let (client, data, hello_signature) = hello.get(RP.id, RP.origin, &nonce);
        let sig: Signature = tpm.key.sign(&nonce);
        Proof {
            identity,
            signature: sig.to_bytes().to_vec(),
            client,
            data,
            hello_signature,
        }
    }
    /// The test Android device as 0.6.0 and older connect, without features.
    pub(in crate::remote::server::pc) async fn android_client(
        stream: TcpStream,
        key: &[u8; 32],
    ) -> Result<Link, Error> {
        android_client_with(stream, key, &[]).await
    }
    pub(in crate::remote::server::pc) async fn android_client_with(
        stream: TcpStream,
        key: &[u8; 32],
        features: &[&str],
    ) -> Result<Link, Error> {
        let mut link = Link::handshake(stream, key, true).await?;
        let key = &*ANDROID;
        let mut data = b"cmdn android proof v1".to_vec();
        data.extend_from_slice(&link.channel);
        let signature: Signature = key.sign(&data);
        let proof = json!({"android_key":key.verifying_key().to_encoded_point(false).as_bytes(),
            "android_signature":signature.to_der().as_bytes(),"features":features});
        link.write(&serde_json::to_vec(&proof)?).await?;
        if link.read().await? != b"verified" {
            return Err("verification failed".into());
        }
        Ok(link)
    }
    pub(in crate::remote::server::pc) async fn client(
        stream: TcpStream,
        key: &[u8; 32],
        _: bool,
    ) -> Result<Link, Error> {
        let mut link = Link::handshake(stream, key, true).await?;
        let signed = proof(&link.channel);
        send_proof(&mut link, signed).await?;
        Ok(link)
    }
    #[test]
    fn requires_both_signatures_and_matches_the_saved_device_and_channel() {
        let channel = b"test-session";
        let mut other = proof(channel).check(channel, None).unwrap();
        other.id.push(0);
        assert!(proof(channel).check(channel, Some(&other)).is_err());
        assert!(proof(channel).check(b"another", None).is_err());
        let mut p = proof(channel);
        p.signature.clear();
        assert!(p.check(channel, None).is_err());
        let mut p = proof(channel);
        p.hello_signature.clear();
        assert!(p.check(channel, None).is_err());
    }
}
#[cfg(test)]
pub(super) use tests::{
    android_client, android_client_with, android_identity, client, windows_identity,
};
