//! Tracks what a terminal's program reports about itself through OSC sequences,
//! as the desktop pane does, so that it keeps working while the window is hidden.

use serde::Serialize;

const MAX_OSC: usize = 4096;
pub const STATUS_PROBE_REPLY: &str = "\x1b]7501;?:states=idle,working,done,blocked,error\x07";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PaneActivity {
    #[default]
    #[serde(rename = "")]
    None,
    Working,
    Ready,
    Blocked,
}

impl PaneActivity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Working => "working",
            Self::Ready => "ready",
            Self::Blocked => "blocked",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    /// The program asked which states the terminal understands.
    Probe,
    Changed {
        from: PaneActivity,
        to: PaneActivity,
    },
}

#[derive(Default)]
enum Parse {
    #[default]
    Ground,
    Escape,
    Osc,
}

#[derive(Default)]
pub struct ActivityTracker {
    parse: Parse,
    osc: Vec<u8>,
    overflow: bool,
    has_program_status: bool,
    has_claude_title: bool,
    activity: PaneActivity,
}

impl ActivityTracker {
    pub fn activity(&self) -> PaneActivity {
        self.activity
    }

    /// Scans terminal output. A sequence split across reads is carried over.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Effect> {
        let mut effects = Vec::new();
        for &byte in bytes {
            match self.parse {
                Parse::Ground => {
                    if byte == 0x1b {
                        self.parse = Parse::Escape;
                    }
                }
                Parse::Escape => {
                    self.parse = match byte {
                        b']' => {
                            self.osc.clear();
                            self.overflow = false;
                            Parse::Osc
                        }
                        0x1b => Parse::Escape,
                        _ => Parse::Ground,
                    };
                }
                Parse::Osc => match byte {
                    0x07 => {
                        self.dispatch(&mut effects);
                        self.parse = Parse::Ground;
                    }
                    // ESC ends the string; with `\` it is the string terminator.
                    0x1b => {
                        self.dispatch(&mut effects);
                        self.parse = Parse::Escape;
                    }
                    0x18 | 0x1a => self.parse = Parse::Ground,
                    _ if self.osc.len() >= MAX_OSC => self.overflow = true,
                    _ => self.osc.push(byte),
                },
            }
        }
        if !matches!(self.parse, Parse::Osc) {
            self.osc = Vec::new();
        }
        effects
    }

    fn dispatch(&mut self, effects: &mut Vec<Effect>) {
        if self.overflow {
            return;
        }
        let osc = std::mem::take(&mut self.osc);
        let text = String::from_utf8_lossy(&osc);
        let (code, data) = text.split_once(';').unwrap_or((&text, ""));
        let before = self.activity;
        match code {
            "7501" => {
                if data == "?" {
                    effects.push(Effect::Probe);
                } else {
                    self.program_status(data);
                }
            }
            "9" => self.progress(data),
            "133" => {
                if data == "A" || data.starts_with("A;") {
                    self.clear();
                }
            }
            "0" | "2" => self.title(data),
            _ => {}
        }
        if self.activity != before {
            effects.push(Effect::Changed {
                from: before,
                to: self.activity,
            });
        }
    }

    fn program_status(&mut self, data: &str) {
        let fields: Vec<&str> = data.split(':').collect();
        if fields
            .iter()
            .any(|field| field.starts_with("id=") && field.len() > 3)
        {
            return;
        }
        let Some(state) = fields.iter().find_map(|field| field.strip_prefix("state=")) else {
            return;
        };
        self.activity = match state {
            "idle" | "done" => PaneActivity::Ready,
            "working" => PaneActivity::Working,
            "blocked" => PaneActivity::Blocked,
            "error" | "clear" => PaneActivity::None,
            _ => return,
        };
        self.has_program_status = state != "clear";
    }

    fn progress(&mut self, data: &str) {
        let Some(rest) = data.strip_prefix("4;") else {
            return;
        };
        let (state, value) = match rest.split_once(';') {
            Some((state, value)) => (state, Some(value)),
            None => (rest, None),
        };
        let valid_state = matches!(state, "0" | "1" | "2" | "3" | "4");
        let valid_value =
            value.is_none_or(|value| value.len() <= 3 && value.bytes().all(|b| b.is_ascii_digit()));
        if !valid_state || !valid_value || self.has_program_status {
            return;
        }
        self.activity = if matches!(state, "1" | "3") {
            PaneActivity::Working
        } else {
            PaneActivity::None
        };
    }

    fn title(&mut self, title: &str) {
        if is_cmd_title(title) {
            self.clear();
            return;
        }
        if self.has_program_status {
            return;
        }
        // The Claude title still reports progress if its status probe timed out.
        let spinner = claude_spinner(title);
        if title == "Claude Code" || spinner.is_some_and(|(_, rest)| rest == "Claude Code") {
            self.has_claude_title = true;
        }
        if let Some((symbol, _)) = spinner
            && self.has_claude_title
        {
            self.activity = if symbol == '✳' {
                PaneActivity::Ready
            } else {
                PaneActivity::Working
            };
        }
    }

    fn clear(&mut self) {
        self.has_program_status = false;
        self.has_claude_title = false;
        self.activity = PaneActivity::None;
    }
}

fn is_cmd_title(title: &str) -> bool {
    let lower = title.to_lowercase();
    lower == "cmd.exe" || lower.ends_with("\\cmd.exe") || lower.ends_with("/cmd.exe")
}

/// Splits `✳ Claude Code` style titles into the leading symbol and the rest.
fn claude_spinner(title: &str) -> Option<(char, &str)> {
    let mut chars = title.chars();
    let symbol = chars.next().filter(|c| "✳◐◑◓◒".contains(*c))?;
    let rest = chars.as_str();
    let rest = rest.strip_prefix('\u{fe0f}').unwrap_or(rest);
    let trimmed = rest.trim_start();
    (trimmed.len() < rest.len() && !trimmed.is_empty()).then_some((symbol, trimmed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changes(effects: &[Effect]) -> Vec<(PaneActivity, PaneActivity)> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Changed { from, to } => Some((*from, *to)),
                Effect::Probe => None,
            })
            .collect()
    }

    #[test]
    fn program_status_with_both_terminators() {
        let mut tracker = ActivityTracker::default();
        let effects = tracker.feed(b"text\x1b]7501;state=working\x07more");
        assert_eq!(
            changes(&effects),
            [(PaneActivity::None, PaneActivity::Working)]
        );
        let effects = tracker.feed(b"\x1b]7501;state=blocked\x1b\\");
        assert_eq!(
            changes(&effects),
            [(PaneActivity::Working, PaneActivity::Blocked)]
        );
        tracker.feed(b"\x1b]7501;state=done\x07");
        assert_eq!(tracker.activity(), PaneActivity::Ready);
        tracker.feed(b"\x1b]7501;state=idle\x07");
        assert_eq!(tracker.activity(), PaneActivity::Ready);
        tracker.feed(b"\x1b]7501;state=error\x07");
        assert_eq!(tracker.activity(), PaneActivity::None);
    }

    #[test]
    fn sequences_split_across_reads() {
        let mut tracker = ActivityTracker::default();
        let input = b"\x1b]7501;state=working\x1b\\";
        let mut effects = Vec::new();
        for byte in input {
            effects.extend(tracker.feed(&[*byte]));
        }
        assert_eq!(
            changes(&effects),
            [(PaneActivity::None, PaneActivity::Working)]
        );
        // ESC at the end of one read and `]` at the start of the next.
        assert!(tracker.feed(b"abc\x1b").is_empty());
        let effects = tracker.feed(b"]7501;state=blocked\x07");
        assert_eq!(
            changes(&effects),
            [(PaneActivity::Working, PaneActivity::Blocked)]
        );
        // The spinner's UTF-8 bytes include 0x9C, which is not a terminator.
        let mut tracker = ActivityTracker::default();
        let title = "\x1b]0;✳ Claude Code\x07".as_bytes();
        let (first, second) = title.split_at(6);
        assert!(tracker.feed(first).is_empty());
        tracker.feed(second);
        assert_eq!(tracker.activity(), PaneActivity::Ready);
    }

    #[test]
    fn probe_is_reported_and_ids_are_ignored() {
        let mut tracker = ActivityTracker::default();
        assert_eq!(tracker.feed(b"\x1b]7501;?\x07"), [Effect::Probe]);
        assert_eq!(tracker.feed(b"\x1b]7501;?\x1b\\"), [Effect::Probe]);
        assert!(
            tracker
                .feed(b"\x1b]7501;id=sub:state=working\x07")
                .is_empty()
        );
        assert_eq!(tracker.activity(), PaneActivity::None);
        tracker.feed(b"\x1b]7501;id=:state=working\x07");
        assert_eq!(tracker.activity(), PaneActivity::Working);
    }

    #[test]
    fn progress_only_without_program_status() {
        let mut tracker = ActivityTracker::default();
        tracker.feed(b"\x1b]9;4;3\x07");
        assert_eq!(tracker.activity(), PaneActivity::Working);
        tracker.feed(b"\x1b]9;4;0;100\x07");
        assert_eq!(tracker.activity(), PaneActivity::None);
        tracker.feed(b"\x1b]9;4;1;50\x07");
        assert_eq!(tracker.activity(), PaneActivity::Working);
        tracker.feed(b"\x1b]9;notification text\x07");
        assert_eq!(tracker.activity(), PaneActivity::Working);
        tracker.feed(b"\x1b]7501;state=blocked\x07\x1b]9;4;0\x07");
        assert_eq!(tracker.activity(), PaneActivity::Blocked);
    }

    #[test]
    fn claude_titles_and_prompt_marks() {
        let mut tracker = ActivityTracker::default();
        tracker.feed("\x1b]0;◐ Something else\x07".as_bytes());
        assert_eq!(tracker.activity(), PaneActivity::None);
        tracker.feed("\x1b]0;Claude Code\x07".as_bytes());
        tracker.feed("\x1b]2;◑\u{fe0f} Fixing the bug\x07".as_bytes());
        assert_eq!(tracker.activity(), PaneActivity::Working);
        tracker.feed("\x1b]0;✳ Fixing the bug\x07".as_bytes());
        assert_eq!(tracker.activity(), PaneActivity::Ready);
        tracker.feed(b"\x1b]0;C:\\Windows\\System32\\cmd.exe\x07");
        assert_eq!(tracker.activity(), PaneActivity::None);
        tracker.feed("\x1b]0;◐ Fixing the bug\x07".as_bytes());
        assert_eq!(tracker.activity(), PaneActivity::None);

        tracker.feed(b"\x1b]7501;state=working\x07");
        tracker.feed(b"\x1b]133;A\x07");
        assert_eq!(tracker.activity(), PaneActivity::None);
        tracker.feed(b"\x1b]7501;state=working\x07\x1b]133;B\x07");
        assert_eq!(tracker.activity(), PaneActivity::Working);
    }

    #[test]
    fn folder_reports_do_not_change_activity() {
        let mut tracker = ActivityTracker::default();
        tracker.feed(b"\x1b]9;4;3\x07");
        // cmd's and PowerShell's prompts report their folder with OSC 9;9.
        assert!(tracker.feed(b"\x1b]9;9;C:\\work\\sub\x1b\\").is_empty());
        assert!(tracker.feed(b"\x1b]9;9;\"C:\\a;4;0\"\x1b\\").is_empty());
        assert!(tracker.feed(b"\x1b]7;file://pc/C:/work\x1b\\").is_empty());
        assert_eq!(tracker.activity(), PaneActivity::Working);
    }

    #[test]
    fn oversized_sequences_are_dropped() {
        let mut tracker = ActivityTracker::default();
        let mut input = b"\x1b]7501;state=working:".to_vec();
        input.extend(std::iter::repeat_n(b'x', 5000));
        input.push(0x07);
        assert!(tracker.feed(&input).is_empty());
        assert!(tracker.osc.capacity() <= MAX_OSC * 2);
        tracker.feed(b"\x1b]7501;state=working\x07");
        assert_eq!(tracker.activity(), PaneActivity::Working);
    }
}
