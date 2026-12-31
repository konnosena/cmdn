#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod appearance;
mod clipboard;
mod elevated;
mod folders;
mod notification;
mod pc_security;
mod remote;
mod restart;
mod sessions;
mod terminal;
mod update;

use std::{
    env, fs,
    io::Write,
    path::PathBuf,
    ptr,
    sync::{Arc, Mutex},
};

use serde::Serialize;
use serde_json::Value;
use tauri::{
    AppHandle, Emitter, Manager, State, Theme, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    WindowEvent, Wry,
    menu::{MenuBuilder, MenuEvent},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    webview::NewWindowResponse,
    window::Color,
};
use windows_sys::Win32::UI::{
    Shell::ShellExecuteW,
    WindowsAndMessaging::{
        IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_YESNO, MESSAGEBOX_STYLE, MessageBoxW,
        SW_SHOWNORMAL,
    },
};

use crate::{appearance::Appearance, folders::*, remote::*, terminal::*};

struct Workspace {
    profile: PathBuf,
    system: PathBuf,
    launch: Mutex<Launch>,
    saved_revision: Mutex<u64>,
    terminals: Terminals,
    remote: Arc<Remote>,
}

#[derive(Default)]
struct Launch {
    ready: bool,
    folders: Vec<String>,
    import: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InitialState {
    folders: Vec<String>,
    home: PathBuf,
    import_folders: bool,
    saved: Value,
    appearance: Appearance,
    shells: AvailableShells,
}

/// The shells the new-tab menu offers besides cmd.
#[derive(Serialize)]
struct AvailableShells {
    powershell: &'static str,
    wsl: bool,
}

#[derive(Clone, Serialize)]
struct OpenFolder {
    directory: String,
    preset: Option<&'static str>,
    shell: Option<Shell>,
}

fn launch_request(launch: &mut Launch, app: Option<&AppHandle>, args: &[String], cwd: String) {
    if args.iter().any(|arg| arg == "--import-cmd-folders") {
        if let Some(app) = app {
            let _ = app.emit("import-folders", ());
        } else {
            launch.import = true;
        }
    } else if !args.iter().any(|arg| arg == "--resume") {
        let directory = args
            .iter()
            .find_map(|arg| arg.strip_prefix("--folder="))
            .filter(|arg| !arg.is_empty())
            .map(str::to_owned)
            .unwrap_or(cwd);
        if let Some(app) = app {
            let _ = app.emit(
                "open-folder",
                OpenFolder {
                    directory,
                    preset: None,
                    shell: None,
                },
            );
        } else {
            launch.folders.push(directory);
        }
    }
}

#[tauri::command]
async fn initialize(
    window: WebviewWindow,
    state: State<'_, Workspace>,
) -> Result<InitialState, String> {
    let appearance = appearance::read(&state.system);
    let saved = fs::read(state.profile.join("open-folders.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null);
    let home = window
        .path()
        .home_dir()
        .map_err(|error| error.to_string())?;
    let (folders, import_folders) = {
        let mut launch = state.launch.lock().unwrap();
        launch.ready = true;
        (
            std::mem::take(&mut launch.folders),
            std::mem::take(&mut launch.import),
        )
    };
    let _ = window.show();
    Ok(InitialState {
        folders,
        home,
        import_folders,
        saved,
        appearance,
        shells: AvailableShells {
            powershell: powershell(&state.system).1,
            wsl: wsl_available(&state.system),
        },
    })
}

#[tauri::command]
fn save_workspaces(
    state: State<'_, Workspace>,
    snapshot: Value,
    revision: u64,
) -> Result<(), String> {
    fn save(profile: &std::path::Path, snapshot: &Value) -> Result<(), Box<dyn std::error::Error>> {
        fs::create_dir_all(profile)?;
        let mut temporary = tempfile::NamedTempFile::new_in(profile)?;
        serde_json::to_writer(temporary.as_file_mut(), snapshot)?;
        temporary.flush()?;
        temporary.persist(profile.join("open-folders.json"))?;
        Ok(())
    }
    let mut latest = state.saved_revision.lock().unwrap();
    if revision > *latest {
        save(&state.profile, &snapshot).map_err(|error| error.to_string())?;
        *latest = revision;
    }
    Ok(())
}

#[tauri::command]
fn write_clipboard(text: String) -> Result<(), String> {
    set_clipboard_text(text).map_err(|error| error.to_string())
}

fn set_clipboard_text(text: String) -> Result<(), arboard::Error> {
    arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_text(text))
}

/// Shows a notification a program sent (OSC 9, 777 or 99). The page decides
/// when, and titles it with the program's folder.
#[tauri::command]
async fn show_notification(
    app: AppHandle,
    state: State<'_, Workspace>,
    title: String,
    body: String,
) -> Result<(), String> {
    let (title, body) =
        notification::program_toast(&title, &body).ok_or("The notification is empty")?;
    notification::show(&app, &state.profile, &title, &body);
    Ok(())
}

#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    if !is_web_url(&url) {
        return Err("Only http and https URLs can be opened".into());
    }
    shell_open(&url);
    Ok(())
}

fn is_web_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn open_in_explorer(path: &str) {
    shell_open(&path.replace('/', "\\"));
}

fn shell_open(target: &str) {
    let target: Vec<u16> = target.encode_utf16().chain([0]).collect();
    let verb: Vec<u16> = "open".encode_utf16().chain([0]).collect();
    unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

const PRESETS: [(&str, &str); 4] = [
    ("single", "cmdを1つ開く"),
    ("right", "cmdを2分割で開く（左右）"),
    ("bottom", "cmdを2分割で開く（上下）"),
    ("grid", "cmdを4分割で開く（縦横）"),
];

const SHELLS: [(&str, Shell, &str); 3] = [
    ("cmd", Shell::Cmd, "cmd"),
    ("powershell", Shell::Powershell, "PowerShell"),
    ("wsl", Shell::Wsl, "WSL"),
];

fn shells(
    system: &std::path::Path,
) -> impl Iterator<Item = &'static (&'static str, Shell, &'static str)> {
    let wsl = wsl_available(system);
    SHELLS
        .iter()
        .filter(move |(_, shell, _)| *shell != Shell::Wsl || wsl)
}

fn with_path_items<'a>(
    builder: MenuBuilder<'a, Wry, WebviewWindow>,
    path: &str,
) -> MenuBuilder<'a, Wry, WebviewWindow> {
    builder
        .text(format!("copy-path:{path}"), "パスをコピー")
        .text(format!("open-explorer:{path}"), "エクスプローラーで開く")
}

#[tauri::command]
fn show_menu(
    window: WebviewWindow,
    state: State<'_, Workspace>,
    kind: &str,
    target: Option<String>,
    path: Option<String>,
) -> Result<(), String> {
    let menu = match (kind, target) {
        ("folder", Some(path)) => {
            let builder = PRESETS
                .iter()
                .fold(MenuBuilder::new(&window), |builder, (id, label)| {
                    builder.text(format!("folder-{id}:{path}"), *label)
                });
            let builder = shells(&state.system)
                .filter(|(_, shell, _)| *shell != Shell::Cmd)
                .fold(builder, |builder, (id, _, label)| {
                    builder.text(
                        format!("folder-shell-{id}:{path}"),
                        format!("{label}を開く"),
                    )
                });
            let builder = builder.text(format!("folder-new:{path}"), "新しいフォルダー");
            with_path_items(builder.separator(), &path)
        }
        ("workspace", Some(key)) => {
            let builder = match &path {
                Some(path) => with_path_items(MenuBuilder::new(&window), path).separator(),
                None => MenuBuilder::new(&window),
            };
            builder.text(format!("close-workspace:{key}"), "閉じる")
        }
        ("tab", Some(key)) => MenuBuilder::new(&window)
            .text(format!("rename-tab:{key}"), "名前を変更")
            .text(format!("close-tab:{key}"), "閉じる"),
        ("app", _) => MenuBuilder::new(&window)
            .text("terminal-appearance", "cmdの表示設定")
            .text("pc-settings", "アプリから操作")
            .text("remote-settings", "ブラウザーから操作")
            .text("check-update", "更新を確認")
            .separator()
            .text("import-folders", "外部cmdのフォルダーを追加")
            .text("refresh-folders", "フォルダーツリーを更新")
            .separator()
            .text("restart", "再起動"),
        _ => return Err("Unknown menu".into()),
    };
    menu.build()
        .and_then(|menu| window.popup_menu(&menu))
        .map_err(|error| error.to_string())
}

fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn message_box(app: &AppHandle, title: &str, text: &str, style: MESSAGEBOX_STYLE) -> i32 {
    let owner = app
        .get_webview_window("main")
        .filter(|window| window.is_visible().unwrap_or(false))
        .and_then(|window| window.hwnd().ok())
        .map_or(ptr::null_mut(), |handle| handle.0);
    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    unsafe { MessageBoxW(owner, text.as_ptr(), title.as_ptr(), style) }
}

fn confirm_quit(app: &AppHandle, title: &str, text: &str) -> bool {
    message_box(app, title, text, MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION) == IDYES
}

fn quit(app: &AppHandle) {
    shutdown(app, false);
}

fn shutdown(app: &AppHandle, restart: bool) {
    let terminals = app.state::<Workspace>().terminals.clone();
    if !terminals.begin_shutdown() {
        return;
    }
    if terminals.is_empty() {
        if prepare_exit(app, &terminals, restart) {
            app.exit(0);
        }
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let activity = terminals.activity();
        let window_app = app.clone();
        let _ =
            app.run_on_main_thread(move || finish_quit(window_app, terminals, activity, restart));
    });
}

fn quit_message(activity: Option<Activity>) -> Option<String> {
    match activity {
        None => Some(
            "端末の状態を確認できませんでした。実行中の処理が中断される可能性があります。".into(),
        ),
        Some(Activity { running: 0, wsl: 0 }) => None,
        Some(Activity { running, wsl }) => {
            let mut message = String::new();
            if running > 0 {
                message.push_str(&format!(
                    "{running} 個の端末でプログラムが実行中です。終了すると、実行中の処理を中断します。"
                ));
            }
            if wsl > 0 {
                if !message.is_empty() {
                    message.push('\n');
                }
                message.push_str(&format!(
                    "WSL の端末が {wsl} 個開いています。WSL 内で実行中の処理は終了します。"
                ));
            }
            Some(message)
        }
    }
}

fn prepare_exit(app: &AppHandle, terminals: &Terminals, restart: bool) -> bool {
    if restart && let Err(error) = restart::schedule() {
        terminals.cancel_shutdown();
        message_box(
            app,
            "cmdnを再起動できませんでした",
            &error.to_string(),
            windows_sys::Win32::UI::WindowsAndMessaging::MB_OK
                | windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
        );
        return false;
    }
    true
}

fn finish_quit(app: AppHandle, terminals: Terminals, activity: Option<Activity>, restart: bool) {
    let title = if restart {
        "cmdnを再起動しますか？"
    } else {
        "cmdnを終了しますか？"
    };
    let message = quit_message(activity);
    if let Some(message) = &message
        && !confirm_quit(&app, title, message)
    {
        terminals.cancel_shutdown();
        update::cancel();
        show_window(&app);
        return;
    }
    if !prepare_exit(&app, &terminals, restart) {
        return;
    }
    let _ = app.emit("shutdown-status", true);
    let interrupt = activity.is_some_and(|activity| activity.running > 0);

    tauri::async_runtime::spawn_blocking(move || {
        if interrupt {
            terminals.interrupt_and_wait();
        }
        terminals.close_consoles_and_wait();
        app.exit(0);
    });
}

fn menu_event(app: &AppHandle, event: MenuEvent) {
    let id = event.id().as_ref();
    if let Some((kind, value)) = id.split_once(':') {
        if matches!(kind, "close-workspace" | "close-tab" | "rename-tab") {
            let _ = app.emit(kind, value);
        } else if kind == "folder-new" {
            let _ = app.emit("new-folder", value);
        } else if kind == "copy-path" {
            let _ = set_clipboard_text(value.into());
        } else if kind == "open-explorer" {
            open_in_explorer(value);
        } else if let Some((preset, _)) = PRESETS
            .iter()
            .find(|(preset, _)| kind.strip_prefix("folder-") == Some(*preset))
        {
            let _ = app.emit(
                "open-folder",
                OpenFolder {
                    directory: value.into(),
                    preset: Some(preset),
                    shell: None,
                },
            );
        } else if let Some((_, shell, _)) = SHELLS
            .iter()
            .find(|(id, _, _)| kind.strip_prefix("folder-shell-") == Some(*id))
        {
            let _ = app.emit(
                "open-folder",
                OpenFolder {
                    directory: value.into(),
                    preset: Some("single"),
                    shell: Some(*shell),
                },
            );
        }
    } else {
        match id {
            "tray-show" => show_window(app),
            "tray-quit" => quit(app),
            "restart" => shutdown(app, true),
            "check-update" => update::check_now(app),
            "terminal-appearance"
            | "pc-settings"
            | "remote-settings"
            | "import-folders"
            | "refresh-folders" => {
                let _ = app.emit(id, ());
            }
            _ => {}
        }
    }
}

#[tauri::command]
fn window_action(window: WebviewWindow, action: &str) -> Result<(), String> {
    let result = match action {
        "minimize" => window.minimize(),
        "maximize" => {
            if window.is_maximized().unwrap_or(false) {
                window.unmaximize()
            } else {
                window.maximize()
            }
        }
        "close" => window.hide(),
        _ => return Err("Unknown window action".into()),
    };
    result.map_err(|error| error.to_string())
}

fn main() {
    if let Some(sent) = run_interrupt_helper() {
        std::process::exit(i32::from(!sent));
    }
    // Electron and Tauri use different instance locks. Hand off Explorer launches
    // until the user's previous terminal workspace has finished.
    if restart::handoff() || forward_to_legacy_install() {
        return;
    }
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
            if let Some(state) = app.try_state::<Workspace>() {
                if state.terminals.is_shutting_down() {
                    show_window(app);
                    return;
                }
                let mut launch = state.launch.lock().unwrap();
                let listener = launch.ready.then_some(app);
                launch_request(&mut launch, listener, &args, cwd);
                drop(launch);
                show_window(app);
            }
        }))
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            let system = PathBuf::from(env::var_os("SystemRoot").ok_or("Missing SystemRoot")?)
                .join("System32");
            let roaming = env::var_os("APPDATA")
                .map(PathBuf::from)
                .unwrap_or(app.path().data_dir()?);
            let profile = roaming.join("cmdn").join("workspace");
            let mut launch = Launch::default();
            launch_request(
                &mut launch,
                None,
                &env::args().collect::<Vec<_>>(),
                env::current_dir()?.to_string_lossy().into_owned(),
            );
            let terminals = Terminals::default();
            let events = app.handle().clone();
            let remote = Remote::new(
                profile.clone(),
                terminals.clone(),
                Arc::new(move |event, payload| {
                    let _ = events.emit_to("main", event, payload);
                }),
            );
            let listener = remote.clone();
            terminals.set_listener(Arc::new(move |event| listener.on_terminal_event(event)));
            let toaster = app.handle().clone();
            let folder = profile.clone();
            remote.set_toast(Arc::new(move |body| {
                notification::show(&toaster, &folder, "cmdn", &body)
            }));
            remote.start_if_enabled();
            app.manage(Workspace {
                profile,
                system,
                launch: Mutex::new(launch),
                saved_revision: Mutex::new(0),
                terminals,
                remote,
            });

            let menu = MenuBuilder::new(app)
                .text("tray-show", "cmdnを開く")
                .separator()
                .text("tray-quit", "cmdnを終了")
                .build()?;
            TrayIconBuilder::new()
                .icon(
                    app.default_window_icon()
                        .ok_or("Missing cmdn icon")?
                        .clone(),
                )
                .tooltip("cmdn")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_tray_icon_event(|tray, event| {
                    if matches!(
                        event,
                        TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        }
                    ) {
                        show_window(tray.app_handle());
                    }
                })
                .build(app)?;
            let main_window =
                WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                    .title("cmdn")
                    .inner_size(1360., 830.)
                    .min_inner_size(920., 540.)
                    .theme(Some(Theme::Dark))
                    .background_color(Color(0, 0, 0, 255))
                    .decorations(false)
                    .shadow(true)
                    .visible(false)
                    .drag_and_drop(true)
                    .browser_accelerator_keys(false)
                    .on_navigation(|url| {
                        url.scheme() == "http" && url.host_str() == Some("tauri.localhost")
                    })
                    .on_new_window(|_, _| NewWindowResponse::Deny)
                    .build()?;
            pc_security::monitor(&main_window);
            update::check_on_startup(app.handle());
            Ok(())
        })
        .on_menu_event(menu_event)
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            initialize,
            folder_roots,
            folder_list,
            folder_resolve,
            create_folder,
            external_folders,
            show_menu,
            save_workspaces,
            terminal_create,
            terminal_write,
            terminal_resize,
            terminal_claim,
            terminal_close,
            remote_status,
            remote_set_enabled,
            remote_pairing_code,
            remote_revoke_device,
            remote_set_expiry,
            remote_publish,
            pc_addresses,
            pc_devices,
            pc_history,
            pc_approve,
            pc_emergency,
            pc_copy,
            pc_qr,
            pc_forget,
            pc_set_expiry,
            pc_connect,
            pc_send,
            pc_disconnect,
            pc_share,
            pc_stop,
            sessions::session_list,
            sessions::session_tool_available,
            clipboard::paste_clipboard,
            write_clipboard,
            show_notification,
            open_url,
            elevated::open_elevated,
            window_action,
        ])
        .build(tauri::generate_context!())
        .expect("Could not start cmdn");
    app.run(|app, event| {
        if matches!(event, tauri::RunEvent::Exit) {
            let state = app.state::<Workspace>();
            state.remote.shutdown();
            state.terminals.close_all();
        }
    });
}
