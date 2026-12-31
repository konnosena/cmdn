//! Per-terminal state shared between the output thread, the desktop commands and
//! remote viewers: recent output, remote subscribers and the size arbitration.

use super::activity::PaneActivity;

pub const RING_CAPACITY: usize = 1 << 20;
const RING_SLACK: usize = 64 << 10;

/// Recent raw output, replayed to a remote viewer when it attaches.
pub struct Ring {
    data: Vec<u8>,
    capacity: usize,
    slack: usize,
}

impl Default for Ring {
    fn default() -> Self {
        Self::new(RING_CAPACITY, RING_SLACK)
    }
}

impl Ring {
    pub fn new(capacity: usize, slack: usize) -> Self {
        Self {
            data: Vec::new(),
            capacity,
            slack,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.data.extend_from_slice(bytes);
        // Trim in batches so a busy terminal does not move the buffer on every read.
        if self.data.len() <= self.capacity + self.slack {
            return;
        }
        let excess = self.data.len() - self.capacity;
        // Cut after a line break so the replay rarely starts inside an escape sequence.
        let cut = self.data[excess..]
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(excess, |offset| excess + offset + 1);
        self.data.drain(..cut);
    }

    pub fn bytes(&self) -> &[u8] {
        &self.data
    }
}

/// Who decides the PTY size: the desktop, or one remote client by its number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Desktop,
    Remote(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

/// The smallest size a remote client may give a terminal.
pub const MIN_COLS: u16 = 20;
pub const MIN_ROWS: u16 = 5;

impl Size {
    fn at_least_minimum(self) -> Self {
        Self {
            cols: self.cols.max(MIN_COLS),
            rows: self.rows.max(MIN_ROWS),
        }
    }
}

/// "The last active device owns the width": the PTY follows the size of the
/// desktop or of the remote client that took it last. Each remote client's
/// own size is kept, so taking the terminal resizes it once.
#[derive(Debug)]
pub struct Sizes {
    pub desktop: Size,
    remote: Vec<(u64, Size)>,
    pub owner: Owner,
    pub applied: Size,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SizeChange {
    pub size: Size,
    pub owner: Owner,
    /// Whether the PTY must be resized; otherwise only the owner changed.
    pub resized: bool,
}

impl Sizes {
    pub fn new(size: Size) -> Self {
        Self {
            desktop: size,
            remote: Vec::new(),
            owner: Owner::Desktop,
            applied: size,
        }
    }

    pub fn desktop_resized(&mut self, size: Size) -> Option<SizeChange> {
        self.desktop = size;
        self.settle(self.owner)
    }

    /// A remote client's own size. It applies only while that client owns the terminal.
    pub fn remote_resized(&mut self, client: u64, size: Size) -> Option<SizeChange> {
        let size = size.at_least_minimum();
        match self.remote.iter_mut().find(|(id, _)| *id == client) {
            Some((_, saved)) => *saved = size,
            None => self.remote.push((client, size)),
        }
        self.settle(self.owner)
    }

    pub fn claim(&mut self, owner: Owner) -> Option<SizeChange> {
        self.settle(owner)
    }

    /// The client left: the desktop takes the terminal back if that client had it.
    pub fn release(&mut self, client: u64) -> Option<SizeChange> {
        self.remote.retain(|(id, _)| *id != client);
        if self.owner == Owner::Remote(client) {
            self.settle(Owner::Desktop)
        } else {
            None
        }
    }

    fn settle(&mut self, owner: Owner) -> Option<SizeChange> {
        let owner_changed = owner != self.owner;
        self.owner = owner;
        let target = match owner {
            Owner::Desktop => self.desktop,
            Owner::Remote(client) => self
                .remote
                .iter()
                .find(|(id, _)| *id == client)
                .map_or(self.applied, |(_, size)| *size),
        };
        let resized = target != self.applied;
        self.applied = target;
        (resized || owner_changed).then_some(SizeChange {
            size: target,
            owner,
            resized,
        })
    }
}

pub enum PaneEvent {
    Data(Vec<u8>),
    Size(Size),
    Exit(u32),
}

pub type Subscriber = tokio::sync::mpsc::Sender<PaneEvent>;

pub struct Shared {
    pub ring: Ring,
    pub subscribers: Vec<(u64, Subscriber)>,
    pub sizes: Sizes,
    pub activity: PaneActivity,
}

impl Shared {
    pub fn new(size: Size) -> Self {
        Self {
            ring: Ring::default(),
            subscribers: Vec::new(),
            sizes: Sizes::new(size),
            activity: PaneActivity::None,
        }
    }

    /// Sends to every remote viewer without blocking. A viewer that cannot keep
    /// up is dropped; it attaches again and replays the ring.
    pub fn broadcast(&mut self, event: impl Fn() -> PaneEvent) {
        self.subscribers
            .retain(|(_, subscriber)| subscriber.try_send(event()).is_ok());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_trims_at_a_line_break() {
        let mut ring = Ring::new(10, 4);
        ring.push(b"0123456789");
        ring.push(b"abcd");
        assert_eq!(ring.bytes(), b"0123456789abcd");
        ring.push(b"\nxy");
        // 17 bytes, 7 too many: cut after the first line break past the excess.
        assert_eq!(ring.bytes(), b"xy");
        ring.push(b"0123456789abcdef");
        // No line break after the excess: cut exactly at the capacity.
        assert_eq!(ring.bytes(), b"6789abcdef");
        assert_eq!(ring.bytes().len(), 10);
    }

    #[test]
    fn ring_keeps_whole_lines_when_possible() {
        let mut ring = Ring::new(8, 0);
        ring.push(b"line1\nline2\nline3\n");
        assert_eq!(ring.bytes(), b"line3\n");
    }

    fn size(cols: u16, rows: u16) -> Size {
        Size { cols, rows }
    }

    const PHONE: Owner = Owner::Remote(1);
    const BROWSER: Owner = Owner::Remote(2);

    #[test]
    fn owner_decides_the_pty_size() {
        let mut sizes = Sizes::new(size(120, 40));
        // A client's own size does not change the PTY until it takes the terminal.
        assert_eq!(sizes.remote_resized(1, size(50, 30)), None);
        assert_eq!(sizes.applied, size(120, 40));
        assert_eq!(
            sizes.claim(PHONE),
            Some(SizeChange {
                size: size(50, 30),
                owner: PHONE,
                resized: true
            })
        );
        // Desktop resizes are stored but not applied while the phone owns it.
        assert_eq!(sizes.desktop_resized(size(130, 42)), None);
        assert_eq!(sizes.applied, size(50, 30));
        // The owner's own resize (a rotation) applies at once.
        assert_eq!(
            sizes.remote_resized(1, size(52, 30)),
            Some(SizeChange {
                size: size(52, 30),
                owner: PHONE,
                resized: true
            })
        );
        assert_eq!(sizes.claim(PHONE), None);
        // Desktop input takes it back at the latest desktop size.
        assert_eq!(
            sizes.claim(Owner::Desktop),
            Some(SizeChange {
                size: size(130, 42),
                owner: Owner::Desktop,
                resized: true
            })
        );
        assert_eq!(sizes.claim(Owner::Desktop), None);
        assert_eq!(sizes.remote_resized(1, size(40, 20)), None);
    }

    #[test]
    fn owner_change_is_reported_without_a_resize() {
        let mut sizes = Sizes::new(size(80, 24));
        // The phone claims before it reported a size: the PTY keeps its size.
        assert_eq!(
            sizes.claim(PHONE),
            Some(SizeChange {
                size: size(80, 24),
                owner: PHONE,
                resized: false
            })
        );
        sizes.remote_resized(1, size(80, 24));
        assert_eq!(
            sizes.claim(Owner::Desktop),
            Some(SizeChange {
                size: size(80, 24),
                owner: Owner::Desktop,
                resized: false
            })
        );
    }

    #[test]
    fn the_latest_claim_wins() {
        let mut sizes = Sizes::new(size(120, 40));
        sizes.remote_resized(1, size(40, 30));
        sizes.remote_resized(2, size(160, 50));
        sizes.claim(PHONE);
        assert_eq!(
            sizes.claim(BROWSER),
            Some(SizeChange {
                size: size(160, 50),
                owner: BROWSER,
                resized: true
            })
        );
        // The phone rotates meanwhile: kept for its next claim, not applied.
        assert_eq!(sizes.remote_resized(1, size(80, 20)), None);
        assert_eq!(sizes.applied, size(160, 50));
        assert_eq!(sizes.claim(PHONE).unwrap().size, size(80, 20));
        // The browser leaving changes nothing: the phone has the terminal.
        assert_eq!(sizes.release(2), None);
        assert_eq!(sizes.owner, PHONE);
    }

    #[test]
    fn a_leaving_owner_returns_the_size_to_the_desktop() {
        let mut sizes = Sizes::new(size(120, 40));
        sizes.remote_resized(1, size(40, 30));
        sizes.claim(PHONE);
        sizes.desktop_resized(size(100, 35));
        assert_eq!(
            sizes.release(1),
            Some(SizeChange {
                size: size(100, 35),
                owner: Owner::Desktop,
                resized: true
            })
        );
        // Its size went with it: claiming again before a new report keeps the PTY as it is.
        assert_eq!(sizes.claim(PHONE).unwrap().size, size(100, 35));
    }

    #[test]
    fn a_client_size_has_a_minimum() {
        let mut sizes = Sizes::new(size(120, 40));
        sizes.remote_resized(1, size(3, 2));
        assert_eq!(sizes.claim(PHONE).unwrap().size, size(MIN_COLS, MIN_ROWS));
        sizes.remote_resized(1, size(30, 1));
        assert_eq!(sizes.applied, size(30, MIN_ROWS));
    }
}
