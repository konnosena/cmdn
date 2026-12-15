use std::{
    env, fs, io,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use serde::Deserialize;
use tauri::{AppHandle, Manager};
use ureq::{
    Agent,
    tls::{RootCerts, TlsConfig, TlsProvider},
};
use windows_sys::Win32::{
    System::Threading::CREATE_NO_WINDOW,
    UI::WindowsAndMessaging::{
        IDYES, MB_ICONINFORMATION, MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_YESNO,
    },
};

use crate::{Workspace, folders, message_box, quit, shell_open};

const LATEST_RELEASE: &str = "https://api.github.com/repos/konnosena/cmdn/releases/latest";
const RELEASES_PAGE: &str = "https://github.com/konnosena/cmdn/releases/latest";
const STARTUP_DELAY: Duration = Duration::from_secs(5);
const TITLE: &str = "cmdn";
// The helper reads every path from the environment, so the script itself never needs quoting.
const INSTALL_SCRIPT: &str = r#"Wait-Process -Id $env:CMDN_UPDATE_PID -ErrorAction SilentlyContinue
$folder = $env:CMDN_UPDATE_FOLDER
Get-Process -Name OpenConsole -ErrorAction SilentlyContinue |
  Where-Object { try { $_.Path.StartsWith($folder, [StringComparison]::OrdinalIgnoreCase) } catch { $false } } |
  Wait-Process -Timeout 10 -ErrorAction SilentlyContinue
$msiexec = Join-Path $env:SystemRoot 'System32\msiexec.exe'
$installer = Start-Process -FilePath $msiexec -ArgumentList ('/i "{0}" /passive /norestart' -f $env:CMDN_UPDATE_MSI) -Wait -PassThru
if ($installer.ExitCode -ne 0 -and $installer.ExitCode -ne 3010) { exit 1 }
Remove-Item -LiteralPath $env:CMDN_UPDATE_MSI -ErrorAction SilentlyContinue
$launcher = $env:CMDN_UPDATE_LAUNCHER
Remove-Item -Path Env:CMDN_UPDATE_* -ErrorAction SilentlyContinue
Set-Location -LiteralPath $env:USERPROFILE
& $launcher --resume
"#;

static CHECKING: AtomicBool = AtomicBool::new(false);
static INSTALLER: Mutex<Option<Child>> = Mutex::new(None);

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

struct CheckGuard;

impl Drop for CheckGuard {
    fn drop(&mut self) {
        CHECKING.store(false, Ordering::Release);
    }
}

pub fn check_on_startup(app: &AppHandle) {
    let app = app.clone();
    thread::spawn(move || {
        thread::sleep(STARTUP_DELAY);
        check(&app, false);
    });
}

pub fn check_now(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || check(&app, true));
}

/// Stops a pending installer when the user cancels the quit that would have started it.
pub fn cancel() {
    if let Some(mut helper) = INSTALLER.lock().unwrap().take() {
        let _ = helper.kill();
        let _ = helper.wait();
    }
}

fn shutting_down(app: &AppHandle) -> bool {
    app.state::<Workspace>().terminals.is_shutting_down()
}

fn check(app: &AppHandle, manual: bool) {
    if shutting_down(app) || CHECKING.swap(true, Ordering::AcqRel) {
        return;
    }
    let _guard = CheckGuard;
    let current = app.package_info().version.to_string();
    let release = match fetch_release() {
        Ok(release) => release,
        Err(error) => {
            if manual {
                message_box(
                    app,
                    TITLE,
                    &format!("更新を確認できませんでした。\n{error}"),
                    MB_OK | MB_ICONWARNING,
                );
            }
            return;
        }
    };
    let latest = release
        .tag_name
        .strip_prefix('v')
        .unwrap_or(&release.tag_name);
    if !is_newer(latest, &current) {
        if manual {
            message_box(
                app,
                TITLE,
                &format!("最新版です（v{current}）"),
                MB_OK | MB_ICONINFORMATION,
            );
        }
        return;
    }
    if shutting_down(app) {
        return;
    }

    let installed = env::current_exe().is_ok_and(|path| folders::is_installed(&path));
    let question = if installed {
        format!(
            "cmdn {latest} があります（現在 {current}）。今すぐ更新しますか？\n更新すると cmdn を終了し、インストール後に起動し直します。"
        )
    } else {
        format!("cmdn {latest} があります（現在 {current}）。リリースページを開きますか？")
    };
    if message_box(app, TITLE, &question, MB_YESNO | MB_ICONQUESTION) != IDYES || shutting_down(app)
    {
        return;
    }
    if !installed {
        shell_open(release_page(&release.html_url));
        return;
    }
    if let Err(error) = install(app, &release, latest) {
        message_box(
            app,
            TITLE,
            &format!("更新できませんでした。\n{error}"),
            MB_OK | MB_ICONWARNING,
        );
    }
}

fn install(app: &AppHandle, release: &Release, version: &str) -> Result<(), String> {
    let name = arch_name(env::consts::ARCH)
        .map(|arch| installer_name(version, arch))
        .ok_or("このPCに対応するインストーラーがありません。")?;
    let asset = find_asset(&release.assets, &name)
        .ok_or_else(|| format!("{name} がリリースにありません。"))?;
    let installer = download(&asset.browser_download_url, &name)?;
    if shutting_down(app) {
        return Ok(());
    }
    let executable = env::current_exe().map_err(|error| error.to_string())?;
    let launcher = folders::install_root()
        .ok_or("インストール先が見つかりません。")?
        .join("msi-bin")
        .join("cmdn.cmd");
    let helper = start_installer(&installer, &executable, &launcher)
        .map_err(|error| format!("インストーラーを起動できませんでした。\n{error}"))?;
    if let Some(mut stale) = INSTALLER.lock().unwrap().replace(helper) {
        let _ = stale.kill();
    }
    let quit_app = app.clone();
    if app.run_on_main_thread(move || quit(&quit_app)).is_err() {
        cancel();
        return Err("cmdn を終了できませんでした。".into());
    }
    Ok(())
}

fn agent() -> Agent {
    Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .https_only(true)
        .user_agent(TITLE)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
        .into()
}

fn fetch_release() -> Result<Release, String> {
    let body = agent()
        .get(LATEST_RELEASE)
        .header("Accept", "application/vnd.github+json")
        .call()
        .and_then(|response| response.into_body().read_to_vec())
        .map_err(|error| error.to_string())?;
    parse_release(&body)
}

fn download(url: &str, name: &str) -> Result<PathBuf, String> {
    let directory = env::temp_dir().join("cmdn-update");
    let target = directory.join(name);
    let partial = directory.join(format!("{name}.part"));
    let save = || -> Result<(), Box<dyn std::error::Error>> {
        fs::create_dir_all(&directory)?;
        let response = agent().get(url).call()?;
        let mut file = fs::File::create(&partial)?;
        io::copy(&mut response.into_body().into_reader(), &mut file)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&partial, &target)?;
        Ok(())
    };
    save().map_err(|error| {
        let _ = fs::remove_file(&partial);
        format!("インストーラーをダウンロードできませんでした。\n{error}")
    })?;
    Ok(target)
}

fn start_installer(installer: &Path, executable: &Path, launcher: &Path) -> io::Result<Child> {
    let system = PathBuf::from(env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
        .join("System32");
    Command::new(system.join("WindowsPowerShell\\v1.0\\powershell.exe"))
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-EncodedCommand",
        ])
        .arg(encode_command(INSTALL_SCRIPT))
        .env("CMDN_UPDATE_PID", std::process::id().to_string())
        .env(
            "CMDN_UPDATE_FOLDER",
            executable.parent().unwrap_or(executable),
        )
        .env("CMDN_UPDATE_MSI", installer)
        .env("CMDN_UPDATE_LAUNCHER", launcher)
        .current_dir(&system)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

fn parse_release(body: &[u8]) -> Result<Release, String> {
    serde_json::from_slice(body)
        .map_err(|error| format!("リリース情報を読み取れませんでした。({error})"))
}

fn parse_version(text: &str) -> Option<[u64; 3]> {
    let mut parts = text.trim().split('.').map(|part| part.parse().ok());
    let version = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(version)
}

fn is_newer(latest: &str, current: &str) -> bool {
    matches!((parse_version(latest), parse_version(current)), (Some(latest), Some(current)) if latest > current)
}

fn arch_name(arch: &str) -> Option<&'static str> {
    match arch {
        "x86_64" => Some("x64"),
        "aarch64" => Some("arm64"),
        _ => None,
    }
}

fn installer_name(version: &str, arch: &str) -> String {
    format!("cmdn-{version}-windows-{arch}-setup.msi")
}

fn find_asset<'a>(assets: &'a [Asset], name: &str) -> Option<&'a Asset> {
    assets
        .iter()
        .find(|asset| asset.name == name && asset.browser_download_url.starts_with("https://"))
}

fn release_page(url: &str) -> &str {
    if url.starts_with("https://github.com/") {
        url
    } else {
        RELEASES_PAGE
    }
}

/// Encodes a script for PowerShell's -EncodedCommand (Base64 of UTF-16LE).
fn encode_command(script: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let value = chunk.iter().enumerate().fold(0u32, |value, (index, byte)| {
            value | u32::from(*byte) << (16 - 8 * index)
        });
        for index in 0..4 {
            encoded.push(if index <= chunk.len() {
                char::from(TABLE[(value >> (18 - 6 * index) & 63) as usize])
            } else {
                '='
            });
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASE: &str = r#"{
        "tag_name": "v1.0.3",
        "html_url": "https://github.com/konnosena/cmdn/releases/tag/v1.0.3",
        "assets": [
            {"name": "cmdn-1.0.3-windows-x64-portable.zip", "browser_download_url": "https://github.com/konnosena/cmdn/releases/download/v1.0.3/cmdn-1.0.3-windows-x64-portable.zip"},
            {"name": "cmdn-1.0.3-windows-x64-setup.msi", "browser_download_url": "https://github.com/konnosena/cmdn/releases/download/v1.0.3/cmdn-1.0.3-windows-x64-setup.msi"},
            {"name": "cmdn-1.0.3-windows-arm64-setup.msi", "browser_download_url": "http://example.com/cmdn-1.0.3-windows-arm64-setup.msi"}
        ]
    }"#;

    #[test]
    fn versions_compare_numerically() {
        assert_eq!(parse_version("1.0.2"), Some([1, 0, 2]));
        assert_eq!(parse_version("1.0"), None);
        assert_eq!(parse_version("1.0.2.1"), None);
        assert_eq!(parse_version("1.0.3-beta"), None);
        assert!(is_newer("1.0.10", "1.0.9"));
        assert!(is_newer("2.0.0", "1.9.9"));
        assert!(!is_newer("1.0.2", "1.0.2"));
        assert!(!is_newer("1.0.1", "1.0.2"));
        assert!(!is_newer("latest", "1.0.2"));
    }

    #[test]
    fn release_selects_installer_for_arch() {
        let release = parse_release(RELEASE.as_bytes()).unwrap();
        assert_eq!(release.tag_name, "v1.0.3");
        assert_eq!(arch_name("x86_64"), Some("x64"));
        assert_eq!(arch_name("aarch64"), Some("arm64"));
        assert_eq!(arch_name("x86"), None);
        let name = installer_name("1.0.3", "x64");
        assert_eq!(name, "cmdn-1.0.3-windows-x64-setup.msi");
        assert!(
            find_asset(&release.assets, &name)
                .unwrap()
                .browser_download_url
                .ends_with("/cmdn-1.0.3-windows-x64-setup.msi")
        );
        assert!(find_asset(&release.assets, &installer_name("1.0.3", "arm64")).is_none());
        assert_eq!(release_page(&release.html_url), release.html_url);
        assert_eq!(release_page("file:///C:/Windows"), RELEASES_PAGE);
        assert!(parse_release(b"{}").is_err());
    }

    #[test]
    fn command_is_utf16_base64() {
        assert_eq!(encode_command(""), "");
        assert_eq!(encode_command("a"), "YQA=");
        assert_eq!(encode_command("ab"), "YQBiAA==");
        assert_eq!(encode_command("abc"), "YQBiAGMA");
        assert_eq!(encode_command("更新"), "9GawZQ==");
    }

    #[test]
    #[ignore = "requires network access"]
    fn latest_release_is_readable() {
        let release = fetch_release().unwrap();
        let version = release.tag_name.strip_prefix('v').unwrap();
        assert!(parse_version(version).is_some());
        let name = installer_name(version, arch_name(env::consts::ARCH).unwrap());
        let asset = find_asset(&release.assets, &name).unwrap();
        println!("{} {}", release.tag_name, release.html_url);
        let installer = download(&asset.browser_download_url, &name).unwrap();
        let bytes = fs::read(&installer).unwrap();
        fs::remove_file(&installer).unwrap();
        // MSI files are OLE compound documents.
        assert!(bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]));
        println!("{} bytes", bytes.len());
    }

    #[test]
    #[ignore = "starts a PowerShell helper"]
    fn cancel_stops_pending_installer() {
        let missing = env::temp_dir().join("cmdn-update-test-missing");
        let helper = start_installer(&missing, &missing, &missing).unwrap();
        INSTALLER.lock().unwrap().replace(helper);
        thread::sleep(Duration::from_secs(1));
        let pid = INSTALLER.lock().unwrap().as_ref().unwrap().id();
        assert!(
            INSTALLER
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .try_wait()
                .unwrap()
                .is_none()
        );
        cancel();
        assert!(INSTALLER.lock().unwrap().is_none());
        let mut system = sysinfo::System::new().unwrap();
        system.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::All,
            true,
            sysinfo::ProcessRefreshKind::nothing(),
        );
        assert!(system.process(sysinfo::Pid::from_u32(pid)).is_none());
    }
}
