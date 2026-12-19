//! Per-terminal state shared between the output thread, the desktop commands and
//! remote viewers: recent output, remote subscribers and the size arbitration.

use serde::Serialize;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Owner {
    Desktop,
    Remote,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

/// "Last operated side wins": the PTY follows the size of whichever side the
/// user last typed into.
#[derive(Debug)]
pub struct Sizes {
    pub desktop: Size,
    pub remote: Option<Size>,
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
            remote: None,
            owner: Owner::Desktop,
            applied: size,
        }
    }

    pub fn desktop_resized(&mut self, size: Size) -> Option<SizeChange> {
        self.desktop = size;
        self.settle(self.owner)
    }

    pub fn remote_resized(&mut self, size: Size) -> Option<SizeChange> {
        self.remote = Some(size);
        self.settle(self.owner)
    }

    pub fn claim(&mut self, owner: Owner) -> Option<SizeChange> {
        self.settle(owner)
    }

    fn settle(&mut self, owner: Owner) -> Option<SizeChange> {
        let owner_changed = owner != self.owner;
        self.owner = owner;
        let target = match owner {
            Owner::Desktop => self.desktop,
            Owner::Remote => self.remote.unwrap_or(self.applied),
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

    #[test]
    fn owner_decides_the_pty_size() {
        let mut sizes = Sizes::new(size(120, 40));
        // Viewing (a remote size report) does not change the PTY.
        assert_eq!(sizes.remote_resized(size(50, 30)), None);
        assert_eq!(sizes.applied, size(120, 40));
        // Phone input claims the terminal and applies its size.
        assert_eq!(
            sizes.claim(Owner::Remote),
            Some(SizeChange {
                size: size(50, 30),
                owner: Owner::Remote,
                resized: true
            })
        );
        // Desktop resizes are stored but not applied while the phone owns it.
        assert_eq!(sizes.desktop_resized(size(130, 42)), None);
        assert_eq!(sizes.applied, size(50, 30));
        assert_eq!(
            sizes.remote_resized(size(52, 30)),
            Some(SizeChange {
                size: size(52, 30),
                owner: Owner::Remote,
                resized: true
            })
        );
        assert_eq!(sizes.claim(Owner::Remote), None);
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
        assert_eq!(sizes.remote_resized(size(40, 20)), None);
    }

    #[test]
    fn owner_change_is_reported_without_a_resize() {
        let mut sizes = Sizes::new(size(80, 24));
        // The phone claims before it reported a size: the PTY keeps its size.
        assert_eq!(
            sizes.claim(Owner::Remote),
            Some(SizeChange {
                size: size(80, 24),
                owner: Owner::Remote,
                resized: false
            })
        );
        sizes.remote_resized(size(80, 24));
        assert_eq!(
            sizes.claim(Owner::Desktop),
            Some(SizeChange {
                size: size(80, 24),
                owner: Owner::Desktop,
                resized: false
            })
        );
    }
}
