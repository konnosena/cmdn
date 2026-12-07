use std::{
    env,
    fs::OpenOptions,
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use windows_sys::Win32::System::{
    Console::{
        AttachConsole, CTRL_C_EVENT, ENABLE_PROCESSED_INPUT, FreeConsole, GenerateConsoleCtrlEvent,
        GetConsoleMode, SetConsoleCtrlHandler,
    },
    Threading::CREATE_NO_WINDOW,
};

#[cfg(not(test))]
const INTERRUPT_ARGUMENT: &str = "--cmdn-interrupt-console";
const INTERRUPT_PID: &str = "CMDN_CONSOLE_INTERRUPT_PID";

pub fn send_signal(pid: u32) -> bool {
    let Ok(executable) = env::current_exe() else {
        return false;
    };
    let mut command = Command::new(executable);
    #[cfg(not(test))]
    command.arg(INTERRUPT_ARGUMENT);
    #[cfg(test)]
    command.args([
        "terminal::tests::console_interrupt_helper",
        "--exact",
        "--ignored",
    ]);
    let Ok(mut helper) = command
        .env(INTERRUPT_PID, pid.to_string())
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        match helper.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(_) => break,
        }
    }
    let _ = helper.kill();
    let _ = helper.wait();
    false
}

pub fn run_helper() -> Option<bool> {
    #[cfg(not(test))]
    if env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new(INTERRUPT_ARGUMENT)) {
        return None;
    }
    let pid = env::var(INTERRUPT_PID).ok()?.parse::<u32>().ok()?;
    // Attach in a helper so the app itself keeps its console handles. This
    // targets the one pseudoconsole belonging to the supplied cmd process.
    unsafe {
        FreeConsole();
        if AttachConsole(pid) == 0 {
            return Some(false);
        }
    }
    let sent = OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONIN$")
        .is_ok_and(|input| {
            let mut mode = 0;
            unsafe {
                GetConsoleMode(input.as_raw_handle(), &mut mode) != 0
                    && mode & ENABLE_PROCESSED_INPUT != 0
                    && SetConsoleCtrlHandler(None, 1) != 0
                    && GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0) != 0
            }
        });
    unsafe { FreeConsole() };
    Some(sent)
}
