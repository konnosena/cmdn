//! Passkey challenges, unlock sessions and the limit on failed passkey
//! checks. Everything lives in memory, so restarting cmdn locks every phone.

use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::auth::{new_token, random_bytes};

pub const CHALLENGE_LIFETIME: Duration = Duration::from_secs(2 * 60);
pub const SESSION_IDLE: Duration = Duration::from_secs(15 * 60);
const FAILURE_WINDOW: Duration = Duration::from_secs(10 * 60);
const MAX_FAILURES: usize = 10;
/// Login challenges are not tied to a device, so only this many are kept.
const MAX_LOGIN_CHALLENGES: usize = 32;
/// The failure counter that every login shares. Device ids are base64url,
/// so they never collide with it.
pub const LOGIN: &str = "*login";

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
    active: Instant,
    /// Open WebSockets using this session; it never expires while one is open.
    sockets: usize,
}

impl Session {
    fn expired(&self, now: Instant) -> bool {
        self.sockets == 0 && now.saturating_duration_since(self.active) >= SESSION_IDLE
    }
}

#[derive(Default)]
pub struct Unlock {
    /// At most one outstanding registration challenge per pending device.
    register: HashMap<String, Challenge>,
    login: VecDeque<Challenge>,
    /// Keyed by the SHA-256 hash of the session token.
    sessions: HashMap<[u8; 32], Session>,
    failures: HashMap<String, VecDeque<Instant>>,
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

    pub fn issue_login(&mut self, now: Instant) -> [u8; 32] {
        self.login.retain(|challenge| challenge.fresh(now));
        if self.login.len() >= MAX_LOGIN_CHALLENGES {
            self.login.pop_front();
        }
        let challenge = Challenge::new(now);
        let bytes = challenge.bytes;
        self.login.push_back(challenge);
        bytes
    }

    /// Consumes the login challenge the phone answered, if it is outstanding
    /// and unexpired.
    pub fn take_login(&mut self, presented: &[u8], now: Instant) -> bool {
        let found = self
            .login
            .iter()
            .position(|challenge| bool::from(challenge.bytes.ct_eq(presented)));
        found
            .and_then(|index| self.login.remove(index))
            .is_some_and(|challenge| challenge.fresh(now))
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

    /// Whether too many passkey checks failed recently for `key`: a pending
    /// device for registrations, or `LOGIN` for every login.
    pub fn limited(&mut self, key: &str, now: Instant) -> bool {
        self.recent_failures(key, now) >= MAX_FAILURES
    }

    pub fn fail(&mut self, key: &str, now: Instant) {
        self.failures.entry(key.into()).or_default().push_back(now);
    }

    /// Starts a session for a device that just proved its passkey.
    pub fn open(&mut self, device: &str, now: Instant) -> String {
        self.purge(now);
        let token = new_token();
        self.sessions.insert(
            key(&token),
            Session {
                device: device.into(),
                active: now,
                sockets: 0,
            },
        );
        token
    }

    fn purge(&mut self, now: Instant) {
        self.sessions.retain(|_, session| !session.expired(now));
        self.register.retain(|_, challenge| challenge.fresh(now));
        self.login.retain(|challenge| challenge.fresh(now));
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

    /// Like `touch`, and keeps the session alive until `detach`.
    pub fn attach(&mut self, token: &str, now: Instant) -> Option<String> {
        let session = self.session(token, now)?;
        session.active = now;
        session.sockets += 1;
        Some(session.device.clone())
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

    pub fn clear(&mut self) {
        self.sessions.clear();
        self.register.clear();
        self.login.clear();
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
    fn login_challenges_are_single_use_bounded_and_expire() {
        let now = Instant::now();
        let mut unlock = Unlock::default();
        let first = unlock.issue_login(now);
        let second = unlock.issue_login(now);
        assert!(unlock.take_login(&second, now));
        assert!(!unlock.take_login(&second, now), "reused");
        assert!(!unlock.take_login(&[0; 32], now), "never issued");
        assert!(!unlock.take_login(&first[..31], now));
        let almost = now + CHALLENGE_LIFETIME - Duration::from_millis(1);
        assert!(unlock.take_login(&first, almost));

        let expired = unlock.issue_login(now);
        assert!(!unlock.take_login(&expired, now + CHALLENGE_LIFETIME));
        // A registration challenge is no login challenge.
        let register = unlock.issue_register("a", now);
        assert!(!unlock.take_login(&register, now));

        let oldest = unlock.issue_login(now);
        for _ in 0..MAX_LOGIN_CHALLENGES {
            unlock.issue_login(now);
        }
        assert_eq!(unlock.login.len(), MAX_LOGIN_CHALLENGES);
        assert!(!unlock.take_login(&oldest, now), "evicted");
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
    fn failures_are_limited() {
        let now = Instant::now();
        let mut unlock = Unlock::default();
        for _ in 0..MAX_FAILURES - 1 {
            unlock.fail(LOGIN, now);
        }
        assert!(!unlock.limited(LOGIN, now));
        unlock.fail(LOGIN, now + Duration::from_secs(60));
        assert!(unlock.limited(LOGIN, now + Duration::from_secs(60)));
        assert!(!unlock.limited("a", now));
        // The oldest failures leave the window.
        assert!(unlock.limited(LOGIN, now + FAILURE_WINDOW - Duration::from_secs(1)));
        assert!(!unlock.limited(LOGIN, now + FAILURE_WINDOW));
    }
}
