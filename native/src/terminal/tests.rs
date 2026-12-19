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
