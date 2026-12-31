use std::{
    env,
    ffi::OsString,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
};

use serde::Serialize;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use tauri::{AppHandle, Manager};
use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;

use crate::terminal::allowed_start_directory;

pub fn install_root() -> Option<PathBuf> {
    env::var_os("LOCALAPPDATA").map(|local| PathBuf::from(local).join("Programs").join("cmdn"))
}

pub fn is_installed(executable: &Path) -> bool {
    install_root().is_some_and(|install| is_installed_in(executable, &install))
}

/// Whether `executable` sits in a folder of its own directly under `root`.
pub fn is_installed_in(executable: &Path, root: &Path) -> bool {
    executable
        .parent()
        .and_then(Path::parent)
        .is_some_and(|parent| {
            parent
                .to_string_lossy()
                .eq_ignore_ascii_case(&root.to_string_lossy())
        })
}

pub fn forward_to_legacy_install() -> bool {
    let Ok(executable) = env::current_exe() else {
        return false;
    };
    if !is_installed(&executable) {
        return false;
    }

    let Ok(mut system) = System::new() else {
        return false;
    };
    let current = Pid::from_u32(std::process::id());
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let Some(session) = system
        .process(current)
        .and_then(|process| process.session_id())
    else {
        return false;
    };
    let candidates: Vec<_> = system
        .processes()
        .values()
        .filter(|process| {
            process.pid() != current
                && process.session_id() == Some(session)
                && process.name().eq_ignore_ascii_case("cmdn.exe")
        })
        .map(|process| process.pid())
        .collect();
    if candidates.is_empty() {
        return false;
    }
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&candidates),
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
    );
    candidates
        .iter()
        .filter_map(|pid| system.process(*pid)?.exe())
        .any(|path| {
            is_installed(path)
                && path
                    .with_file_name("resources")
                    .join("app")
                    .join("src")
                    .join("main.cjs")
                    .is_file()
                && Command::new(path)
                    .args(env::args_os().skip(1))
                    .spawn()
                    .is_ok()
        })
}

pub fn resolve(value: &str, base: &Path, home: &Path) -> Result<PathBuf, String> {
    let input = value.trim();
    let input = input
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(input);
    if input.is_empty() {
        return Err("Folder path is empty".into());
    }
    let path = if input == "~" {
        home.to_path_buf()
    } else if let Some(relative) = input
        .strip_prefix("~/")
        .or_else(|| input.strip_prefix("~\\"))
    {
        home.join(relative)
    } else {
        base.join(input)
    };
    // Normalize without resolving junctions, network drive aliases or other symlinks.
    let path = std::path::absolute(path).map_err(|error| error.to_string())?;
    let mut full = vec![0u16; 32768];
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    if wide[..wide.len() - 1].contains(&0) {
        return Err("Invalid folder path".into());
    }
    let length = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetFullPathNameW(
            wide.as_ptr(),
            full.len() as u32,
            full.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    } as usize;
    let path = full
        .get(..length)
        .filter(|buffer| !buffer.is_empty())
        .map(|buffer| PathBuf::from(OsString::from_wide(buffer)))
        .ok_or("Invalid folder path")?;
    if !path.is_dir() {
        return Err("Path is not a folder".into());
    }
    Ok(path.components().collect())
}

#[derive(Serialize)]
pub struct Folder {
    name: String,
    path: PathBuf,
}

#[derive(Serialize)]
pub struct Roots {
    locations: Vec<Folder>,
    drives: Vec<Folder>,
}

#[tauri::command]
pub async fn folder_roots(app: AppHandle) -> Roots {
    let paths = app.path();
    let locations = [
        ("ホーム", paths.home_dir()),
        ("デスクトップ", paths.desktop_dir()),
        ("ドキュメント", paths.document_dir()),
        ("ダウンロード", paths.download_dir()),
    ]
    .into_iter()
    .filter_map(|(name, path)| {
        path.ok().filter(|p| p.is_dir()).map(|path| Folder {
            name: name.into(),
            path,
        })
    })
    .collect();
    let mask = unsafe { GetLogicalDrives() };
    let drives = (0..26)
        .filter(|index| mask & (1 << index) != 0)
        .map(|index| {
            let name = format!("{}:", char::from(b'A' + index));
            let path = PathBuf::from(format!("{name}\\"));
            Folder { name, path }
        })
        .collect();
    Roots { locations, drives }
}

#[tauri::command]
pub async fn folder_list(directory: PathBuf) -> Result<Vec<Folder>, String> {
    let entries = fs::read_dir(directory).map_err(|error| error.to_string())?;
    Ok(entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let kind = entry.file_type().ok()?;
            let path = entry.path();
            (kind.is_dir() || (kind.is_symlink() && path.is_dir())).then(|| Folder {
                name: entry.file_name().to_string_lossy().into_owned(),
                path,
            })
        })
        .collect())
}

#[tauri::command]
pub async fn folder_resolve(
    app: AppHandle,
    directory: String,
    base: Option<PathBuf>,
) -> Result<PathBuf, String> {
    let home = app.path().home_dir().map_err(|error| error.to_string())?;
    resolve(&directory, base.as_deref().unwrap_or(&home), &home)
}

/// The trimmed name, if Windows can hold a folder called that exactly.
fn folder_name(name: &str) -> Result<&str, &'static str> {
    const INVALID: &str = "フォルダー名に使えない文字が含まれています。";
    let name = name.trim();
    if name.is_empty() {
        return Err("フォルダー名を入力してください。");
    }
    if name == "." || name == ".." {
        return Err("その名前は使えません。");
    }
    if name
        .chars()
        .any(|c| c.is_control() || r#"\/:*?"<>|"#.contains(c))
    {
        return Err(INVALID);
    }
    if name.ends_with(['.', ' ']) {
        return Err("フォルダー名の末尾に「.」や空白は使えません。");
    }
    if name.encode_utf16().count() > 255 {
        return Err("フォルダー名が長すぎます。");
    }
    // Windows treats a device name as the device even with an extension.
    let stem = name.split('.').next().unwrap_or(name);
    let stem = stem.trim_end_matches(' ').to_ascii_uppercase();
    let numbered = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|number| {
            matches!(
                number,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    if numbered || ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str()) {
        return Err("その名前は Windows で予約されているため使えません。");
    }
    Ok(name)
}

fn make_folder(parent: &str, name: &str) -> Result<PathBuf, &'static str> {
    const NO_PARENT: &str = "作成先のフォルダーがありません。";
    let name = folder_name(name)?;
    let directory = Path::new(parent);
    // The rule for folders a shell reports, with the parent as its own share, so
    // UNC folders pass. Device paths are never a folder in the tree.
    if parent.starts_with(r"\\?\")
        || parent.starts_with(r"\\.\")
        || !allowed_start_directory(parent, directory)
        || !directory.is_absolute()
        || !directory.is_dir()
    {
        return Err(NO_PARENT);
    }
    let path = directory.join(name);
    match fs::create_dir(&path) {
        Ok(()) => Ok(path),
        Err(error) => Err(match error.kind() {
            ErrorKind::AlreadyExists if path.is_dir() => "同じ名前のフォルダーがあります。",
            ErrorKind::AlreadyExists => "同じ名前のファイルがあります。",
            ErrorKind::PermissionDenied => "このフォルダーを作成する権限がありません。",
            ErrorKind::InvalidFilename => "フォルダー名かパスが長すぎます。",
            _ => "フォルダーを作成できませんでした。",
        }),
    }
}

/// Creates one folder in `parent`. Only the local window calls this: neither the
/// phone remote nor アプリから操作 has a message that reaches it.
#[tauri::command]
pub async fn create_folder(parent: String, name: String) -> Result<PathBuf, String> {
    make_folder(&parent, &name).map_err(Into::into)
}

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

#[tauri::command]
pub async fn external_folders() -> Result<Vec<PathBuf>, String> {
    find_external_folders().map_err(|error| error.to_string())
}

fn find_external_folders() -> Result<Vec<PathBuf>, Box<dyn std::error::Error>> {
    let mut system = System::new()?;
    let current_pid = Pid::from_u32(std::process::id());
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let current = system
        .process(current_pid)
        .ok_or("Missing current process")?;
    let session = current.session_id().ok_or("Missing Windows session")?;
    let mut shells: Vec<_> = system
        .processes()
        .values()
        .filter(|shell| {
            shell.name().eq_ignore_ascii_case("cmd.exe") && shell.session_id() == Some(session)
        })
        .filter(|shell| {
            shell.parent() != Some(current_pid)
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
        .map(Path::to_path_buf)
        .collect();
    folders.sort_unstable();
    folders.dedup();
    Ok(folders)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp folder of this test's own, removed afterwards.
    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let path = env::temp_dir().join(format!("cmdn-folders-{}-{name}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn text(&self) -> &str {
            self.0.to_str().unwrap()
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn creates_one_trimmed_folder_and_refuses_a_taken_name() {
        let temp = Temp::new("create");
        let made = make_folder(temp.text(), "  新しいフォルダー (2) ").unwrap();
        assert_eq!(made, temp.0.join("新しいフォルダー (2)"));
        assert!(made.is_dir());
        assert_eq!(
            make_folder(temp.text(), "新しいフォルダー (2)"),
            Err("同じ名前のフォルダーがあります。")
        );
        fs::write(temp.0.join("note"), "").unwrap();
        assert_eq!(
            make_folder(temp.text(), "NOTE"),
            Err("同じ名前のファイルがあります。")
        );
    }

    #[test]
    fn refuses_names_windows_cannot_hold() {
        let temp = Temp::new("names");
        let long = "a".repeat(256);
        for name in [
            "",
            "   ",
            ".",
            "..",
            r"a\b",
            "a/b",
            r"..\a",
            "../a",
            "c:",
            "a*",
            "a?",
            "a\"",
            "a<",
            "a>",
            "a|",
            "a\u{1}b",
            "a.",
            "a. ",
            "a..",
            "CON",
            "con",
            "prn.txt",
            "AUX .log",
            "nul",
            "COM1",
            "com9.tar.gz",
            "LPT1",
            "lpt9",
            "COM¹",
            &long,
        ] {
            assert!(make_folder(temp.text(), name).is_err(), "{name:?}");
        }
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 0);
        for name in ["CONSOLE", "COM0", "COM10", "a.CON", ".git", &long[1..]] {
            assert_eq!(folder_name(name), Ok(name), "{name:?}");
        }
    }

    #[test]
    fn needs_an_existing_absolute_parent_without_traversal() {
        let temp = Temp::new("parent");
        let file = temp.0.join("file");
        fs::write(&file, "").unwrap();
        let inner = temp.0.join("inner");
        fs::create_dir(&inner).unwrap();
        for parent in [
            temp.0.join("missing"),
            temp.0.join(r"missing\deeper"),
            file,
            inner.join(".."),
            PathBuf::from("relative"),
            PathBuf::from(format!(r"\\?\{}", temp.text())),
        ] {
            assert_eq!(
                make_folder(parent.to_str().unwrap(), "made"),
                Err("作成先のフォルダーがありません。"),
                "{parent:?}"
            );
        }
        assert!(!temp.0.join("made").exists() && !temp.0.join("missing").exists());
    }
}
