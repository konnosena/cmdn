//! Opens an elevated shell in its own window through UAC. cmdn's terminals run
//! in a non-elevated ConPTY, so an elevated shell cannot live inside a tab.

use std::{path::Path, ptr};

use tauri::State;
use windows_sys::Win32::{
    Foundation::GetLastError,
    UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
};

use crate::{
    Workspace,
    terminal::{Shell, powershell},
};

const ERROR_CANCELLED: u32 = 1223;
/// ShellExecuteW reports success with a value above 32.
const SHELL_EXECUTE_SUCCESS: usize = 32;

/// The command line that moves an elevated shell into `directory`. lpDirectory
/// is not reliable for elevated processes, so the shell changes directory itself.
fn elevated_parameters(shell: Shell, directory: &str) -> Option<String> {
    let directory = directory.replace('/', "\\");
    // `"` cannot be in a Windows path, and a control character is never a folder.
    if directory.is_empty() || directory.contains('"') || directory.chars().any(char::is_control) {
        return None;
    }
    match shell {
        Shell::Cmd => {
            let change = if directory.starts_with(r"\\") {
                "pushd"
            } else {
                "cd /d"
            };
            Some(format!(r#"/k {change} "{directory}""#))
        }
        Shell::Powershell => {
            // PowerShell treats typographic quotes as single quotes too.
            let quoted: String = directory
                .chars()
                .flat_map(|c| {
                    let repeat =
                        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}') {
                            2
                        } else {
                            1
                        };
                    std::iter::repeat_n(c, repeat)
                })
                .collect();
            Some(format!(
                "-NoExit -Command Set-Location -LiteralPath '{quoted}'"
            ))
        }
        Shell::Wsl => None,
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn run_elevated(program: &Path, parameters: &str) -> Result<(), String> {
    let verb = wide("runas");
    let program = wide(&program.to_string_lossy());
    let parameters = wide(parameters);
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            verb.as_ptr(),
            program.as_ptr(),
            parameters.as_ptr(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if result as usize > SHELL_EXECUTE_SUCCESS {
        return Ok(());
    }
    // Declining the UAC prompt is not an error.
    if unsafe { GetLastError() } == ERROR_CANCELLED {
        return Ok(());
    }
    Err("管理者として開けませんでした。".into())
}

#[tauri::command]
pub async fn open_elevated(
    state: State<'_, Workspace>,
    shell: Shell,
    directory: String,
) -> Result<(), String> {
    let program = match shell {
        Shell::Cmd => state.system.join("cmd.exe"),
        Shell::Powershell => powershell(&state.system).0,
        Shell::Wsl => return Err("WSL は管理者として開けません。".into()),
    };
    let parameters =
        elevated_parameters(shell, &directory).ok_or("フォルダーを指定できません。")?;
    tauri::async_runtime::spawn_blocking(move || run_elevated(&program, &parameters))
        .await
        .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(directory: &str) -> Option<String> {
        elevated_parameters(Shell::Cmd, directory)
    }

    fn pwsh(directory: &str) -> Option<String> {
        elevated_parameters(Shell::Powershell, directory)
    }

    #[test]
    fn cmd_changes_drive_and_directory() {
        assert_eq!(
            cmd(r"C:\Program Files\App").unwrap(),
            r#"/k cd /d "C:\Program Files\App""#
        );
        assert_eq!(cmd(r"C:\").unwrap(), r#"/k cd /d "C:\""#);
        assert_eq!(cmd("C:/a b/c").unwrap(), r#"/k cd /d "C:\a b\c""#);
        assert_eq!(cmd(r"D:\R&D\a'b").unwrap(), r#"/k cd /d "D:\R&D\a'b""#);
    }

    #[test]
    fn cmd_uses_pushd_for_unc() {
        assert_eq!(
            cmd(r"\\server\share\my dir").unwrap(),
            r#"/k pushd "\\server\share\my dir""#
        );
    }

    #[test]
    fn powershell_uses_a_literal_single_quoted_path() {
        assert_eq!(
            pwsh(r"C:\Program Files\App").unwrap(),
            r"-NoExit -Command Set-Location -LiteralPath 'C:\Program Files\App'"
        );
        assert_eq!(
            pwsh(r"C:\").unwrap(),
            r"-NoExit -Command Set-Location -LiteralPath 'C:\'"
        );
        assert_eq!(
            pwsh(r"D:\R&D\it's").unwrap(),
            r"-NoExit -Command Set-Location -LiteralPath 'D:\R&D\it''s'"
        );
        assert_eq!(
            pwsh("D:\\it\u{2019}s").unwrap(),
            "-NoExit -Command Set-Location -LiteralPath 'D:\\it\u{2019}\u{2019}s'"
        );
        assert_eq!(
            pwsh(r"\\server\share\a b").unwrap(),
            r"-NoExit -Command Set-Location -LiteralPath '\\server\share\a b'"
        );
    }

    #[test]
    fn rejects_unusable_input() {
        assert_eq!(cmd(""), None);
        assert_eq!(cmd("C:\\a\"b"), None);
        assert_eq!(pwsh("C:\\a\nb"), None);
        assert_eq!(elevated_parameters(Shell::Wsl, r"C:\"), None);
    }
}
