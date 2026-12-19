//! Passkey challenges, unlock sessions and the limit on failed passkey
//! checks. Everything lives in memory, so restarting cmdn locks every phone.

use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};

use super::auth::{new_token, random_bytes};

pub const CHALLENGE_LIFETIME: Duration = Duration::from_secs(2 * 60);
pub const SESSION_IDLE: Duration = Duration::from_secs(15 * 60);
const FAILURE_WINDOW: Duration = Duration::from_secs(10 * 60);
const MAX_FAILURES: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ceremony {
    Register,
    Login,
}

struct Challenge {
    ceremony: Ceremony,
    bytes: [u8; 32],
    issued: Instant,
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
    /// At most one outstanding challenge per device.
    challenges: HashMap<String, Challenge>,
    /// Keyed by the SHA-256 hash of the session token.
    sessions: HashMap<[u8; 32], Session>,
    failures: HashMap<String, VecDeque<Instant>>,
}

fn key(session: &str) -> [u8; 32] {
    Sha256::digest(session.as_bytes()).into()
}

impl Unlock {
    /// Issues a challenge for `device`, replacing any earlier one.
    pub fn issue(&mut self, device: &str, ceremony: Ceremony, now: Instant) -> [u8; 32] {
        let bytes = random_bytes();
        self.challenges.insert(
            device.into(),
            Challenge {
                ceremony,
                bytes,
                issued: now,
            },
        );
        bytes
    }

    /// Consumes the device's challenge. It is gone afterwards whether or not
    /// it was valid for this ceremony.
    pub fn take(&mut self, device: &str, ceremony: Ceremony, now: Instant) -> Option<[u8; 32]> {
        let challenge = self.challenges.remove(device)?;
        (challenge.ceremony == ceremony
            && now.saturating_duration_since(challenge.issued) < CHALLENGE_LIFETIME)
            .then_some(challenge.bytes)
    }

    fn recent_failures(&mut self, device: &str, now: Instant) -> usize {
        let Some(failures) = self.failures.get_mut(device) else {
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
            self.failures.remove(device);
        }
        count
    }

    /// Whether the device failed too many passkey checks recently.
    pub fn limited(&mut self, device: &str, now: Instant) -> bool {
        self.recent_failures(device, now) >= MAX_FAILURES
    }

    pub fn fail(&mut self, device: &str, now: Instant) {
        self.failures
            .entry(device.into())
            .or_default()
            .push_back(now);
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
        self.challenges.retain(|_, challenge| {
            now.saturating_duration_since(challenge.issued) < CHALLENGE_LIFETIME
        });
    }

    fn session(&mut self, token: &str, device: &str, now: Instant) -> Option<&mut Session> {
        self.purge(now);
        self.sessions
            .get_mut(&key(token))
            .filter(|session| session.device == device)
    }

    /// Checks that `token` is a live session of `device` and counts this as
    /// activity.
    pub fn touch(&mut self, token: &str, device: &str, now: Instant) -> bool {
        self.session(token, device, now)
            .map(|session| session.active = now)
            .is_some()
    }

    /// Like `touch`, and keeps the session alive until `detach`.
    pub fn attach(&mut self, token: &str, device: &str, now: Instant) -> bool {
        self.session(token, device, now)
            .map(|session| {
                session.active = now;
                session.sockets += 1;
            })
            .is_some()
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
        self.challenges.remove(device);
        self.failures.remove(device);
    }

    pub fn clear(&mut self) {
        self.sessions.clear();
        self.challenges.clear();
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
    fn challenges_are_single_use_and_bound() {
        let now = Instant::now();
        let mut unlock = Unlock::default();
        let issued = unlock.issue("a", Ceremony::Login, now);
        assert_eq!(unlock.take("a", Ceremony::Login, now), Some(issued));
        assert_eq!(unlock.take("a", Ceremony::Login, now), None);

        // Another device cannot use it, and it is not spent by the attempt.
        unlock.issue("a", Ceremony::Login, now);
        assert_eq!(unlock.take("b", Ceremony::Login, now), None);
        // The wrong ceremony spends it.
        assert_eq!(unlock.take("a", Ceremony::Register, now), None);
        assert_eq!(unlock.take("a", Ceremony::Login, now), None);

        // A new one replaces the old one.
        let first = unlock.issue("a", Ceremony::Register, now);
        let second = unlock.issue("a", Ceremony::Register, now);
        assert_ne!(first, second);
        assert_eq!(unlock.take("a", Ceremony::Register, now), Some(second));
    }

    #[test]
    fn challenges_expire_after_two_minutes() {
        let now = Instant::now();
        let mut unlock = Unlock::default();
        let issued = unlock.issue("a", Ceremony::Register, now);
        let almost = now + CHALLENGE_LIFETIME - Duration::from_millis(1);
        assert_eq!(unlock.take("a", Ceremony::Register, almost), Some(issued));
        unlock.issue("a", Ceremony::Register, now);
        assert_eq!(
            unlock.take("a", Ceremony::Register, now + CHALLENGE_LIFETIME),
            None
        );
    }

    #[test]
    fn sessions_expire_when_idle() {
        let now = Instant::now();
        let mut unlock = Unlock::default();
        let session = unlock.open("a", now);
        assert!(
            !unlock.touch(&session, "b", now),
            "another device's session"
        );
        assert!(!unlock.touch("not a session", "a", now));
        let later = now + SESSION_IDLE - Duration::from_secs(1);
        assert!(unlock.touch(&session, "a", later));
        // Activity moved the deadline.
        let later = later + SESSION_IDLE - Duration::from_secs(1);
        assert!(unlock.touch(&session, "a", later));
        assert!(!unlock.touch(&session, "a", later + SESSION_IDLE));
        assert_eq!(unlock.session_count(), 0, "expired sessions are purged");
    }

    #[test]
    fn open_sockets_keep_a_session_alive() {
        let now = Instant::now();
        let mut unlock = Unlock::default();
        let session = unlock.open("a", now);
        assert!(unlock.attach(&session, "a", now));
        assert!(unlock.attach(&session, "a", now));
        let hours = now + Duration::from_secs(5 * 60 * 60);
        assert!(unlock.touch(&session, "a", hours));
        unlock.detach(&session, hours);
        let later = hours + SESSION_IDLE * 2;
        assert!(
            unlock.touch(&session, "a", later),
            "one socket is still open"
        );
        unlock.detach(&session, later);
        // Idle time counts from the last socket closing.
        assert!(unlock.touch(&session, "a", later + SESSION_IDLE - Duration::from_secs(1)));
        assert!(!unlock.touch(&session, "a", later + SESSION_IDLE * 2));
    }

    #[test]
    fn forgetting_a_device_drops_its_sessions() {
        let now = Instant::now();
        let mut unlock = Unlock::default();
        let a = unlock.open("a", now);
        let b = unlock.open("b", now);
        unlock.issue("a", Ceremony::Login, now);
        unlock.forget("a");
        assert!(!unlock.touch(&a, "a", now));
        assert!(unlock.touch(&b, "b", now));
        assert_eq!(unlock.take("a", Ceremony::Login, now), None);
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
    }
}
