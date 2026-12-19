//! Publishes the local server to the user's tailnet with `tailscale serve`.
//! The CLI runs in the foreground inside a job object, so its configuration
//! disappears when cmdn stops it or exits for any reason.

use std::{
    collections::HashMap,
    env,
    io::{BufRead, BufReader, Read},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject, TerminateJobObject,
        },
        Threading::CREATE_NO_WINDOW,
    },
};

use super::PORT;

pub const HTTPS_PORT: u16 = 8443;
const READY_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_OUTPUT: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TailscaleState {
    Running,
    Stopped,
    Missing,
    Nohttps,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Problem {
    pub state: TailscaleState,
    pub message: String,
}

impl Problem {
    fn new(state: TailscaleState, message: impl Into<String>) -> Self {
        Self {
            state,
            message: message.into(),
        }
    }
}

/// This PC on the tailnet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    /// The MagicDNS name without the trailing dot.
    pub host: String,
    /// The Tailscale login that owns this PC.
    pub login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Status {
    backend_state: String,
    #[serde(default)]
    cert_domains: Option<Vec<String>>,
    #[serde(rename = "Self")]
    this: Option<Peer>,
    #[serde(default)]
    user: Option<HashMap<String, User>>,
}

#[derive(Deserialize)]
struct Peer {
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(rename = "UserID", default)]
    user_id: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct User {
    #[serde(default)]
    login_name: String,
}

fn stopped() -> Problem {
    Problem::new(
        TailscaleState::Stopped,
        "Tailscale に接続していません。Tailscale を起動してログインしてください。",
    )
}

pub fn parse_status(json: &[u8]) -> Result<Node, Problem> {
    let status: Status = serde_json::from_slice(json).map_err(|_| stopped())?;
    if status.backend_state != "Running" {
        return Err(stopped());
    }
    let this = status.this.ok_or_else(stopped)?;
    let host = this.dns_name.trim_end_matches('.').to_ascii_lowercase();
    let login = status
        .user
        .unwrap_or_default()
        .remove(&this.user_id.to_string())
        .map(|user| user.login_name)
        .unwrap_or_default();
    if host.is_empty() || login.is_empty() {
        return Err(stopped());
    }
    if status.cert_domains.unwrap_or_default().is_empty() {
        return Err(Problem::new(
            TailscaleState::Nohttps,
            "Tailscale の HTTPS 証明書が有効になっていません。Tailscale の管理コンソールの DNS 設定で MagicDNS と HTTPS Certificates を有効にしてください。",
        ));
    }
    Ok(Node { host, login })
}

pub fn cli() -> Option<PathBuf> {
    choose_cli(env::var_os("ProgramFiles").map(PathBuf::from), || {
        crate::terminal::find_on_path("tailscale.exe")
    })
}

/// The installed CLI first, so that a tailscale.exe earlier on PATH is not
/// preferred to it.
fn choose_cli(
    program_files: Option<PathBuf>,
    on_path: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    program_files
        .map(|folder| folder.join("Tailscale").join("tailscale.exe"))
        .filter(|path| path.is_file())
        .or_else(on_path)
}

fn missing() -> Problem {
    Problem::new(
        TailscaleState::Missing,
        "Tailscale が見つかりません。この PC に Tailscale をインストールしてください。",
    )
}

/// Finds the CLI and asks it about this PC.
pub fn probe() -> Result<(PathBuf, Node), Problem> {
    let cli = cli().ok_or_else(missing)?;
    let output = Command::new(&cli)
        .args(["status", "--json"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| missing())?;
    parse_status(&output.stdout).map(|node| (cli, node))
}

struct Job(HANDLE);

// The handle is only used for job calls, which are thread-safe.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl Job {
    fn new() -> Option<Self> {
        let handle = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if handle.is_null() {
            return None;
        }
        let job = Self(handle);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let set = unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        (set != 0).then_some(job)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// A running `tailscale serve`. Dropping it stops the process.
pub struct Serve {
    job: Job,
    stopping: Arc<AtomicBool>,
}

impl Serve {
    /// A `Serve` without a process, for tests of what happens while running.
    #[cfg(test)]
    pub fn detached() -> Self {
        Self {
            job: Job::new().unwrap(),
            stopping: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        unsafe { TerminateJobObject(self.job.0, 0) };
    }
}

impl Drop for Serve {
    fn drop(&mut self) {
        self.stop();
    }
}

enum Progress {
    Ready,
    Exited,
}

/// Starts `tailscale serve` and waits until it reports the address. `on_exit`
/// runs with the CLI's output if the process ends without `stop`.
pub fn serve(cli: &Path, on_exit: impl FnOnce(String) + Send + 'static) -> Result<Serve, String> {
    let job = Job::new().ok_or("ジョブオブジェクトを作成できませんでした。")?;
    let mut child = Command::new(cli)
        .args([
            "serve".to_string(),
            format!("--https={HTTPS_PORT}"),
            format!("http://127.0.0.1:{PORT}"),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("tailscale serve を開始できませんでした。\n{error}"))?;
    if unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) } == 0 {
        let _ = child.kill();
        let _ = child.wait();
        return Err("tailscale serve をジョブに追加できませんでした。".into());
    }

    let output = Arc::new(Mutex::new(String::new()));
    let (progress, events) = mpsc::channel();
    let readers: Vec<_> = [
        child
            .stdout
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    .map(|pipe| {
        let output = output.clone();
        let progress = progress.clone();
        thread::spawn(move || {
            for line in BufReader::new(pipe).lines() {
                let Ok(line) = line else { break };
                let line = line.trim();
                if line.starts_with("https://") || line.contains("Ctrl+C") {
                    let _ = progress.send(Progress::Ready);
                }
                let mut output = output.lock().unwrap();
                if !line.is_empty() && output.len() < MAX_OUTPUT {
                    output.push_str(line);
                    output.push('\n');
                }
            }
        })
    })
    .collect();

    let stopping = Arc::new(AtomicBool::new(false));
    let stopped = stopping.clone();
    let exit_output = output.clone();
    thread::spawn(move || {
        let _ = child.wait();
        for reader in readers {
            let _ = reader.join();
        }
        let _ = progress.send(Progress::Exited);
        if !stopped.load(Ordering::SeqCst) {
            on_exit(exit_output.lock().unwrap().trim().to_string());
        }
    });

    let serve = Serve { job, stopping };
    match events.recv_timeout(READY_TIMEOUT) {
        Ok(Progress::Ready) | Err(mpsc::RecvTimeoutError::Timeout) => Ok(serve),
        Ok(Progress::Exited) | Err(mpsc::RecvTimeoutError::Disconnected) => {
            serve.stopping.store(true, Ordering::SeqCst);
            let output = output.lock().unwrap().trim().to_string();
            Err(
                format!("tailscale serve を開始できませんでした。\n{output}")
                    .trim()
                    .to_string(),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUNNING: &str = r#"{
        "Version": "1.106.4",
        "BackendState": "Running",
        "CertDomains": ["pc.tailnet-1234.ts.net"],
        "Self": { "ID": "n1", "DNSName": "PC.tailnet-1234.ts.net.", "UserID": 11560570289194965 },
        "User": {
            "11560570289194965": { "ID": 11560570289194965, "LoginName": "me@example.com" },
            "42": { "ID": 42, "LoginName": "someone@example.com" }
        }
    }"#;

    #[test]
    fn prefers_the_installed_cli_to_path() {
        let program_files = tempfile::tempdir().unwrap();
        let on_path = || Some(PathBuf::from(r"C:\evil\tailscale.exe"));
        let folder = Some(program_files.path().to_path_buf());
        assert_eq!(choose_cli(folder.clone(), on_path), on_path());
        assert_eq!(choose_cli(None, on_path), on_path());
        let installed = program_files.path().join("Tailscale");
        std::fs::create_dir(&installed).unwrap();
        std::fs::write(installed.join("tailscale.exe"), "").unwrap();
        assert_eq!(
            choose_cli(folder, on_path),
            Some(installed.join("tailscale.exe"))
        );
        assert_eq!(choose_cli(None, || None), None);
    }

    #[test]
    fn reads_this_pc_from_the_status() {
        assert_eq!(
            parse_status(RUNNING.as_bytes()),
            Ok(Node {
                host: "pc.tailnet-1234.ts.net".into(),
                login: "me@example.com".into(),
            })
        );
    }

    #[test]
    fn reports_why_serving_is_impossible() {
        let state = |json: &str| parse_status(json.as_bytes()).unwrap_err().state;
        assert_eq!(
            state(&RUNNING.replace(r#""pc.tailnet-1234.ts.net""#, "")),
            TailscaleState::Nohttps
        );
        assert_eq!(
            state(&RUNNING.replace(r#""CertDomains": ["pc.tailnet-1234.ts.net"],"#, "")),
            TailscaleState::Nohttps
        );
        assert_eq!(
            state(&RUNNING.replace(
                r#""CertDomains": ["pc.tailnet-1234.ts.net"],"#,
                r#""CertDomains": null,"#
            )),
            TailscaleState::Nohttps
        );
        assert_eq!(
            state(&RUNNING.replace("\"Running\"", "\"NeedsLogin\"")),
            TailscaleState::Stopped
        );
        assert_eq!(
            state(r#"{"BackendState":"Stopped","Self":null,"User":null}"#),
            TailscaleState::Stopped
        );
        assert_eq!(state("failed to connect"), TailscaleState::Stopped);
    }
}
