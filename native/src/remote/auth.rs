//! Pairing codes and device tokens.

use std::time::{Duration, Instant};

use base64ct::{Base64UrlUnpadded, Encoding};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
const CODE_LENGTH: usize = 8;
pub const CODE_LIFETIME: Duration = Duration::from_secs(5 * 60);
const MAX_ATTEMPTS: u32 = 5;

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("The system random number generator failed");
    bytes
}

/// A one-time code that lets a phone register itself as a device.
pub struct Pairing {
    code: String,
    expires: Instant,
    attempts: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PairError {
    /// No code is active, or it expired or was used up.
    NoCode,
    Wrong,
}

impl Pairing {
    pub fn new(now: Instant) -> Self {
        let code = random_bytes::<CODE_LENGTH>()
            .iter()
            // 256 is not a multiple of 31, but the bias is far below what
            // five guesses could exploit.
            .map(|byte| CODE_ALPHABET[*byte as usize % CODE_ALPHABET.len()] as char)
            .collect();
        Self::with_code(code, now)
    }

    fn with_code(code: String, now: Instant) -> Self {
        Self {
            code,
            expires: now + CODE_LIFETIME,
            attempts: 0,
        }
    }

    pub fn code(&self) -> &str {
        &self.code
    }
}

fn normalize(code: &str) -> String {
    code.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Checks `code` against the active pairing, which is consumed on success and
/// dropped when it expires or after too many wrong attempts.
pub fn redeem(pairing: &mut Option<Pairing>, code: &str, now: Instant) -> Result<(), PairError> {
    let active = pairing.as_mut().ok_or(PairError::NoCode)?;
    if now >= active.expires {
        *pairing = None;
        return Err(PairError::NoCode);
    }
    if bool::from(normalize(code).as_bytes().ct_eq(active.code.as_bytes())) {
        *pairing = None;
        return Ok(());
    }
    active.attempts += 1;
    if active.attempts >= MAX_ATTEMPTS {
        *pairing = None;
    }
    Err(PairError::Wrong)
}

pub fn new_token() -> String {
    Base64UrlUnpadded::encode_string(&random_bytes::<32>())
}

pub fn new_id() -> String {
    Base64UrlUnpadded::encode_string(&random_bytes::<9>())
}

pub fn hash_token(token: &str) -> String {
    Base64UrlUnpadded::encode_string(&Sha256::digest(token.as_bytes()))
}

/// Returns the index of the hash that matches `token`, comparing every hash in
/// constant time.
pub fn find_token<'a>(token: &str, hashes: impl IntoIterator<Item = &'a str>) -> Option<usize> {
    let presented = hash_token(token);
    let mut found = None;
    for (index, hash) in hashes.into_iter().enumerate() {
        if bool::from(presented.as_bytes().ct_eq(hash.as_bytes())) && found.is_none() {
            found = Some(index);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_use_the_unambiguous_alphabet() {
        let pairing = Pairing::new(Instant::now());
        assert_eq!(pairing.code().len(), CODE_LENGTH);
        assert!(pairing.code().bytes().all(|c| CODE_ALPHABET.contains(&c)));
    }

    #[test]
    fn code_is_single_use() {
        let now = Instant::now();
        let mut pairing = Some(Pairing::with_code("ABCD2345".into(), now));
        assert_eq!(redeem(&mut pairing, "abcd-2345", now), Ok(()));
        assert_eq!(
            redeem(&mut pairing, "ABCD2345", now),
            Err(PairError::NoCode)
        );
    }

    #[test]
    fn code_expires() {
        let now = Instant::now();
        let mut pairing = Some(Pairing::with_code("ABCD2345".into(), now));
        let later = now + CODE_LIFETIME;
        assert_eq!(
            redeem(&mut pairing, "ABCD2345", later),
            Err(PairError::NoCode)
        );
        assert!(pairing.is_none());
    }

    #[test]
    fn wrong_attempts_invalidate_the_code() {
        let now = Instant::now();
        let mut pairing = Some(Pairing::with_code("ABCD2345".into(), now));
        for _ in 0..4 {
            assert_eq!(redeem(&mut pairing, "WRONG000", now), Err(PairError::Wrong));
        }
        assert!(pairing.is_some());
        assert_eq!(redeem(&mut pairing, "WRONG000", now), Err(PairError::Wrong));
        assert!(pairing.is_none());
        assert_eq!(
            redeem(&mut pairing, "ABCD2345", now),
            Err(PairError::NoCode)
        );
    }

    #[test]
    fn tokens_are_stored_only_as_hashes() {
        let token = new_token();
        assert_eq!(Base64UrlUnpadded::decode_vec(&token).unwrap().len(), 32);
        let hash = hash_token(&token);
        assert_ne!(hash, token);
        let other = hash_token(&new_token());
        assert_eq!(find_token(&token, [other.as_str(), hash.as_str()]), Some(1));
        assert_eq!(
            find_token("not a token", [other.as_str(), hash.as_str()]),
            None
        );
        assert_eq!(find_token(&token, []), None);
        // Known SHA-256 vector, base64url without padding.
        assert_eq!(
            hash_token("abc"),
            "ungWv48Bz-pBQUDeXa4iI7ADYaOWF3qctBD_YfIAFa0"
        );
    }
}
