use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use portable_pty::{ChildKiller, CommandBuilder, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tauri::{
    State,
    ipc::{Channel, InvokeResponseBody},
};
use winreg::{RegKey, enums::HKEY_CURRENT_USER};

use crate::{Workspace, sessions::Resume};

mod activity;
mod interrupt;
mod shared;
#[cfg(test)]
mod tests;

pub use activity::PaneActivity;
use activity::{ActivityTracker, Effect, STATUS_PROBE_REPLY};
pub use interrupt::run_helper as run_interrupt_helper;
pub use shared::{Owner, PaneEvent, Size};
use shared::{Shared, SizeChange, Subscriber};

const SHUTDOWN_POLL: Duration = Duration::from_millis(250);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
const CONSOLE_CLOSE_GRACE: Duration = Duration::from_secs(3);
// Each prompt marks itself with OSC 133;A and reports its folder with OSC 9;9,
// which Windows Terminal reads too, so that new tabs and splits can start there.
// The string avoids double quotes, which the command line would have to escape.
const POWERSHELL_PROMPT: &str = "$global:__cmdnPrompt = $function:prompt; \
    function global:prompt { ('{0}]133;A{1}' -f [char]27, [char]7) \
    + $(if ($PWD.Provider.Name -eq 'FileSystem') { '{0}]9;9;{1}{2}{1}{0}\\' -f [char]27, [char]34, $PWD.ProviderPath }) \
    + (& $global:__cmdnPrompt) }";
/// cmd's prompt reports its folder with OSC 9;9 before the visible prompt.
const CMD_FOLDER_PROMPT: &str = r"$E]9;9;$P$E\";
// Send the key-down and key-up events in ConPTY's Win32 input mode.
const CTRL_C: &str = "\x1b[67;46;3;1;8;1_\x1b[67;46;3;0;8;1_";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Shell {
    #[default]
    Cmd,
    Powershell,
    Wsl,
}

enum Input {
    Write(String),
    Resize(PtySize),
    Stop,
}

#[derive(Clone)]
struct Session {
    id: u32,
    shell: Shell,
    input: mpsc::Sender<Input>,
    killer: Arc<Mutex<Box<dyn ChildKiller + Send + Sync>>>,
    shared: Arc<Mutex<Shared>>,
}

impl Session {
    fn stop(self) {
        let _ = self.killer.lock().unwrap().kill();
        let _ = self.input.send(Input::Stop);
    }
}

/// What terminals report to the rest of cmdn, outside the desktop channel.
pub enum TerminalEvent {
    Activity {
        id: String,
        from: PaneActivity,
        to: PaneActivity,
    },
    /// The PTY size or its owner changed.
    Size {
        id: String,
        size: Size,
        owner: Owner,
    },
}

pub type Listener = Arc<dyn Fn(TerminalEvent) + Send + Sync>;

#[derive(Default)]
struct TerminalState {
    sessions: HashMap<String, Session>,
    shutting_down: bool,
    listener: Option<Listener>,
    next_subscriber: u64,
}

/// What a remote viewer receives when it attaches to a terminal.
pub struct Attached {
    pub subscriber: u64,
    pub replay: Vec<u8>,
    pub size: Size,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Activity {
    pub running: usize,
    pub wsl: usize,
}

// wsl.exe keeps its own wsl.exe child alive, and Linux programs are not
// Windows processes, so WSL terminals cannot report running programs.
fn non_wsl_shells(sessions: &[Session]) -> HashSet<Pid> {
    sessions
        .iter()
        .filter(|session| session.shell != Shell::Wsl)
        .map(|session| Pid::from_u32(session.id))
        .collect()
}

fn busy_shells(system: &System, shells: &HashSet<Pid>) -> HashSet<Pid> {
    system
        .processes()
        .values()
        .filter_map(|process| process.parent())
        .filter(|parent| shells.contains(parent) && system.process(*parent).is_some())
        .collect()
}

#[derive(Clone, Default)]
pub struct Terminals(Arc<Mutex<TerminalState>>);

impl Terminals {
    pub fn is_empty(&self) -> bool {
        self.0.lock().unwrap().sessions.is_empty()
    }

    pub fn begin_shutdown(&self) -> bool {
        let mut state = self.0.lock().unwrap();
        !std::mem::replace(&mut state.shutting_down, true)
    }

    pub fn cancel_shutdown(&self) {
        self.0.lock().unwrap().shutting_down = false;
    }

    pub fn is_shutting_down(&self) -> bool {
        self.0.lock().unwrap().shutting_down
    }

    pub fn interrupt_and_wait(&self) -> Option<usize> {
        let sessions: Vec<_> = self.0.lock().unwrap().sessions.values().cloned().collect();
        if sessions.is_empty() {
            return Some(0);
        }
        // Keep each child's handle open until its interruption has been sent.
        // A process ID cannot be reused while the original handle is alive.
        thread::scope(|scope| {
            for session in &sessions {
                scope.spawn(move || {
                    if !interrupt::send_signal(session.id) {
                        // Raw-mode applications handle Ctrl+C as a keypress.
                        let _ = session.input.send(Input::Write(CTRL_C.into()));
                    }
                });
            }
        });
        let shells = non_wsl_shells(&sessions);
        let mut system = System::new().ok()?;
        let deadline = Instant::now() + SHUTDOWN_GRACE;
        loop {
            thread::sleep(SHUTDOWN_POLL);
            system.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing(),
            );
            if system.process(Pid::from_u32(std::process::id())).is_none() {
                return None;
            }
            let busy = busy_shells(&system, &shells);
            if busy.is_empty() || Instant::now() >= deadline {
                return Some(busy.len());
            }
        }
    }

    /// Counts terminals running a program, without interrupting anything.
    pub fn activity(&self) -> Option<Activity> {
        let sessions: Vec<_> = self.0.lock().unwrap().sessions.values().cloned().collect();
        let wsl = sessions
            .iter()
            .filter(|session| session.shell == Shell::Wsl)
            .count();
        let shells = non_wsl_shells(&sessions);
        let running = if shells.is_empty() {
            0
        } else {
            let mut system = System::new().ok()?;
            system.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing(),
            );
            system.process(Pid::from_u32(std::process::id()))?;
            busy_shells(&system, &shells).len()
        };
        Some(Activity { running, wsl })
    }

    pub fn close_all(&self) {
        let sessions = std::mem::take(&mut self.0.lock().unwrap().sessions);
        for session in sessions.into_values() {
            session.stop();
        }
    }

    pub fn close_consoles_and_wait(&self) {
        {
            let state = self.0.lock().unwrap();
            for session in state.sessions.values() {
                let _ = session.input.send(Input::Stop);
            }
        }
        let deadline = Instant::now() + CONSOLE_CLOSE_GRACE;
        while !self.is_empty() && Instant::now() < deadline {
            thread::sleep(SHUTDOWN_POLL);
        }
    }

    fn close(&self, id: &str) {
        let session = self.0.lock().unwrap().sessions.remove(id);
        if let Some(session) = session {
            session.stop();
        }
    }

    /// Whether a session by that id exists.
    fn input(&self, id: &str, input: Input) -> bool {
        let state = self.0.lock().unwrap();
        let Some(session) = state.sessions.get(id) else {
            return false;
        };
        let _ = session.input.send(input);
        true
    }

    pub fn set_listener(&self, listener: Listener) {
        self.0.lock().unwrap().listener = Some(listener);
    }

    fn session(&self, id: &str) -> Option<(Session, Option<Listener>)> {
        let state = self.0.lock().unwrap();
        let session = state.sessions.get(id)?.clone();
        Some((session, state.listener.clone()))
    }

    fn arbitrate(&self, id: &str, change: impl FnOnce(&mut shared::Sizes) -> Option<SizeChange>) {
        let Some((session, listener)) = self.session(id) else {
            return;
        };
        let change = {
            let mut shared = session.shared.lock().unwrap();
            let change = change(&mut shared.sizes);
            if let Some(change) = &change
                && change.resized
            {
                let size = change.size;
                let _ = session
                    .input
                    .send(Input::Resize(pty_size(size.cols, size.rows)));
                shared.broadcast(|| PaneEvent::Size(size));
            }
            change
        };
        if let (Some(change), Some(listener)) = (change, listener) {
            listener(TerminalEvent::Size {
                id: id.into(),
                size: change.size,
                owner: change.owner,
            });
        }
    }

    /// Real user input on one side makes that side's size the PTY size.
    pub fn claim(&self, id: &str, owner: Owner) {
        self.arbitrate(id, |sizes| sizes.claim(owner));
    }

    /// The desktop's or one remote client's own size, applied while that side owns the terminal.
    pub fn resize(&self, id: &str, owner: Owner, size: Size) {
        self.arbitrate(id, |sizes| match owner {
            Owner::Desktop => sizes.desktop_resized(size),
            Owner::Remote(client) => sizes.remote_resized(client, size),
        });
    }

    /// A remote client takes the terminal at its own size, with one resize.
    pub fn take(&self, id: &str, client: u64, size: Size) {
        self.arbitrate(id, |sizes| {
            let stored = sizes.remote_resized(client, size);
            sizes.claim(Owner::Remote(client)).or(stored)
        });
    }

    /// A remote client left the terminal: the desktop gets it back if that client had it.
    pub fn release(&self, id: &str, client: u64) {
        self.arbitrate(id, |sizes| sizes.release(client));
    }

    /// A remote client disconnected: every terminal it had goes back to the desktop.
    pub fn release_client(&self, client: u64) {
        let ids: Vec<String> = self.0.lock().unwrap().sessions.keys().cloned().collect();
        for id in ids {
            self.release(&id, client);
        }
    }

    /// Returns false when there is no such terminal.
    pub fn write(&self, id: &str, data: String) -> bool {
        self.input(id, Input::Write(data))
    }

    /// Registers a remote viewer and returns the output so far, with no gap or
    /// overlap between the replay and the events sent to `subscriber`.
    pub fn attach(&self, id: &str, subscriber: Subscriber) -> Option<Attached> {
        let (session, number) = {
            let mut state = self.0.lock().unwrap();
            let session = state.sessions.get(id)?.clone();
            state.next_subscriber += 1;
            (session, state.next_subscriber)
        };
        let mut shared = session.shared.lock().unwrap();
        shared.subscribers.push((number, subscriber));
        Some(Attached {
            subscriber: number,
            replay: shared.ring.bytes().to_vec(),
            size: shared.sizes.applied,
        })
    }

    pub fn detach(&self, id: &str, subscriber: u64) {
        if let Some((session, _)) = self.session(id) {
            session
                .shared
                .lock()
                .unwrap()
                .subscribers
                .retain(|(number, _)| *number != subscriber);
        }
    }

    /// The activity each running terminal's program reports.
    pub fn activities(&self) -> HashMap<String, PaneActivity> {
        let sessions: Vec<_> = self
            .0
            .lock()
            .unwrap()
            .sessions
            .iter()
            .map(|(id, session)| (id.clone(), session.shared.clone()))
            .collect();
        sessions
            .into_iter()
            .map(|(id, shared)| (id, shared.lock().unwrap().activity))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn start(
        self,
        id: String,
        directory: PathBuf,
        system: PathBuf,
        shell: Shell,
        size: PtySize,
        output: Channel,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.start_resuming(id, directory, system, shell, None, size, output)
    }

    /// Starts a shell that first runs `resume`, when given, and stays open
    /// after it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_resuming(
        self,
        id: String,
        directory: PathBuf,
        system: PathBuf,
        shell: Shell,
        resume: Option<&Resume>,
        size: PtySize,
        output: Channel,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if self.is_shutting_down() {
            return Err("cmdn is shutting down".into());
        }
        let pair = native_pty_system().openpty(size)?;
        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;
        let mut child = pair
            .slave
            .spawn_command(shell_command(shell, &system, &directory, resume)?)?;
        drop(pair.slave);

        let (input, commands) = mpsc::channel();
        let pid = child.process_id().ok_or("Missing shell process ID")?;
        let mut startup = (shell == Shell::Wsl).then(|| input.clone());
        let answers = input.clone();
        let shared = Arc::new(Mutex::new(Shared::new(Size {
            cols: size.cols,
            rows: size.rows,
        })));
        let session = Session {
            id: pid,
            shell,
            input,
            killer: Arc::new(Mutex::new(child.clone_killer())),
            shared: shared.clone(),
        };
        let listener = {
            let mut state = self.0.lock().unwrap();
            if state.shutting_down || state.sessions.contains_key(&id) {
                session.stop();
                return Err(if state.shutting_down {
                    "cmdn is shutting down"
                } else {
                    "Terminal already exists"
                }
                .into());
            }
            state.sessions.insert(id.clone(), session);
            state.listener.clone()
        };

        let data = output.clone();
        let drain_shared = shared.clone();
        let drain_id = id.clone();
        let drain = thread::spawn(move || {
            let mut buffer = [0; 8193];
            let mut chunks = 0;
            let mut tracker = ActivityTracker::default();
            while let Ok(length) = reader.read(&mut buffer[1..]) {
                if length == 0 {
                    break;
                }
                let mut message = buffer[..length + 1].to_vec();
                if let Some(input) = &startup {
                    chunks += 1;
                    if answer_startup_queries(&mut message, input) || chunks >= 4 {
                        startup = None;
                    }
                }
                let effects = tracker.feed(&message[1..]);
                {
                    let mut shared = drain_shared.lock().unwrap();
                    shared.ring.push(&message[1..]);
                    shared.activity = tracker.activity();
                    if !shared.subscribers.is_empty() {
                        shared.broadcast(|| PaneEvent::Data(message[1..].to_vec()));
                    }
                }
                for effect in effects {
                    match effect {
                        Effect::Probe => {
                            let _ = answers.send(Input::Write(STATUS_PROBE_REPLY.into()));
                        }
                        Effect::Changed { from, to } => {
                            if let Some(listener) = &listener {
                                listener(TerminalEvent::Activity {
                                    id: drain_id.clone(),
                                    from,
                                    to,
                                });
                            }
                        }
                    }
                }
                // Keep draining on disconnect so ConPTY can shut down without a blocked write.
                let _ = data.send(InvokeResponseBody::Raw(message));
            }
        });
        thread::spawn(move || {
            for command in commands {
                match command {
                    Input::Write(text) => {
                        let _ = writer.write_all(text.as_bytes());
                    }
                    Input::Resize(size) => {
                        let _ = pair.master.resize(size);
                    }
                    Input::Stop => break,
                }
            }
            drop(writer);
            drop(pair.master);
        });
        thread::spawn(move || {
            let code = child.wait().map(|status| status.exit_code()).unwrap_or(1);
            {
                let state = self.0.lock().unwrap();
                if let Some(session) = state.sessions.get(&id).filter(|session| session.id == pid) {
                    let _ = session.input.send(Input::Stop);
                }
            }
            // The reader must stay open while Windows delivers the console-close
            // notification and the attached programs write their last output.
            let _ = drain.join();
            let exited = {
                let mut state = self.0.lock().unwrap();
                let sessions = &mut state.sessions;
                let current = sessions.get(&id).is_some_and(|session| session.id == pid);
                if current {
                    sessions.remove(&id);
                }
                current
            };
            {
                let mut shared = shared.lock().unwrap();
                shared.broadcast(|| PaneEvent::Exit(code));
                shared.subscribers.clear();
            }
            if exited {
                let mut message = vec![1];
                message.extend(code.to_le_bytes());
                let _ = output.send(InvokeResponseBody::Raw(message));
            }
        });
        Ok(())
    }
}

pub fn wsl_available(system: &Path) -> bool {
    system.join("wsl.exe").is_file()
}

/// PowerShell 7 when it is on PATH, otherwise Windows PowerShell 5.1, with the
/// name the new-tab menu shows for it.
pub fn powershell(system: &Path) -> (PathBuf, &'static str) {
    match find_on_path("pwsh.exe") {
        Some(program) => (program, "PowerShell"),
        None => (
            system.join(r"WindowsPowerShell\v1.0\powershell.exe"),
            "Windows PowerShell",
        ),
    }
}

pub(crate) fn find_on_path(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(name))
        // Store installs are app execution aliases, which only resolve when launched.
        .find(|path| fs::symlink_metadata(path).is_ok_and(|metadata| !metadata.is_dir()))
}

/// Maps `\\wsl$\<distro>\<path>` and `\\wsl.localhost\<distro>\<path>` to the distro and its Linux path.
fn wsl_location(directory: &str) -> Option<(&str, String)> {
    let rest = directory.strip_prefix(r"\\")?;
    let (host, rest) = rest.split_once('\\')?;
    if !host.eq_ignore_ascii_case("wsl$") && !host.eq_ignore_ascii_case("wsl.localhost") {
        return None;
    }
    let (distro, path) = rest.split_once('\\').unwrap_or((rest, ""));
    let path = path.trim_end_matches('\\').replace('\\', "/");
    (!distro.is_empty()).then(|| (distro, format!("/{path}")))
}

/// `\\<server>\<share>` of a network path.
fn network_share(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(r"\\")?;
    let server = rest.find('\\')?;
    let share = rest[server + 1..]
        .find('\\')
        .map_or(rest.len(), |end| server + 1 + end);
    (server > 0 && share > server + 1).then(|| &path[..share + 2])
}

/// Whether a folder a shell reported may be opened at all. Only local drives,
/// WSL and the workspace's own network share qualify: even looking at another
/// server's share would send it the user's Windows credentials.
pub(crate) fn allowed_start_directory(path: &str, folder: &Path) -> bool {
    if path.chars().any(char::is_control) || path.contains(['"', '/']) {
        return false;
    }
    let bytes = path.as_bytes();
    let drive =
        bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\';
    if (!drive && !path.starts_with(r"\\"))
        || path
            .split('\\')
            .skip(if drive { 1 } else { 2 })
            .any(|part| part == "." || part == "..")
    {
        return false;
    }
    drive
        || wsl_location(path).is_some()
        || network_share(path).is_some_and(|share| {
            network_share(&folder.to_string_lossy())
                .is_some_and(|folder| folder.eq_ignore_ascii_case(share))
        })
}

/// The folder a new shell starts in: the requested one while it is still an
/// allowed folder, otherwise the workspace folder.
fn start_directory(requested: Option<&str>, folder: PathBuf) -> PathBuf {
    requested
        .filter(|path| allowed_start_directory(path, &folder))
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .unwrap_or(folder)
}

/// The distro a WSL terminal in `directory` runs, which names its files'
/// Windows paths.
fn wsl_distro(directory: &Path) -> Option<String> {
    match wsl_location(&directory.to_string_lossy()) {
        Some((distro, _)) => Some(distro.into()),
        None => default_wsl_distro(),
    }
}

fn default_wsl_distro() -> Option<String> {
    let lxss = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Lxss")
        .ok()?;
    let id: String = lxss.get_value("DefaultDistribution").ok()?;
    let name: String = lxss
        .open_subkey(id)
        .ok()?
        .get_value("DistributionName")
        .ok()?;
    let plain = !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['\\', '/'])
        && !name.chars().any(char::is_control);
    plain.then_some(name)
}

fn shell_command(
    shell: Shell,
    system: &Path,
    directory: &Path,
    resume: Option<&Resume>,
) -> Result<CommandBuilder, Box<dyn std::error::Error>> {
    if resume.is_some() && shell != Shell::Cmd {
        return Err("Sessions resume in cmd".into());
    }
    let unc = directory.to_string_lossy().starts_with(r"\\");
    let mut command = match shell {
        Shell::Cmd => return Ok(cmd(system, directory, resume)),
        Shell::Powershell => {
            let (program, _) = powershell(system);
            let mut command = CommandBuilder::new(program);
            // PowerShell keeps its title at the prompt, so mark each prompt as
            // cmd does with its title. This wraps the profile's prompt.
            command.args(["-NoLogo", "-NoExit", "-Command", POWERSHELL_PROMPT]);
            // PowerShell accepts a UNC working directory.
            command.cwd(directory);
            command
        }
        Shell::Wsl => {
            if !wsl_available(system) {
                return Err("WSLが見つかりません".into());
            }
            let mut command = CommandBuilder::new(system.join("wsl.exe"));
            command.cwd(system);
            let path = directory.to_string_lossy();
            if let Some((distro, path)) = wsl_location(&path) {
                command.args(["-d", distro, "--cd", &path]);
            } else if unc {
                // Other network folders have no Linux path.
                command.args(["--cd", "~"]);
            } else {
                command.arg("--cd");
                command.arg(directory);
            }
            command
        }
    };
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    Ok(command)
}

/// The user's prompt, or cmd's default, after the OSC 9;9 folder report.
fn cmd_prompt(existing: Option<&str>) -> String {
    match existing.filter(|prompt| !prompt.is_empty()) {
        // Windows Terminal's guide has users add the report themselves.
        Some(prompt) if prompt.contains("]9;9;") => prompt.into(),
        Some(prompt) => format!("{CMD_FOLDER_PROMPT}{prompt}"),
        None => format!("{CMD_FOLDER_PROMPT}$P$G"),
    }
}

/// cmd in `directory`. With `resume`, cmd runs that command first and keeps
/// its prompt in the folder after the command exits. The folder is only ever
/// the working directory, never part of the command line.
fn cmd(system: &Path, directory: &Path, resume: Option<&Resume>) -> CommandBuilder {
    let mut command = CommandBuilder::new(system.join("cmd.exe"));
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    command.env("PROMPT", cmd_prompt(env::var("PROMPT").ok().as_deref()));
    if directory.to_string_lossy().starts_with(r"\\") {
        // CMD requires a temporary drive mapping for a UNC working directory.
        command.cwd(system);
        command.env(
            "CMDN_START_DIRECTORY",
            format!("\"{}\"", directory.display()),
        );
        command.args(["/D", "/V:OFF", "/K", "pushd", "%CMDN_START_DIRECTORY%"]);
        if let Some(resume) = resume {
            command.arg("&&");
            command.args(resume.args());
        }
    } else {
        command.cwd(directory);
        if let Some(resume) = resume {
            command.arg("/K");
            command.args(resume.args());
        }
    }
    command
}

/// Answers ConPTY's startup queries for a fresh terminal. wsl.exe reads VT
/// input, so a reply that arrives after it starts reaches the shell as text.
fn answer_startup_queries(message: &mut Vec<u8>, input: &mpsc::Sender<Input>) -> bool {
    let mut answered = false;
    for (query, reply) in [("\x1b[6n", "\x1b[1;1R"), ("\x1b[c", "\x1b[?1;2c")] {
        if let Some(index) = message
            .windows(query.len())
            .position(|chunk| chunk == query.as_bytes())
        {
            message.drain(index..index + query.len());
            let _ = input.send(Input::Write(reply.into()));
            answered |= query == "\x1b[6n";
        }
    }
    answered
}

pub(crate) fn pty_size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        cols: cols.clamp(1, i16::MAX as u16),
        rows: rows.clamp(1, i16::MAX as u16),
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// What the desktop learns about a shell it started.
#[derive(Serialize)]
pub struct Started {
    /// For WSL, the distro, which names the Windows paths of its Linux folders.
    distro: Option<String>,
}

/// Starts a shell for the workspace folder `directory`, in `cwd` instead
/// while that is still an allowed folder. With `resume`, a cmd that first
/// resumes that agent session.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn terminal_create(
    state: State<'_, Workspace>,
    id: String,
    directory: PathBuf,
    cwd: Option<String>,
    shell: Option<Shell>,
    resume: Option<Resume>,
    cols: u16,
    rows: u16,
    output: Channel,
) -> Result<Started, String> {
    let terminals = state.terminals.clone();
    let system = state.system.clone();
    let shell = shell.unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || {
        let directory = start_directory(cwd.as_deref(), directory);
        let distro = (shell == Shell::Wsl)
            .then(|| wsl_distro(&directory))
            .flatten();
        terminals
            .start_resuming(
                id,
                directory,
                system,
                shell,
                resume.as_ref(),
                pty_size(cols, rows),
                output,
            )
            .map(|()| Started { distro })
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub fn terminal_write(state: State<'_, Workspace>, id: String, data: String) {
    state.terminals.input(&id, Input::Write(data));
}

#[tauri::command]
pub fn terminal_resize(state: State<'_, Workspace>, id: String, cols: u16, rows: u16) {
    let size = pty_size(cols, rows);
    state.terminals.resize(
        &id,
        Owner::Desktop,
        Size {
            cols: size.cols,
            rows: size.rows,
        },
    );
}

/// The desktop calls this on real user input in a pane, which takes the
/// terminal back from a phone.
#[tauri::command]
pub fn terminal_claim(state: State<'_, Workspace>, id: String) {
    state.terminals.claim(&id, Owner::Desktop);
}

#[tauri::command]
pub fn terminal_close(state: State<'_, Workspace>, id: String) {
    state.terminals.close(&id);
}
