//! The Claude Code, Codex, Antigravity CLI and OpenCode sessions on this PC,
//! for the session list in the middle pane. Only the start and the end of each
//! transcript are read, and what was read is kept per file until its size or
//! time changes. A tool's sessions are listed only while a new cmd tab can run
//! the tool.

use std::{
    collections::{HashMap, HashSet},
    env,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use portable_pty::CommandBuilder;
use serde::{Deserialize, Serialize, de::IgnoredAny};
use serde_json::Value;

mod agy;
mod opencode;
mod sqlite;
#[cfg(test)]
mod tests;

/// The most bytes read from the start of a transcript to find its folder and
/// first prompt.
const HEAD_LIMIT: u64 = 1024 * 1024;
/// The bytes read from the end of a Claude Code transcript for its title,
/// which Claude Code appends again as the session goes on.
const TAIL_SIZE: u64 = 128 * 1024;
/// The longest title kept, in characters.
const TITLE_LENGTH: usize = 200;
/// How long the environment of new tabs, and the tools found on its PATH, are
/// reused before being read again.
const TOOLS_LIFETIME: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Tool {
    Claude,
    Codex,
    /// Antigravity CLI.
    Agy,
    OpenCode,
}

impl Tool {
    const ALL: [Tool; 4] = [Tool::Claude, Tool::Codex, Tool::Agy, Tool::OpenCode];

    pub fn program(self) -> &'static str {
        match self {
            Tool::Claude => "claude",
            Tool::Codex => "codex",
            Tool::Agy => "agy",
            Tool::OpenCode => "opencode",
        }
    }

    /// Whether `id` has the form the tool gives its session ids. Nothing else
    /// may reach a command line.
    pub fn accepts(self, id: &str) -> bool {
        match self {
            Tool::Claude | Tool::Codex | Tool::Agy => is_uuid(id),
            // `ses_` and 26 letters and digits.
            Tool::OpenCode => id.strip_prefix("ses_").is_some_and(|rest| {
                rest.len() == 26 && rest.bytes().all(|byte| byte.is_ascii_alphanumeric())
            }),
        }
    }

    /// The id as the tool's resume command takes it, if the tool accepts it.
    pub fn session_id(self, id: &str) -> Option<String> {
        self.accepts(id).then(|| match self {
            Tool::Claude | Tool::Codex | Tool::Agy => id.to_ascii_lowercase(),
            // OpenCode's ids tell upper and lower case apart.
            Tool::OpenCode => id.to_owned(),
        })
    }
}

/// A UUID, which Claude Code, Codex and agy name their sessions with.
pub fn is_uuid(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

#[derive(Deserialize)]
struct ResumeRequest {
    tool: Tool,
    id: String,
}

/// A request to resume a session, with its id checked.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "ResumeRequest")]
pub struct Resume {
    tool: Tool,
    id: String,
}

impl TryFrom<ResumeRequest> for Resume {
    type Error = &'static str;

    fn try_from(request: ResumeRequest) -> Result<Self, Self::Error> {
        Resume::new(request.tool, &request.id).ok_or("Invalid session id")
    }
}

impl Resume {
    pub fn new(tool: Tool, id: &str) -> Option<Self> {
        tool.session_id(id).map(|id| Resume { tool, id })
    }

    /// The command that resumes the session in the folder it started in.
    pub fn args(&self) -> [&str; 3] {
        match self.tool {
            Tool::Claude => ["claude", "--resume", &self.id],
            Tool::Codex => ["codex", "resume", &self.id],
            Tool::Agy => ["agy", "--conversation", &self.id],
            Tool::OpenCode => ["opencode", "--session", &self.id],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Session {
    pub tool: Tool,
    pub id: String,
    pub title: String,
    pub cwd: String,
    /// When the transcript last changed, in milliseconds since the epoch.
    pub updated: u64,
}

/// Where each tool keeps its sessions.
#[derive(Clone, Debug, Default)]
pub struct Roots {
    /// Claude Code's `projects` folder.
    pub claude: Option<PathBuf>,
    /// Codex's home folder.
    pub codex: Option<PathBuf>,
    /// agy's app data folder, `.gemini\antigravity-cli`.
    pub agy: Option<PathBuf>,
    /// OpenCode's database.
    pub opencode: Option<PathBuf>,
}

impl Roots {
    /// The folders the tools use with the environment variables `var` gives.
    pub fn from_vars(var: impl Fn(&str) -> Option<OsString>) -> Self {
        let var = |name: &str| var(name).filter(|value| !value.is_empty());
        let home = var("USERPROFILE").map(PathBuf::from);
        let folder = |variable: &str, default: &str| {
            var(variable)
                .map(PathBuf::from)
                .or_else(|| home.as_ref().map(|home| home.join(default)))
        };
        // OpenCode follows the XDG folders on Windows too. `OPENCODE_DB` is
        // a path, relative to its data folder, or `:memory:`.
        let opencode = var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|home| home.join(".local").join("share")))
            .map(|data| data.join("opencode"))
            .and_then(|data| match var("OPENCODE_DB") {
                Some(db) if db == ":memory:" => None,
                Some(db) => Some(data.join(db)),
                None => Some(data.join("opencode.db")),
            });
        Roots {
            claude: folder("CLAUDE_CONFIG_DIR", ".claude").map(|root| root.join("projects")),
            codex: folder("CODEX_HOME", ".codex"),
            // agy reads no variable for its folder.
            agy: home
                .as_ref()
                .map(|home| home.join(".gemini").join("antigravity-cli")),
            opencode,
        }
    }

    /// The folders of the tools a new cmd tab can run, from the environment
    /// such a tab gets. Read again at most every `TOOLS_LIFETIME`.
    pub fn from_env() -> Self {
        tab_roots()
    }

    /// Leaves out the tools `installed` says a new tab cannot run.
    pub fn installed(mut self, installed: impl Fn(Tool) -> bool) -> Self {
        for tool in Tool::ALL {
            if !installed(tool) {
                *self.root(tool) = None;
            }
        }
        self
    }

    fn root(&mut self, tool: Tool) -> &mut Option<PathBuf> {
        match tool {
            Tool::Claude => &mut self.claude,
            Tool::Codex => &mut self.codex,
            Tool::Agy => &mut self.agy,
            Tool::OpenCode => &mut self.opencode,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: SystemTime,
}

impl Stamp {
    fn of(metadata: &fs::Metadata) -> Option<Self> {
        Some(Stamp {
            size: metadata.len(),
            modified: metadata.modified().ok()?,
        })
    }

    fn at(path: &Path) -> Option<Self> {
        Stamp::of(&fs::metadata(path).ok()?)
    }

    fn millis(self) -> u64 {
        self.modified
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_millis() as u64)
    }
}

#[derive(Clone, Default)]
struct ClaudeInfo {
    cwd: Option<String>,
    prompt: Option<String>,
    custom_title: Option<String>,
    ai_title: Option<String>,
    summary: Option<String>,
    /// Started by `claude -p` or the SDK, which no one resumes by hand.
    scripted: bool,
}

impl ClaudeInfo {
    fn head_known(&self) -> bool {
        self.scripted || (self.cwd.is_some() && self.prompt.is_some())
    }

    fn title(&self) -> Option<&str> {
        self.custom_title
            .as_deref()
            .or(self.ai_title.as_deref())
            .or(self.summary.as_deref())
            .or(self.prompt.as_deref())
    }
}

#[derive(Clone)]
struct ClaudeFile {
    stamp: Stamp,
    /// How far the search for the folder and the first prompt got.
    head: u64,
    /// The offset after the last complete line read for titles.
    scanned: u64,
    info: ClaudeInfo,
}

#[derive(Clone, Default)]
struct CodexInfo {
    id: Option<String>,
    cwd: Option<String>,
    prompt: Option<String>,
    /// `codex exec`, a sub-agent or a review run.
    scripted: bool,
}

#[derive(Clone)]
struct CodexFile {
    stamp: Stamp,
    info: CodexInfo,
}

struct CodexIndex {
    stamp: Stamp,
    names: HashMap<String, String>,
}

/// Reads the session lists and keeps what it read for the next time.
#[derive(Default)]
pub struct Scanner {
    claude: HashMap<PathBuf, ClaudeFile>,
    codex: HashMap<PathBuf, CodexFile>,
    index: Option<CodexIndex>,
    agy: Option<agy::Cache>,
    opencode: opencode::Cache,
    /// How many transcripts and databases were read, for tests.
    reads: usize,
}

/// Whether folders exist, each looked up once per scan.
#[derive(Default)]
struct Folders(HashMap<String, bool>);

impl Folders {
    fn exists(&mut self, folder: &str) -> bool {
        *self
            .0
            .entry(folder.to_lowercase())
            .or_insert_with(|| Path::new(folder).is_dir())
    }
}

impl Scanner {
    /// Every session whose folder still exists, newest first.
    pub fn scan(&mut self, roots: &Roots) -> Vec<Session> {
        let mut sessions = Vec::new();
        let mut folders = Folders::default();
        if let Some(root) = &roots.claude {
            self.scan_claude(root, &mut sessions);
        }
        if let Some(root) = &roots.codex {
            self.scan_codex(root, &mut sessions);
        }
        match &roots.agy {
            Some(root) => agy::scan(root, &mut self.agy, &mut self.reads, &mut sessions),
            None => self.agy = None,
        }
        match &roots.opencode {
            Some(db) => self
                .opencode
                .scan(db, &mut self.reads, &mut folders, &mut sessions),
            None => self.opencode = opencode::Cache::default(),
        }
        sessions.retain(|session| folders.exists(&session.cwd));
        sessions.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
        let mut seen = HashSet::new();
        sessions.retain(|session| seen.insert((session.tool, session.id.clone())));
        sessions
    }

    fn scan_claude(&mut self, root: &Path, sessions: &mut Vec<Session>) {
        let mut previous = std::mem::take(&mut self.claude);
        for project in read_dir(root).filter(|entry| entry.1.is_dir()) {
            // Only the project folder's own .jsonl files are sessions; folders
            // inside hold sub-agent transcripts and other files.
            for (path, metadata) in read_dir(&project.0) {
                let Some(id) = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_suffix(".jsonl"))
                    .filter(|id| is_uuid(id))
                    .map(str::to_ascii_lowercase)
                else {
                    continue;
                };
                let Some(stamp) = metadata.is_file().then(|| Stamp::of(&metadata)).flatten() else {
                    continue;
                };
                let known = previous.remove(&path);
                let Some(file) = self.update_claude(&path, stamp, known) else {
                    continue;
                };
                let info = &file.info;
                if let (false, Some(cwd), Some(title)) = (info.scripted, &info.cwd, info.title()) {
                    sessions.push(Session {
                        tool: Tool::Claude,
                        id,
                        title: title.into(),
                        cwd: cwd.clone(),
                        updated: stamp.millis(),
                    });
                }
                self.claude.insert(path, file);
            }
        }
    }

    fn update_claude(
        &mut self,
        path: &Path,
        stamp: Stamp,
        known: Option<ClaudeFile>,
    ) -> Option<ClaudeFile> {
        if let Some(file) = &known
            && file.stamp == stamp
        {
            return known;
        }
        let mut handle = File::open(path).ok()?;
        self.reads += 1;
        // A transcript only grows; anything else starts over.
        let mut file = known
            .filter(|file| stamp.size >= file.scanned && stamp.modified >= file.stamp.modified)
            .unwrap_or(ClaudeFile {
                stamp,
                head: 0,
                scanned: 0,
                info: ClaudeInfo::default(),
            });
        file.stamp = stamp;
        if !file.info.head_known() && file.head < HEAD_LIMIT {
            file.head = read_claude_head(&mut handle, file.head, &mut file.info).ok()?;
        }
        let start = file.scanned.max(stamp.size.saturating_sub(TAIL_SIZE));
        file.scanned = read_lines_from(&mut handle, start, start == file.scanned, |line| {
            read_claude_title(line, &mut file.info);
            true
        })
        .unwrap_or(file.scanned);
        Some(file)
    }

    fn scan_codex(&mut self, root: &Path, sessions: &mut Vec<Session>) {
        self.update_codex_index(&root.join("session_index.jsonl"));
        let mut previous = std::mem::take(&mut self.codex);
        let mut files = Vec::new();
        collect_rollouts(&root.join("sessions"), 0, &mut files);
        let mut found = Vec::new();
        let mut unread = Vec::new();
        for (path, metadata) in files {
            let Some(stamp) = Stamp::of(&metadata) else {
                continue;
            };
            match previous.remove(&path) {
                Some(file) if file.stamp == stamp => found.push((path, file)),
                // The session's start never changes once its first prompt is in.
                Some(file) if file.info.prompt.is_some() || file.info.scripted => {
                    found.push((path, CodexFile { stamp, ..file }));
                }
                _ => unread.push((path, stamp)),
            }
        }
        self.reads += unread.len();
        found.extend(read_codex_files(unread));
        let names = self.index.as_ref().map(|index| &index.names);
        for (path, file) in found {
            let info = &file.info;
            if let (false, Some(id), Some(cwd)) = (info.scripted, &info.id, &info.cwd) {
                let name = names.and_then(|names| names.get(id)).map(String::as_str);
                if let Some(title) = name.or(info.prompt.as_deref()) {
                    sessions.push(Session {
                        tool: Tool::Codex,
                        id: id.clone(),
                        title: title.into(),
                        cwd: cwd.clone(),
                        updated: file.stamp.millis(),
                    });
                }
            }
            self.codex.insert(path, file);
        }
    }

    fn update_codex_index(&mut self, path: &Path) {
        let Some(stamp) = Stamp::at(path) else {
            self.index = None;
            return;
        };
        if self
            .index
            .as_ref()
            .is_some_and(|index| index.stamp == stamp)
        {
            return;
        }
        let mut names = HashMap::new();
        if let Ok(file) = File::open(path) {
            let _ = for_each_line(file, u64::MAX, |line| {
                #[derive(Deserialize)]
                struct Entry {
                    id: String,
                    thread_name: Option<String>,
                }
                if let Ok(entry) = serde_json::from_slice::<Entry>(line)
                    && is_uuid(&entry.id)
                {
                    // A later line for the same thread wins, an empty name included.
                    let name = entry.thread_name.as_deref().and_then(clean_title);
                    match name {
                        Some(name) => names.insert(entry.id.to_ascii_lowercase(), name),
                        None => names.remove(&entry.id.to_ascii_lowercase()),
                    };
                }
                true
            });
        }
        self.index = Some(CodexIndex { stamp, names });
    }
}

static SCANNER: LazyLock<Mutex<Scanner>> = LazyLock::new(Mutex::default);

/// Reads rollouts on a few threads: the first scan meets thousands of them.
fn read_codex_files(files: Vec<(PathBuf, Stamp)>) -> Vec<(PathBuf, CodexFile)> {
    let threads = std::thread::available_parallelism()
        .map_or(1, |count| count.get())
        .clamp(1, 4);
    if files.len() < 64 || threads == 1 {
        return files.into_iter().map(read_codex_file).collect();
    }
    let size = files.len().div_ceil(threads);
    let mut files = files.into_iter();
    let chunks: Vec<Vec<_>> = (0..threads)
        .map(|_| files.by_ref().take(size).collect())
        .collect();
    std::thread::scope(|scope| {
        let workers: Vec<_> = chunks
            .into_iter()
            .map(|chunk| scope.spawn(|| chunk.into_iter().map(read_codex_file).collect::<Vec<_>>()))
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap_or_default())
            .collect()
    })
}

fn read_codex_file((path, stamp): (PathBuf, Stamp)) -> (PathBuf, CodexFile) {
    let info = read_codex(&path).unwrap_or_default();
    (path, CodexFile { stamp, info })
}

/// The entries of a folder with their metadata, which Windows lists with the
/// names, so this costs no extra file access.
fn read_dir(folder: &Path) -> impl Iterator<Item = (PathBuf, fs::Metadata)> {
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| Some((entry.path(), entry.metadata().ok()?)))
}

/// `sessions\YYYY\MM\DD\rollout-*.jsonl`, and the `.jsonl.zst` files Codex
/// compresses older sessions into.
fn collect_rollouts(folder: &Path, depth: usize, files: &mut Vec<(PathBuf, fs::Metadata)>) {
    for (path, metadata) in read_dir(folder) {
        if metadata.is_dir() {
            if depth < 3 {
                collect_rollouts(&path, depth + 1, files);
            }
        } else if metadata.is_file()
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with("rollout-")
                        && (name.ends_with(".jsonl") || name.ends_with(".jsonl.zst"))
                })
        {
            files.push((path, metadata));
        }
    }
}

struct Lines {
    /// The bytes up to the end of the last complete line handled.
    consumed: u64,
    /// Whether reading stopped at the limit rather than the end or a match.
    limited: bool,
}

/// Calls `each` with every complete line, without its line break, until it
/// returns false or `limit` bytes are read.
fn for_each_line(
    reader: impl Read,
    limit: u64,
    mut each: impl FnMut(&[u8]) -> bool,
) -> io::Result<Lines> {
    let mut reader = BufReader::with_capacity(64 * 1024, reader.take(limit));
    let mut line = Vec::new();
    let mut consumed = 0;
    loop {
        line.clear();
        let length = reader.read_until(b'\n', &mut line)?;
        if length == 0 || line.last() != Some(&b'\n') {
            let limited = reader.get_ref().limit() == 0;
            return Ok(Lines { consumed, limited });
        }
        consumed += length as u64;
        let text = line.strip_suffix(b"\n").unwrap_or(&line);
        if !each(text.strip_suffix(b"\r").unwrap_or(text)) {
            return Ok(Lines {
                consumed,
                limited: false,
            });
        }
    }
}

/// Reads the lines from `start` to the end of the file, skipping the line
/// `start` falls in unless it is the start of a line. Returns the offset after
/// the last complete line.
fn read_lines_from(
    file: &mut File,
    start: u64,
    at_line_start: bool,
    mut each: impl FnMut(&[u8]) -> bool,
) -> io::Result<u64> {
    // From the byte before `start`, the first line read is either that line
    // break alone or the rest of a line cut in two. Both are skipped.
    let from = if at_line_start || start == 0 {
        start
    } else {
        start - 1
    };
    file.seek(SeekFrom::Start(from))?;
    let mut first = from != start;
    let lines = for_each_line(file, u64::MAX, |line| {
        if std::mem::take(&mut first) {
            return true;
        }
        each(line)
    })?;
    Ok(from + lines.consumed)
}

fn contains(line: &[u8], needle: &[u8]) -> bool {
    line.windows(needle.len()).any(|window| window == needle)
}

/// Collapses a title to one line of at most `TITLE_LENGTH` characters.
fn clean_title(text: &str) -> Option<String> {
    let mut title = String::new();
    let mut length = 0;
    for word in text.split(|c: char| c.is_whitespace() || c.is_control()) {
        if word.is_empty() {
            continue;
        }
        let word: String = word
            .chars()
            .filter(|c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
            .collect();
        if word.is_empty() {
            continue;
        }
        if !title.is_empty() {
            title.push(' ');
            length += 1;
        }
        for c in word.chars() {
            if length == TITLE_LENGTH {
                title.push('…');
                return Some(title);
            }
            title.push(c);
            length += 1;
        }
    }
    (!title.is_empty()).then_some(title)
}

/// Whether text starts with a tag such as `<command-name>` or
/// `<environment_context>`, which the tools add around what the user typed.
fn starts_with_tag(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('<') else {
        return false;
    };
    let Some(end) = rest.find('>') else {
        return false;
    };
    let name = &rest[..end];
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | ' '))
}

/// What the user typed, without the reminders Claude Code wraps around it.
fn typed_text(text: &str) -> Option<String> {
    let mut rest = text;
    let mut kept = String::new();
    while let Some(start) = rest.find("<system-reminder>") {
        kept.push_str(&rest[..start]);
        rest = rest[start..]
            .find("</system-reminder>")
            .map_or("", |end| &rest[start + end + "</system-reminder>".len()..]);
    }
    kept.push_str(rest);
    let text = kept.trim();
    if text.is_empty()
        || starts_with_tag(text)
        || text.starts_with("[Request interrupted")
        || text.starts_with("# AGENTS.md instructions")
    {
        return None;
    }
    clean_title(text)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Parts(Vec<Part>),
}

#[derive(Deserialize)]
struct Part {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
}

impl Content {
    /// The first part the user typed. A tool result is never one.
    fn typed(&self) -> Option<String> {
        match self {
            Content::Text(text) => typed_text(text),
            Content::Parts(parts) => {
                if parts
                    .iter()
                    .any(|part| part.kind.as_deref() == Some("tool_result"))
                {
                    return None;
                }
                parts
                    .iter()
                    .filter(|part| matches!(part.kind.as_deref(), Some("text" | "input_text")))
                    .find_map(|part| part.text.as_deref().and_then(typed_text))
            }
        }
    }
}

#[derive(Deserialize)]
struct ClaudeMessage {
    content: Option<Content>,
}

#[derive(Deserialize)]
struct ClaudeLine {
    #[serde(rename = "type")]
    kind: Option<String>,
    cwd: Option<String>,
    entrypoint: Option<String>,
    #[serde(rename = "isSidechain")]
    sidechain: Option<bool>,
    #[serde(rename = "isMeta")]
    meta: Option<bool>,
    #[serde(rename = "isCompactSummary")]
    compact_summary: Option<bool>,
    #[serde(rename = "isVisibleInTranscriptOnly")]
    transcript_only: Option<bool>,
    #[serde(rename = "toolUseResult")]
    tool_use_result: Option<IgnoredAny>,
    message: Option<ClaudeMessage>,
}

#[derive(Deserialize)]
struct ClaudeTitleLine {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(rename = "customTitle")]
    custom_title: Option<String>,
    #[serde(rename = "aiTitle")]
    ai_title: Option<String>,
    summary: Option<String>,
}

/// Finds the folder the session started in and the first prompt the user
/// typed in the main conversation, from the offset `from` that the last
/// search reached. Returns how far this one got.
fn read_claude_head(file: &mut File, from: u64, info: &mut ClaudeInfo) -> io::Result<u64> {
    file.seek(SeekFrom::Start(from))?;
    let lines = for_each_line(file, HEAD_LIMIT.saturating_sub(from), |line| {
        // Older versions put a summary first. Later titles come from the tail,
        // which this must not override.
        if info.summary.is_none() && contains(line, b"\"type\":\"summary\"") {
            read_claude_title(line, info);
        }
        let wanted = (info.cwd.is_none() && contains(line, b"\"cwd\""))
            || (info.prompt.is_none() && contains(line, b"\"type\":\"user\""));
        if !wanted {
            return true;
        }
        let Ok(line) = serde_json::from_slice::<ClaudeLine>(line) else {
            return true;
        };
        if !matches!(line.kind.as_deref(), Some("user" | "assistant")) {
            return true;
        }
        if line.sidechain == Some(true) {
            return true;
        }
        if info.cwd.is_none() {
            info.cwd = line.cwd.as_deref().and_then(windows_path);
        }
        if line.kind.as_deref() == Some("user") {
            if line
                .entrypoint
                .as_deref()
                .is_some_and(|entrypoint| entrypoint.starts_with("sdk"))
            {
                info.scripted = true;
                return false;
            }
            let skipped = line.meta == Some(true)
                || line.compact_summary == Some(true)
                || line.transcript_only == Some(true)
                || line.tool_use_result.is_some();
            if !skipped && info.prompt.is_none() {
                info.prompt = line
                    .message
                    .and_then(|message| message.content)
                    .and_then(|content| content.typed());
            }
        }
        !info.head_known()
    })?;
    // A line longer than what is left of the limit ends the search for good.
    Ok(if lines.limited {
        HEAD_LIMIT
    } else {
        from + lines.consumed
    })
}

/// Keeps the last custom title, AI title and summary seen.
fn read_claude_title(line: &[u8], info: &mut ClaudeInfo) {
    if !contains(line, b"\"type\":\"custom-title\"")
        && !contains(line, b"\"type\":\"ai-title\"")
        && !contains(line, b"\"type\":\"summary\"")
    {
        return;
    }
    let Ok(line) = serde_json::from_slice::<ClaudeTitleLine>(line) else {
        return;
    };
    let (slot, text) = match line.kind.as_deref() {
        Some("custom-title") => (&mut info.custom_title, line.custom_title),
        Some("ai-title") => (&mut info.ai_title, line.ai_title),
        Some("summary") => (&mut info.summary, line.summary),
        _ => return,
    };
    if let Some(title) = text.as_deref().and_then(clean_title) {
        *slot = Some(title);
    }
}

#[derive(Deserialize)]
struct CodexMetaLine {
    #[serde(rename = "type")]
    kind: Option<String>,
    payload: Option<CodexMeta>,
}

#[derive(Deserialize)]
struct CodexMeta {
    id: Option<String>,
    cwd: Option<String>,
    source: Option<Value>,
    thread_source: Option<String>,
}

#[derive(Deserialize)]
struct CodexLine {
    #[serde(rename = "type")]
    kind: Option<String>,
    payload: Option<CodexPayload>,
}

#[derive(Deserialize)]
struct CodexPayload {
    #[serde(rename = "type")]
    kind: Option<String>,
    role: Option<String>,
    content: Option<Content>,
    message: Option<Value>,
}

/// Whether a person started the session in the CLI or the app, rather than
/// `codex exec`, the MCP server, a sub-agent or a review.
fn codex_interactive(meta: &CodexMeta) -> bool {
    let source = match &meta.source {
        None | Some(Value::Null) => true,
        Some(Value::String(source)) => {
            source.eq_ignore_ascii_case("cli") || source.eq_ignore_ascii_case("vscode")
        }
        Some(_) => false,
    };
    source
        && meta
            .thread_source
            .as_deref()
            .is_none_or(|source| source == "user")
}

fn read_codex(path: &Path) -> io::Result<CodexInfo> {
    let file = File::open(path)?;
    if path.extension().is_some_and(|extension| extension == "zst") {
        read_codex_head(zstd::stream::read::Decoder::new(file)?)
    } else {
        read_codex_head(file)
    }
}

/// The session's id, folder and first prompt, from the `session_meta` line
/// that starts a rollout and the first user message after it.
fn read_codex_head(reader: impl Read) -> io::Result<CodexInfo> {
    let mut info = CodexInfo::default();
    let mut first = true;
    for_each_line(reader, HEAD_LIMIT, |line| {
        if std::mem::take(&mut first) {
            let meta = serde_json::from_slice::<CodexMetaLine>(line)
                .ok()
                .filter(|line| line.kind.as_deref() == Some("session_meta"))
                .and_then(|line| line.payload);
            let Some(meta) = meta else {
                info.scripted = true;
                return false;
            };
            info.scripted = !codex_interactive(&meta);
            info.id = meta
                .id
                .filter(|id| is_uuid(id))
                .map(|id| id.to_ascii_lowercase());
            info.cwd = meta.cwd.as_deref().and_then(windows_path);
            return !info.scripted && info.id.is_some();
        }
        if !contains(line, b"\"role\":\"user\"") && !contains(line, b"\"type\":\"user_message\"") {
            return true;
        }
        let Some(payload) = serde_json::from_slice::<CodexLine>(line)
            .ok()
            .filter(|line| matches!(line.kind.as_deref(), Some("response_item" | "event_msg")))
            .and_then(|line| line.payload)
        else {
            return true;
        };
        info.prompt = match payload.kind.as_deref() {
            Some("message") if payload.role.as_deref() == Some("user") => {
                payload.content.and_then(|content| content.typed())
            }
            Some("user_message") => match payload.message {
                Some(Value::String(message)) => typed_text(&message),
                _ => None,
            },
            _ => None,
        };
        info.prompt.is_none()
    })?;
    Ok(info)
}

/// A Windows folder path as a tab can start in it, or None for a Linux path.
fn windows_path(path: &str) -> Option<String> {
    let path = path.trim();
    let path = match path.strip_prefix(r"\\?\") {
        Some(rest) => match rest.strip_prefix(r"UNC\") {
            Some(share) => format!(r"\\{share}"),
            None => rest.into(),
        },
        None => path.into(),
    };
    let bytes = path.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    let usable = (drive || path.starts_with(r"\\")) && !path.chars().any(char::is_control);
    usable.then(|| path.replace('/', "\\"))
}

/// Finds programs the way cmd does, in a PATH with its PATHEXT.
pub struct Programs {
    path: OsString,
    extensions: String,
}

impl Programs {
    pub fn from_vars(var: impl Fn(&str) -> Option<OsString>) -> Self {
        Programs {
            path: var("PATH").unwrap_or_default(),
            extensions: var("PATHEXT")
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into()),
        }
    }

    pub fn find(&self, name: &str) -> Option<PathBuf> {
        find_program(&self.path, &self.extensions, name)
    }
}

/// The environment a new cmd tab gets, which includes changes made to the
/// user's variables since cmdn started.
fn tab_environment() -> impl Fn(&str) -> Option<OsString> {
    let environment = CommandBuilder::new("cmd.exe");
    move |name| environment.get_env(name).map(OsStr::to_os_string)
}

/// The program a new cmd tab would run for `name`.
pub fn find_tool(name: &str) -> Option<PathBuf> {
    Programs::from_vars(tab_environment()).find(name)
}

struct TabTools {
    read: Instant,
    roots: Roots,
}

static TAB_TOOLS: Mutex<Option<TabTools>> = Mutex::new(None);

/// Where the tools a new cmd tab can run keep their sessions, from the
/// environment such a tab gets. A tool missing from its PATH is left out.
fn tab_roots() -> Roots {
    let mut cached = TAB_TOOLS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(tools) = cached
        .as_ref()
        .filter(|tools| tools.read.elapsed() < TOOLS_LIFETIME)
    {
        return tools.roots.clone();
    }
    let var = tab_environment();
    let programs = Programs::from_vars(&var);
    let roots = Roots::from_vars(&var).installed(|tool| programs.find(tool.program()).is_some());
    *cached = Some(TabTools {
        read: Instant::now(),
        roots: roots.clone(),
    });
    roots
}

/// What cmd runs for `name`: the first PATH folder holding it with one of the
/// `extensions`, as cmd tries them.
fn find_program(path: &OsStr, extensions: &str, name: &str) -> Option<PathBuf> {
    env::split_paths(path)
        .filter(|directory| directory.is_absolute())
        .flat_map(|directory| {
            extensions
                .split(';')
                .filter(|extension| extension.len() > 1 && extension.starts_with('.'))
                .map(move |extension| directory.join(format!("{name}{extension}")))
                .collect::<Vec<_>>()
        })
        // Store installs are app execution aliases, which only resolve when launched.
        .find(|path| fs::symlink_metadata(path).is_ok_and(|metadata| !metadata.is_dir()))
}

/// The sessions of the tools a new tab can run, newest first: the session
/// list here, and the one the phone and the Android app ask for.
pub fn tab_sessions() -> Vec<Session> {
    let roots = Roots::from_env();
    SCANNER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .scan(&roots)
}

/// The last part of a folder, as the session list shows it.
pub fn folder_name(cwd: &str) -> &str {
    cwd.split('\\')
        .filter(|part| !part.is_empty())
        .next_back()
        .unwrap_or(cwd)
}

#[tauri::command]
pub async fn session_list() -> Result<Vec<Session>, String> {
    tauri::async_runtime::spawn_blocking(tab_sessions)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn session_tool_available(tool: Tool) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || find_tool(tool.program()).is_some())
        .await
        .map_err(|error| error.to_string())
}
