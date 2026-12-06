use std::{env, fs, path::Path};

use serde::Serialize;
use serde_json::{Map, Value};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
};

const DEFAULT_HOST: &str = "{00000000-0000-0000-0000-000000000000}";
const WINDOWS_TERMINAL: &str = "{e12cff52-a866-4c77-9a90-f570a7aa2c6b}";
const WINDOWS_TERMINAL_PREVIEW: &str = "{86633f1f-6454-40ec-89ce-da4eba977ee2}";

#[derive(Serialize)]
pub struct Appearance {
    registry: Map<String, Value>,
    settings: Vec<String>,
    dark: bool,
}

pub fn read(system: &Path) -> Appearance {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let machine = RegKey::predef(HKEY_LOCAL_MACHINE);
    let mut registry = Map::new();
    let title = system.join("cmd.exe").to_string_lossy().replace('\\', "_");
    let keys = [
        r"Console".into(),
        r"Console\cmd.exe".into(),
        r"Console\%SystemRoot%_System32_cmd.exe".into(),
        format!("Console\\{title}"),
    ];
    let fields = [
        "ScreenColors",
        "DefaultForeground",
        "DefaultBackground",
        "CursorColor",
        "FontSize",
    ]
    .into_iter()
    .map(str::to_owned)
    .chain((0..16).map(|i| format!("ColorTable{i:02}")))
    .collect::<Vec<_>>();
    for name in keys {
        if let Ok(key) = user.open_subkey(name) {
            for field in &fields {
                if let Ok(value) = key.get_value::<u32, _>(field) {
                    registry.insert(field.clone(), value.into());
                }
            }
            if let Ok(value) = key.get_value::<String, _>("FaceName") {
                registry.insert("FaceName".into(), value.into());
            }
        }
    }
    let host = user
        .open_subkey(r"Console\%%Startup")
        .and_then(|key| key.get_value::<String, _>("DelegationTerminal"))
        .map(|host| host.to_ascii_lowercase())
        .unwrap_or_else(|_| DEFAULT_HOST.into());
    let build = machine
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
        .and_then(|key| key.get_value::<String, _>("CurrentBuildNumber"))
        .ok()
        .and_then(|build| build.parse::<u32>().ok())
        .unwrap_or_default();
    let locations: &[&str] = match host.as_str() {
        WINDOWS_TERMINAL_PREVIEW => {
            &[r"Packages\Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe\LocalState\settings.json"]
        }
        WINDOWS_TERMINAL | DEFAULT_HOST if host == WINDOWS_TERMINAL || build >= 22621 => &[
            r"Packages\Microsoft.WindowsTerminal_8wekyb3d8bbwe\LocalState\settings.json",
            r"Microsoft\Windows Terminal\settings.json",
        ],
        _ => &[],
    };
    let settings = env::var_os("LOCALAPPDATA")
        .into_iter()
        .flat_map(|local| {
            locations.iter().filter_map(move |location| {
                fs::read_to_string(Path::new(&local).join(location)).ok()
            })
        })
        .collect();
    let dark = user
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|key| key.get_value::<u32, _>("AppsUseLightTheme"))
        .is_ok_and(|value| value == 0);
    Appearance {
        registry,
        settings,
        dark,
    }
}
