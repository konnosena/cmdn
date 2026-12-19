//! Passkey challenges, unlock sessions and the limit on failed passkey
//! checks. Everything lives in memory, so restarting cmdn locks every phone.

use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use super::auth::{new_token, random_bytes};

pub const CHALLENGE_LIFETIME: Duration = Duration::from_secs(2 * 60);
pub const SESSION_IDLE: Duration = Duration::from_secs(15 * 60);
/// A session ends this long after the passkey check even while in use.
pub const SESSION_LIFETIME: Duration = Duration::from_secs(12 * 60 * 60);
const FAILURE_WINDOW: Duration = Duration::from_secs(10 * 60);
const MAX_FAILURES: usize = 10;
const NONCE: usize = 16;
const ISSUED: usize = 8;
const TAG: usize = 32;
/// A login challenge: nonce, time of issue, and a MAC over both.
pub const LOGIN_CHALLENGE: usize = NONCE + ISSUED + TAG;
const LOGIN_PURPOSE: &[u8] = b"cmdn login challenge";

type HmacSha256 = Hmac<Sha256>;

struct Challenge {
    bytes: [u8; 32],
    issued: Instant,
}

impl Challenge {
    fn new(now: Instant) -> Self {
        Self {
            bytes: random_bytes(),
            issued: now,
        }
    }

    fn fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.issued) < CHALLENGE_LIFETIME
    }
}

struct Session {
    device: String,
    opened: Instant,
    active: Instant,
    /// Open WebSockets using this session; it is never idle while one is open.
    sockets: usize,
}

impl Session {
    fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.opened) >= SESSION_LIFETIME
            || (self.sockets == 0 && now.saturating_duration_since(self.active) >= SESSION_IDLE)
    }
}

pub struct Unlock {
    /// At most one outstanding registration challenge per pending device.
    register: HashMap<String, Challenge>,
    /// Signs login challenges, so that any number can be outstanding without
    /// keeping them. New for every run and every stop.
    key: [u8; 32],
    epoch: Instant,
    /// Login challenges already answered, until they expire.
    spent: HashMap<[u8; TAG], Instant>,
    /// Keyed by the SHA-256 hash of the session token.
    sessions: HashMap<[u8; 32], Session>,
    /// Failed passkey checks per device: of its credential once registered,
    /// of its registration while pending.
    failures: HashMap<String, VecDeque<Instant>>,
}

impl Default for Unlock {
    fn default() -> Self {
        Self {
            register: HashMap::new(),
            key: random_bytes(),
            epoch: Instant::now(),
            spent: HashMap::new(),
            sessions: HashMap::new(),
            failures: HashMap::new(),
        }
    }
}

fn key(session: &str) -> [u8; 32] {
    Sha256::digest(session.as_bytes()).into()
}

impl Unlock {
    /// Issues a registration challenge for `device`, replacing any earlier one.
    pub fn issue_register(&mut self, device: &str, now: Instant) -> [u8; 32] {
        let challenge = Challenge::new(now);
        let bytes = challenge.bytes;
        self.register.insert(device.into(), challenge);
        bytes
    }

    /// Consumes the device's registration challenge, valid or not.
    pub fn take_register(&mut self, device: &str, now: Instant) -> Option<[u8; 32]> {
        let challenge = self.register.remove(device)?;
        challenge.fresh(now).then_some(challenge.bytes)
    }

    /// Nanoseconds since this run's epoch, negative before it.
    fn clock(&self, now: Instant) -> i64 {
        match now.checked_duration_since(self.epoch) {
            Some(after) => after.as_nanos() as i64,
            None => -(self.epoch.duration_since(now).as_nanos() as i64),
        }
    }

    fn tag(&self, signed: &[u8]) -> HmacSha256 {
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("HMAC takes any key length");
        mac.update(LOGIN_PURPOSE);
        mac.update(signed);
        mac
    }

    pub fn issue_login(&self, now: Instant) -> Vec<u8> {
        let mut challenge = Vec::with_capacity(LOGIN_CHALLENGE);
        challenge.extend_from_slice(&random_bytes::<NONCE>());
        challenge.extend_from_slice(&self.clock(now).to_be_bytes());
        let tag = self.tag(&challenge).finalize().into_bytes();
        challenge.extend_from_slice(&tag);
        challenge
    }

    /// Consumes a login challenge if this run issued it, it is unexpired and
    /// it was not answered before.
    pub fn take_login(&mut self, presented: &[u8], now: Instant) -> bool {
        if presented.len() != LOGIN_CHALLENGE {
            return false;
        }
        let (signed, tag) = presented.split_at(NONCE + ISSUED);
        if self.tag(signed).verify_slice(tag).is_err() {
            return false;
        }
        let issued = i64::from_be_bytes(signed[NONCE..].try_into().unwrap());
        let age = self.clock(now).saturating_sub(issued);
        if !(0..CHALLENGE_LIFETIME.as_nanos() as i64).contains(&age) {
            return false;
        }
        self.spent.retain(|_, expires| *expires > now);
        let expires = now + CHALLENGE_LIFETIME;
        self.spent
            .insert(tag.try_into().unwrap(), expires)
            .is_none()
    }

    fn recent_failures(&mut self, key: &str, now: Instant) -> usize {
        let Some(failures) = self.failures.get_mut(key) else {
            return 0;
        };
        while failures
            .front()
            .is_some_and(|failure| now.saturating_duration_since(*failure) >= FAILURE_WINDOW)
        {
            failures.pop_front();
        }
        let count = failures.len();
        if count == 0 {
            self.failures.remove(key);
        }
        count
    }

    /// Whether too many passkey checks for this device failed recently.
    pub fn limited(&mut self, device: &str, now: Instant) -> bool {
        self.recent_failures(device, now) >= MAX_FAILURES
    }

    pub fn fail(&mut self, device: &str, now: Instant) {
        let failures = self.failures.entry(device.into()).or_default();
        failures.push_back(now);
        // Only the newest ones decide whether the device is limited.
        while failures.len() > MAX_FAILURES {
            failures.pop_front();
        }
    }

    /// Starts a session for a device that just proved its passkey.
    pub fn open(&mut self, device: &str, now: Instant) -> String {
        self.purge(now);
        let token = new_token();
        self.sessions.insert(
            key(&token),
            Session {
                device: device.into(),
                opened: now,
                active: now,
                sockets: 0,
            },
        );
        token
    }

    fn purge(&mut self, now: Instant) {
        self.sessions.retain(|_, session| !session.expired(now));
        self.register.retain(|_, challenge| challenge.fresh(now));
        self.spent.retain(|_, expires| *expires > now);
    }

    fn session(&mut self, token: &str, now: Instant) -> Option<&mut Session> {
        self.purge(now);
        self.sessions.get_mut(&key(token))
    }

    /// Returns the device of a live session and counts this as activity.
    pub fn touch(&mut self, token: &str, now: Instant) -> Option<String> {
        let session = self.session(token, now)?;
        session.active = now;
        Some(session.device.clone())
    }

    /// Like `touch`, and keeps the session from going idle until `detach`.
    /// Also returns when the session ends regardless.
    pub fn attach(&mut self, token: &str, now: Instant) -> Option<(String, Instant)> {
        let session = self.session(token, now)?;
        session.active = now;
        session.sockets += 1;
        Some((session.device.clone(), session.opened + SESSION_LIFETIME))
    }

    pub fn detach(&mut self, token: &str, now: Instant) {
        if let Some(session) = self.sessions.get_mut(&key(token)) {
            session.active = now;
            session.sockets = session.sockets.saturating_sub(1);
        }
    }

    /// Drops everything about a device that was revoked or expired.
    pub fn forget(&mut self, device: &str) {
        self.sessions.retain(|_, session| session.device != device);
        self.register.remove(device);
        self.failures.remove(device);
    }

    /// Locks every phone and voids every outstanding challenge.
    pub fn clear(&mut self) {
        self.sessions.clear();
        self.register.clear();
        self.spent.clear();
        self.failures.clear();
        self.key = random_bytes();
    }

    #[cfg(test)]
    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_challenges_are_single_use_and_per_device() {
        let now = Instant::now();
        let mut unlock = Unlock::default();
        let issued = unlock.issue_register("a", now);
        assert_eq!(unlock.take_register("b", now), None);
        assert_eq!(unlock.take_register("a", now), Some(issued));
        assert_eq!(unlock.take_register("a", now), None);
        // A new one replaces the old one.
        let first = unlock.issue_register("a", now);
        let second = unlock.issue_register("a", now);
        assert_ne!(first, second);
        assert_eq!(unlock.take_register("a", now), Some(second));
        // Expired.
        unlock.issue_register("a", now);
        assert_eq!(unlock.take_register("a", now + CHALLENGE_LIFETIME), None);
    }

    #[test]
    fn login_challenges_are_signed_single_use_and_expire() {
        let mut unlock = Unlock::default();
        let now = Instant::now();
        let first = unlock.issue_login(now);
        let second = unlock.issue_login(now);
        assert_eq!(first.len(), LOGIN_CHALLENGE);
        assert!(unlock.take_login(&second, now));
        assert!(!unlock.take_login(&second, now), "reused");
        assert!(
            !unlock.take_login(&[0; LOGIN_CHALLENGE], now),
            "never issued"
        );
        assert!(!unlock.take_login(&first[..LOGIN_CHALLENGE - 1], now));
        let mut forged = first.clone();
        forged[NONCE + ISSUED - 1] ^= 1;
        assert!(!unlock.take_login(&forged, now), "time changed");
        let almost = now + CHALLENGE_LIFETIME - Duration::from_millis(1);
        assert!(unlock.take_login(&first, almost));

        let expired = unlock.issue_login(now);
        assert!(!unlock.take_login(&expired, now + CHALLENGE_LIFETIME));
        // A registration challenge is no login challenge.
        let register = unlock.issue_register("a", now);
        assert!(!unlock.take_login(&register, now));
        // Another run's challenge is not accepted.
        let other = Unlock::default().issue_login(now);
        assert!(!unlock.take_login(&other, now));
        // Stopping voids outstanding challenges.
        let before = unlock.issue_login(now);
        unlock.clear();
        assert!(!unlock.take_login(&before, now));
    }

    #[test]
    fn any_number_of_login_challenges_stay_valid() {
        let mut unlock = Unlock::default();
        let now = Instant::now();
        let oldest = unlock.issue_login(now);
        for _ in 0..1000 {
            unlock.issue_login(now);
        }
        assert!(unlock.take_login(&oldest, now));
        // Answered ones are kept only until they would have expired anyway.
        assert_eq!(unlock.spent.len(), 1);
        let later = now + CHALLENGE_LIFETIME;
        let fresh = unlock.issue_login(later);
        assert!(unlock.take_login(&fresh, later));
        assert_eq!(unlock.spent.len(), 1);
    }

    #[test]
    fn sessions_expire_when_idle() {
        let now = Instant::now();
        let mut unlock = Unlock::default();
        let session = unlock.open("a", now);
        assert_eq!(unlock.touch("not a session", now), None);
        let later = now + SESSION_IDLE - Duration::from_secs(1);
        assert_eq!(unlock.touch(&session, later).as_deref(), Some("a"));
        // Activity moved the deadline.
        let later = later + SESSION_IDLE - Duration::from_secs(1);
        assert!(unlock.touch(&session, later).is_some());
        assert_eq!(unlock.touch(&session, later + SESSION_IDLE), None);
        assert_eq!(unlock.session_count(), 0, "expired sessions are purged");
    }

    #[test]
    fn open_sockets_keep_a_session_alive() {
        let now = Instant::now();
        let mut unlock = Unlock::default();
        let session = unlock.open("a", now);
        assert!(unlock.attach(&session, now).is_some());
        assert!(unlock.attach(&session, now).is_some());
        let hours = now + Duration::from_secs(5 * 60 * 60);
        assert!(unlock.touch(&session, hours).is_some());
        unlock.detach(&session, hours);
        let later = hours + SESSION_IDLE * 2;
        assert!(
            unlock.touch(&session, later).is_some(),
            "one socket is still open"
        );
        unlock.detach(&session, later);
        // Idle time counts from the last socket closing.
        let almost = later + SESSION_IDLE - Duration::from_secs(1);
        assert!(unlock.touch(&session, almost).is_some());
        assert!(unlock.touch(&session, almost + SESSION_IDLE).is_none());
    }

    #[test]
    fn forgetting_a_device_drops_its_sessions() {
        let now = Instant::now();
        let mut unlock = Unlock::default();
        let a = unlock.open("a", now);
        let b = unlock.open("b", now);
        unlock.issue_register("a", now);
        unlock.forget("a");
        assert_eq!(unlock.touch(&a, now), None);
        assert!(unlock.touch(&b, now).is_some());
        assert_eq!(unlock.take_register("a", now), None);
    }

    #[test]
    fn sessions_end_after_their_lifetime_even_in_use() {
        let mut unlock = Unlock::default();
        let now = Instant::now();
        let session = unlock.open("a", now);
        let (_, ends) = unlock.attach(&session, now).unwrap();
        assert_eq!(ends, now + SESSION_LIFETIME);
        let almost = now + SESSION_LIFETIME - Duration::from_secs(1);
        assert!(unlock.touch(&session, almost).is_some());
        assert!(unlock.touch(&session, now + SESSION_LIFETIME).is_none());
    }

    #[test]
    fn failures_are_limited_per_device() {
        let now = Instant::now();
        let mut unlock = Unlock::default();
        for _ in 0..MAX_FAILURES - 1 {
            unlock.fail("a", now);
        }
        assert!(!unlock.limited("a", now));
        unlock.fail("a", now + Duration::from_secs(60));
        assert!(unlock.limited("a", now + Duration::from_secs(60)));
        assert!(!unlock.limited("b", now));
        // The oldest failures leave the window.
        assert!(unlock.limited("a", now + FAILURE_WINDOW - Duration::from_secs(1)));
        assert!(!unlock.limited("a", now + FAILURE_WINDOW));
        // Only the newest failures are kept.
        for _ in 0..100 {
            unlock.fail("b", now);
        }
        assert_eq!(unlock.failures["b"].len(), MAX_FAILURES);
        unlock.forget("b");
        assert!(!unlock.limited("b", now));
    }
}
