//! Wait before Tauri takes its single-instance lock. Launching immediately
//! would forward --resume to the process that is about to exit.
use std::{
    env, io,
    path::{Path, PathBuf},
    process::{self, Command},
};
use windows_sys::Win32::{
    Foundation::CloseHandle,
    System::Threading::{INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, KEY_READ},
};

const WAIT: &str = "--wait-for-cmdn=";

pub fn schedule() -> io::Result<()> {
    Command::new(env::current_exe()?)
        .arg("--resume")
        .arg(format!("{WAIT}{}", process::id()))
        .spawn()?;
    Ok(())
}

fn wait_for_exit(pid: u32) {
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        // The old process may already have exited.
        if !handle.is_null() {
            WaitForSingleObject(handle, INFINITE);
            CloseHandle(handle);
        }
    }
}

fn registered_update(current: &Path) -> Option<PathBuf> {
    if !crate::folders::is_installed(current) {
        return None;
    }
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(
            r"Software\Microsoft\Windows\CurrentVersion\App Paths\cmdn.exe",
            KEY_READ,
        )
        .ok()?;
    let path = PathBuf::from(key.get_value::<String, _>("").ok()?);
    (path != current
        && path.ends_with("cmdn.exe")
        && crate::folders::is_installed(&path)
        && path.is_file())
    .then_some(path)
}

/// Return true if a newer registered installation took over the restart.
/// Portable builds and failed handoffs continue in this process.
pub fn handoff() -> bool {
    let mut args = env::args().skip(1);
    if args.next().as_deref() != Some("--resume") {
        return false;
    }
    let Some(pid) = args
        .next()
        .and_then(|s| s.strip_prefix(WAIT)?.parse::<u32>().ok())
    else {
        return false;
    };
    if pid == process::id() || pid == 0 {
        return false;
    }
    wait_for_exit(pid);
    env::current_exe()
        .ok()
        .and_then(|path| registered_update(&path))
        .is_some_and(|path| Command::new(path).arg("--resume").spawn().is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn waits_for_previous_process_and_accepts_already_exited_pid() {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        let mut child = Command::new(
            PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32/cmd.exe"),
        )
        .args(["/d", "/c", "exit"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .unwrap();
        wait_for_exit(child.id());
        // Restart depends on termination, regardless of the exit code.
        assert!(child.try_wait().unwrap().is_some());
        let pid = child.id();
        drop(child);
        wait_for_exit(pid);
    }
    #[test]
    fn resume_does_not_add_the_launcher_directory() {
        let mut launch = crate::Launch::default();
        crate::launch_request(
            &mut launch,
            None,
            &["cmdn".into(), "--resume".into(), format!("{WAIT}123")],
            "other".into(),
        );
        assert!(launch.folders.is_empty() && !launch.import);
    }
}
