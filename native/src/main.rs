use std::{error::Error, ffi::OsString, io};

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

fn stays_open(arguments: &[OsString]) -> bool {
    if arguments.is_empty() {
        return false;
    }
    // The first /C or /K determines what cmd does. Later arguments belong to the command.
    for argument in arguments.iter().skip(1) {
        match argument.to_string_lossy().get(..2) {
            Some(option) if option.eq_ignore_ascii_case("/c") => return false,
            Some(option) if option.eq_ignore_ascii_case("/k") => return true,
            _ => {}
        }
    }
    true
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut system = System::new()?;
    let current_pid = Pid::from_u32(std::process::id());
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let current = system
        .process(current_pid)
        .ok_or("Missing current process")?;
    let session = current.session_id().ok_or("Missing Windows session")?;
    let app_pid = current.parent();
    let mut shells: Vec<_> = system
        .processes()
        .values()
        .filter(|shell| {
            shell.name().eq_ignore_ascii_case("cmd.exe") && shell.session_id() == Some(session)
        })
        .filter(|shell| {
            shell.parent() != app_pid
                && !shell
                    .parent()
                    .and_then(|pid| system.process(pid))
                    .is_some_and(|parent| parent.name().eq_ignore_ascii_case("cmdn.exe"))
        })
        .map(|shell| shell.pid())
        .collect();
    shells.push(current_pid);
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&shells),
        true,
        ProcessRefreshKind::nothing().with_user(UpdateKind::Always),
    );
    let owner = system
        .process(current_pid)
        .and_then(|process| process.user_id().cloned())
        .ok_or("Missing current user")?;
    shells.retain(|pid| {
        system.process(*pid).is_some_and(|shell| {
            shell.name().eq_ignore_ascii_case("cmd.exe") && shell.user_id() == Some(&owner)
        })
    });
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&shells),
        true,
        ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .with_cwd(UpdateKind::Always),
    );

    let mut folders: Vec<_> = shells
        .into_iter()
        .filter_map(|pid| system.process(pid))
        .filter(|shell| shell.name().eq_ignore_ascii_case("cmd.exe") && stays_open(shell.cmd()))
        .filter_map(|shell| shell.cwd().filter(|path| path.is_absolute()))
        .filter_map(|path| path.to_str())
        .collect();
    folders.sort_unstable();
    folders.dedup();
    serde_json::to_writer(io::stdout().lock(), &folders)?;
    Ok(())
}
