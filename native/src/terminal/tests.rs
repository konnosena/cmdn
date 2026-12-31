use super::*;
use std::{env, fs};

#[test]
#[ignore = "invoked in a separate process by the console interruption test"]
fn console_interrupt_helper() {
    std::process::exit(i32::from(!run_interrupt_helper().unwrap_or(false)));
}

struct TestTerminals(Terminals);

impl Drop for TestTerminals {
    fn drop(&mut self) {
        self.0.close_all();
    }
}

#[test]
fn shutdown_interrupts_each_terminal_and_allows_cleanup() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("worker.cjs"),
        r#"
const fs = require('node:fs');
const mode = process.argv[2];
function interrupt() {
  fs.writeFileSync(mode + '.signal', 'received');
  if (mode === 'cleanup') {
    setTimeout(() => {
      fs.writeFileSync('cleanup.finished', 'done');
      process.exit(0);
    }, 400);
  }
}
process.on('SIGINT', interrupt);
process.stdin.resume();
if (mode === 'keep-running') process.stdin.setRawMode(true);
process.stdin.on('data', data => {
  if (data.includes(3)) interrupt();
});
process.stdout.write('cmdn-worker-ready\n');
setInterval(() => {}, 100);
"#,
    )
    .unwrap();

    let test = TestTerminals(Terminals::default());
    let terminals = &test.0;
    let system = PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32");
    for mode in ["cleanup", "keep-running"] {
        let (ready, started) = mpsc::channel();
        let responder = terminals.clone();
        let output = Channel::new(move |message| {
            if let InvokeResponseBody::Raw(bytes) = message
                && let Some((&0, data)) = bytes.split_first()
            {
                if data.windows(4).any(|chunk| chunk == b"\x1b[6n") {
                    responder.input(mode, Input::Write("\x1b[1;1R".into()));
                }
                if data.windows(17).any(|chunk| chunk == b"cmdn-worker-ready") {
                    let _ = ready.send(());
                }
            }
            Ok(())
        });
        terminals
            .clone()
            .start(
                mode.into(),
                directory.path().into(),
                system.clone(),
                Shell::Cmd,
                pty_size(90, 24),
                output,
            )
            .unwrap();
        terminals.input(mode, Input::Write(format!("node worker.cjs {mode}\r")));
        started.recv_timeout(Duration::from_secs(8)).unwrap();
    }

    assert_eq!(terminals.activity(), Some(Activity { running: 2, wsl: 0 }));
    assert!(terminals.begin_shutdown());
    assert!(!terminals.begin_shutdown());
    let remaining = terminals.interrupt_and_wait();
    assert!(
        directory.path().join("cleanup.signal").is_file(),
        "The first terminal did not receive Ctrl+C; {remaining:?} remain, raw terminal received: {}",
        directory.path().join("keep-running.signal").is_file(),
    );
    assert!(directory.path().join("cleanup.finished").is_file());
    assert!(
        directory.path().join("keep-running.signal").is_file(),
        "The second terminal did not receive Ctrl+C"
    );
    assert_eq!(remaining, Some(1));
    terminals.cancel_shutdown();
    assert!(!terminals.is_shutting_down());

    terminals.close_consoles_and_wait();
    assert!(terminals.is_empty());
}

#[test]
fn maps_wsl_network_paths_to_linux_paths() {
    assert_eq!(
        wsl_location(r"\\wsl.localhost\Ubuntu\home\me\"),
        Some(("Ubuntu", "/home/me".into()))
    );
    assert_eq!(wsl_location(r"\\WSL$\Debian"), Some(("Debian", "/".into())));
    assert_eq!(wsl_location(r"\\server\share\folder"), None);
    assert_eq!(wsl_location(r"C:\Users"), None);
}

#[test]
fn cmd_prompt_reports_the_folder_before_the_visible_prompt() {
    assert_eq!(cmd_prompt(None), r"$E]9;9;$P$E\$P$G");
    assert_eq!(cmd_prompt(Some("")), r"$E]9;9;$P$E\$P$G");
    assert_eq!(cmd_prompt(Some("$P$G")), r"$E]9;9;$P$E\$P$G");
    assert_eq!(cmd_prompt(Some("$T $P$_$G ")), r"$E]9;9;$P$E\$T $P$_$G ");
    // A prompt that already reports its folder is left alone.
    assert_eq!(cmd_prompt(Some(r"$e]9;9;$P$e\$P$G")), r"$e]9;9;$P$e\$P$G");
}

#[test]
fn reported_folders_must_be_local_or_in_the_workspace_share() {
    let local = Path::new(r"C:\work");
    let share = Path::new(r"\\server\share\project");
    for path in [
        r"C:\",
        r"D:\a b\c",
        r"\\wsl.localhost\Ubuntu\home\me",
        r"\\wsl$\Debian",
    ] {
        assert!(allowed_start_directory(path, local), "{path}");
    }
    assert!(allowed_start_directory(
        r"\\SERVER\Share\project\sub",
        share
    ));
    for path in [
        r"\\server\share\project",
        r"\\other\share",
        r"\\?\C:\work",
        r"\\.\pipe\name",
        r"\\wsl.localhost\..\server\share",
        r"C:\work\..\other",
        "C:/work",
        "C:\\a\nb",
        r#"C:\a"b"#,
        "work",
        "/home/me",
        "",
    ] {
        assert!(!allowed_start_directory(path, local), "{path}");
    }
    assert!(!allowed_start_directory(r"\\server\sharex\a", share));
    assert_eq!(
        network_share(r"\\server\share\a\b"),
        Some(r"\\server\share")
    );
    assert_eq!(network_share(r"\\server\share"), Some(r"\\server\share"));
    assert_eq!(network_share(r"\\server"), None);
    assert_eq!(network_share(r"\\server\"), None);
}

#[test]
fn a_missing_reported_folder_falls_back_to_the_workspace() {
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().to_path_buf();
    let sub = folder.join("sub");
    fs::create_dir(&sub).unwrap();
    let file = folder.join("file.txt");
    fs::write(&file, "").unwrap();
    let start =
        |requested: &Path| start_directory(Some(&requested.to_string_lossy()), folder.clone());
    assert_eq!(start(&sub), sub);
    assert_eq!(start(&folder.join("gone")), folder);
    assert_eq!(start(&file), folder);
    assert_eq!(start_directory(None, folder.clone()), folder);
    // Another server is never looked at.
    assert_eq!(
        start_directory(Some(r"\\192.0.2.1\share"), folder.clone()),
        folder
    );
}

#[test]
fn cmd_and_powershell_prompts_report_their_folder() {
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().join("a b;c");
    fs::create_dir(&folder).unwrap();
    let test = TestTerminals(Terminals::default());
    let terminals = &test.0;
    let system = PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32");
    let path = folder.display().to_string();
    for (shell, report) in [
        (Shell::Cmd, format!("\x1b]9;9;{path}\x1b\\")),
        (Shell::Powershell, format!("\x1b]9;9;\"{path}\"\x1b\\")),
    ] {
        let id = format!("{shell:?}");
        let (found, reported) = mpsc::channel();
        let responder = terminals.clone();
        let terminal = id.clone();
        let output = Mutex::new(Vec::new());
        let channel = Channel::new(move |message| {
            if let InvokeResponseBody::Raw(bytes) = message
                && let Some((&0, data)) = bytes.split_first()
            {
                if data.windows(4).any(|chunk| chunk == b"\x1b[6n") {
                    responder.input(&terminal, Input::Write("\x1b[1;1R".into()));
                }
                let mut output = output.lock().unwrap();
                output.extend_from_slice(data);
                if output
                    .windows(report.len())
                    .any(|chunk| chunk == report.as_bytes())
                {
                    let _ = found.send(());
                }
            }
            Ok(())
        });
        terminals
            .clone()
            .start(
                id,
                folder.clone(),
                system.clone(),
                shell,
                pty_size(90, 24),
                channel,
            )
            .unwrap();
        reported
            .recv_timeout(Duration::from_secs(15))
            .unwrap_or_else(|_| panic!("{shell:?} did not report {path}"));
    }
}

#[test]
fn idle_shells_do_not_count_as_running_programs() {
    let directory = tempfile::tempdir().unwrap();
    let test = TestTerminals(Terminals::default());
    let terminals = &test.0;
    let system = PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32");
    let mut shells = vec![Shell::Powershell];
    if wsl_available(&system) {
        shells.push(Shell::Wsl);
    }
    for shell in shells {
        let id = format!("{shell:?}");
        let (ready, started) = mpsc::channel();
        let responder = terminals.clone();
        let terminal = id.clone();
        let output = Channel::new(move |message| {
            if let InvokeResponseBody::Raw(bytes) = message
                && let Some((&0, data)) = bytes.split_first()
            {
                if data.windows(4).any(|chunk| chunk == b"\x1b[6n") {
                    responder.input(&terminal, Input::Write("\x1b[1;1R".into()));
                }
                let _ = ready.send(());
            }
            Ok(())
        });
        terminals
            .clone()
            .start(
                id,
                directory.path().into(),
                system.clone(),
                shell,
                pty_size(90, 24),
                output,
            )
            .unwrap();
        started.recv_timeout(Duration::from_secs(15)).unwrap();
    }
    // Let each shell finish loading its profile.
    thread::sleep(Duration::from_secs(6));

    let wsl = usize::from(wsl_available(&system));
    assert_eq!(terminals.activity(), Some(Activity { running: 0, wsl }));
    assert!(terminals.begin_shutdown());
    let started = Instant::now();
    assert_eq!(terminals.interrupt_and_wait(), Some(0));
    assert!(started.elapsed() < SHUTDOWN_GRACE);
    terminals.close_consoles_and_wait();
    assert!(terminals.is_empty());
}

#[test]
fn a_resumed_session_runs_in_cmd_with_the_folder_only_as_its_working_directory() {
    use crate::sessions::{Resume, Tool};
    let system = PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32");
    let folder = tempfile::tempdir().unwrap();
    let id = "0f1e2d3c-4b5a-4968-8776-a5b4c3d2e1f0";
    let argv = |command: &CommandBuilder| -> Vec<String> {
        command.get_argv()[1..]
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    };

    let claude = Resume::new(Tool::Claude, id).unwrap();
    let command = shell_command(Shell::Cmd, &system, folder.path(), Some(&claude)).unwrap();
    assert_eq!(argv(&command), ["/K", "claude", "--resume", id]);
    assert_eq!(
        command.get_cwd().map(PathBuf::from).as_deref(),
        Some(folder.path())
    );

    // A network folder still goes through pushd, outside the command line.
    let codex = Resume::new(Tool::Codex, id).unwrap();
    let share = Path::new(r"\\server\share\work & calc");
    let command = shell_command(Shell::Cmd, &system, share, Some(&codex)).unwrap();
    assert_eq!(
        argv(&command),
        [
            "/D",
            "/V:OFF",
            "/K",
            "pushd",
            "%CMDN_START_DIRECTORY%",
            "&&",
            "codex",
            "resume",
            id
        ]
    );
    assert!(!argv(&command).iter().any(|arg| arg.contains("server")));

    let opencode = "ses_17f0a1b2c3d4AbCdEfGhIjKlMn";
    for (resume, expected) in [
        (
            Resume::new(Tool::Agy, id),
            ["/K", "agy", "--conversation", id],
        ),
        (
            Resume::new(Tool::OpenCode, opencode),
            ["/K", "opencode", "--session", opencode],
        ),
    ] {
        let command = shell_command(Shell::Cmd, &system, folder.path(), resume.as_ref()).unwrap();
        assert_eq!(argv(&command), expected);
        assert_eq!(
            command.get_cwd().map(PathBuf::from).as_deref(),
            Some(folder.path())
        );
    }

    let plain = shell_command(Shell::Cmd, &system, folder.path(), None).unwrap();
    assert!(argv(&plain).is_empty());
    assert!(shell_command(Shell::Powershell, &system, folder.path(), Some(&claude)).is_err());
}

#[test]
fn a_resumed_session_returns_to_the_prompt_in_its_folder() {
    use crate::sessions::{Resume, Tool};
    let directory = tempfile::tempdir().unwrap();
    // A stand-in for Claude Code in the folder, where cmd looks before PATH.
    fs::write(
        directory.path().join("claude.cmd"),
        "@echo off\r\necho fake-claude %*\r\n",
    )
    .unwrap();
    let system = PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32");
    let id = "0f1e2d3c-4b5a-4968-8776-a5b4c3d2e1f0";
    let resume = Resume::new(Tool::Claude, id).unwrap();
    let mut command = shell_command(Shell::Cmd, &system, directory.path(), Some(&resume)).unwrap();
    // Never reach a real claude: PATH holds only Windows, and the folder is searched.
    command.env("PATH", &system);
    command.env_remove("NoDefaultCurrentDirectoryInExePath");

    let pair = native_pty_system().openpty(pty_size(120, 30)).unwrap();
    let mut reader = pair.master.try_clone_reader().unwrap();
    let mut writer = pair.master.take_writer().unwrap();
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let folder = directory.path().to_string_lossy().into_owned();
    let (done, finished) = mpsc::channel();
    let seen = Arc::new(Mutex::new(String::new()));
    let output = seen.clone();
    thread::spawn(move || {
        let mut buffer = [0; 4096];
        while let Ok(length) = reader.read(&mut buffer) {
            if length == 0 {
                break;
            }
            let data = &buffer[..length];
            if data.windows(4).any(|chunk| chunk == b"\x1b[6n") {
                let _ = writer.write_all(b"\x1b[1;1R");
            }
            let mut seen = output.lock().unwrap();
            seen.push_str(&String::from_utf8_lossy(data));
            let ran = seen.find(&format!("fake-claude --resume {id}"));
            // cmd's prompt follows it, still in the folder.
            if ran.is_some_and(|at| seen[at..].contains(&format!("{folder}>"))) {
                let _ = done.send(());
                return;
            }
        }
    });
    let result = finished.recv_timeout(Duration::from_secs(15));
    let _ = child.kill();
    assert!(result.is_ok(), "{:?}", seen.lock().unwrap());
}
