//! Antigravity CLI (`agy`) conversations. agy keeps each one in
//! `conversations\<id>.db`, and its title, folder and time in a row of
//! `conversation_summaries.db`. Only conversations someone typed into in agy's
//! own screen are listed: `history.jsonl` names those, while the runs other
//! programs start with `agy -p` leave no line there.

use std::{collections::HashMap, fs, fs::File, path::Path};

use rusqlite::{OptionalExtension, Row};
use serde::Deserialize;

use super::{
    Session, Stamp, Tool, clean_title, for_each_line, is_uuid, sqlite, typed_text, windows_path,
};

/// The most bytes of `history.jsonl` read.
const HISTORY_LIMIT: u64 = 64 * 1024 * 1024;

/// What was read, kept until the history or the summaries change.
pub(super) struct Cache {
    stamps: [Option<Stamp>; 3],
    conversations: Vec<Conversation>,
}

struct Conversation {
    id: String,
    title: String,
    cwd: String,
    /// Milliseconds since the epoch, or 0 when agy recorded no time.
    updated: u64,
}

/// What the history says about one conversation.
#[derive(Default)]
struct Typed {
    /// The first prompt typed that was not a slash command.
    prompt: Option<String>,
    /// The folder agy ran in when the first line was typed.
    workspace: Option<String>,
    /// When the last line was typed, in milliseconds since the epoch.
    last: u64,
}

#[derive(Default)]
struct Summary {
    title: Option<String>,
    preview: Option<String>,
    workspaces: Option<String>,
    modified: Option<String>,
    parent: Option<String>,
}

impl Summary {
    fn from_row(row: &Row) -> Self {
        Summary {
            title: sqlite::text(row, 0),
            preview: sqlite::text(row, 1),
            workspaces: sqlite::text(row, 2),
            modified: sqlite::text(row, 3),
            parent: sqlite::text(row, 4),
        }
    }
}

/// Adds the conversations under agy's folder `root` that can still be resumed.
pub(super) fn scan(
    root: &Path,
    cache: &mut Option<Cache>,
    reads: &mut usize,
    sessions: &mut Vec<Session>,
) {
    let history = root.join("history.jsonl");
    let summaries = root.join("conversation_summaries.db");
    let stamps = [
        Stamp::at(&history),
        Stamp::at(&summaries),
        Stamp::at(&sqlite::wal(&summaries)),
    ];
    if stamps[0].is_none() || stamps[1].is_none() {
        *cache = None;
        return;
    }
    if cache.as_ref().is_none_or(|cache| cache.stamps != stamps) {
        *reads += 1;
        // A database that cannot be read now is tried again next time.
        *cache = read(&history, &summaries).map(|conversations| Cache {
            stamps,
            conversations,
        });
    }
    let Some(cache) = cache else {
        return;
    };
    let folder = root.join("conversations");
    for conversation in &cache.conversations {
        // agy deletes old conversations and keeps their summaries.
        let Ok(metadata) = fs::metadata(folder.join(format!("{}.db", conversation.id))) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let updated = match conversation.updated {
            0 => Stamp::of(&metadata).map_or(0, Stamp::millis),
            time => time,
        };
        sessions.push(Session {
            tool: Tool::Agy,
            id: conversation.id.clone(),
            title: conversation.title.clone(),
            cwd: conversation.cwd.clone(),
            updated,
        });
    }
}

fn read(history: &Path, summaries: &Path) -> Option<Vec<Conversation>> {
    let typed = read_history(history)?;
    let connection = sqlite::open(summaries)?;
    let mut statement = connection
        .prepare(
            "SELECT title, preview, workspace_uris, last_modified_time, parent_conversation_id \
             FROM conversation_summaries WHERE conversation_id = ?1",
        )
        .ok()?;
    let mut conversations = Vec::new();
    for (id, typed) in typed {
        let summary = statement
            .query_row([&id], |row| Ok(Summary::from_row(row)))
            .optional()
            .ok()?
            .unwrap_or_default();
        // A sub-agent's conversation.
        if summary
            .parent
            .as_deref()
            .is_some_and(|parent| !parent.is_empty())
        {
            continue;
        }
        let title = summary
            .title
            .as_deref()
            .and_then(clean_title)
            .or_else(|| summary.preview.as_deref().and_then(clean_title))
            .or(typed.prompt);
        let cwd = summary
            .workspaces
            .as_deref()
            .and_then(first_workspace)
            .or_else(|| typed.workspace.as_deref().and_then(windows_path));
        let (Some(title), Some(cwd)) = (title, cwd) else {
            continue;
        };
        let modified = summary.modified.as_deref().and_then(parse_time);
        conversations.push(Conversation {
            id,
            title,
            cwd,
            updated: modified.unwrap_or(0).max(typed.last),
        });
    }
    Some(conversations)
}

/// The conversations the history names, by id.
fn read_history(path: &Path) -> Option<HashMap<String, Typed>> {
    #[derive(Deserialize)]
    struct Line {
        #[serde(rename = "conversationId")]
        conversation: Option<String>,
        display: Option<String>,
        timestamp: Option<f64>,
        #[serde(rename = "type")]
        kind: Option<String>,
        workspace: Option<String>,
    }

    let file = File::open(path).ok()?;
    let mut conversations: HashMap<String, Typed> = HashMap::new();
    for_each_line(file, HISTORY_LIMIT, |line| {
        let Ok(line) = serde_json::from_slice::<Line>(line) else {
            return true;
        };
        let Some(id) = line.conversation.filter(|id| is_uuid(id)) else {
            return true;
        };
        let typed = conversations.entry(id.to_ascii_lowercase()).or_default();
        if let Some(time) = line
            .timestamp
            .filter(|time| time.is_finite() && *time > 0.0)
        {
            typed.last = typed.last.max(time as u64);
        }
        if typed.workspace.is_none() {
            typed.workspace = line.workspace;
        }
        let command = line.kind.is_some()
            || line
                .display
                .as_deref()
                .is_some_and(|display| display.trim_start().starts_with('/'));
        if typed.prompt.is_none() && !command {
            typed.prompt = line.display.as_deref().and_then(typed_text);
        }
        true
    })
    .ok()?;
    Some(conversations)
}

/// The first folder of a JSON list of `file:` URIs.
fn first_workspace(json: &str) -> Option<String> {
    serde_json::from_str::<Vec<String>>(json)
        .ok()?
        .iter()
        .find_map(|uri| file_uri_path(uri))
}

/// The Windows path of a `file:` URI such as `file:///M:/work%20folder`, or
/// `file://server/share` for a network folder.
pub(super) fn file_uri_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let slash = rest.find('/')?;
    let (host, path) = rest.split_at(slash);
    let path = percent_decode(path)?;
    let path = if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        path.strip_prefix('/')?.to_owned()
    } else {
        format!(r"\\{}{}", percent_decode(host)?, path.replace('/', "\\"))
    };
    windows_path(&path)
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = text.get(index + 1..index + 3)?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// Milliseconds since the epoch of a time as Go's SQLite driver writes it,
/// such as `2026-12-15 03:48:16.1081856+00:00`. None for the zero time agy
/// leaves in a conversation that never ran.
pub(super) fn parse_time(text: &str) -> Option<u64> {
    let text = text.trim();
    let bytes = text.as_bytes();
    let number = |start: usize, end: usize| -> Option<i64> {
        let digits = text.get(start..end)?;
        digits
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| digits.parse().ok())
            .flatten()
    };
    let separators = bytes.len() >= 19
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && matches!(bytes[10], b' ' | b'T')
        && bytes[13] == b':'
        && bytes[16] == b':';
    if !separators {
        return None;
    }
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut rest = &text[19..];
    let mut millis = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        let first: String = fraction[..digits]
            .chars()
            .chain(std::iter::repeat('0'))
            .take(3)
            .collect();
        millis = first.parse::<i64>().ok()?;
        rest = &fraction[digits..];
    }
    let offset = match rest {
        "" | "Z" => 0,
        _ => {
            let sign = match rest.as_bytes()[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let valid = rest.len() == 6 && rest.as_bytes()[3] == b':';
            let hours = valid
                .then(|| rest.get(1..3)?.parse::<i64>().ok())
                .flatten()?;
            let minutes = rest.get(4..6)?.parse::<i64>().ok()?;
            sign * (hours * 60 + minutes)
        }
    };
    let seconds = days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second
        - offset * 60;
    let millis = seconds.checked_mul(1000)?.checked_add(millis)?;
    (millis > 0).then_some(millis as u64)
}

/// Days from 1970-01-01 to a date of the proleptic Gregorian calendar.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}
