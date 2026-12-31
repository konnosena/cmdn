//! Monitor the main window even when it is hidden in the tray.
use std::sync::LazyLock;
use tokio::sync::watch;
use windows_sys::Win32::{
    Foundation::HWND as RawWindow,
    System::RemoteDesktop::{
        NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
    },
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

// Every lock invalidates all existing receivers, including in-flight authentication.
static UNLOCKED: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::channel(cfg!(test)).0);

pub fn guard() -> Result<watch::Receiver<bool>, String> {
    let rx = UNLOCKED.subscribe();
    if !*rx.borrow() {
        return Err("Windowsのロック状態を確認できないため、接続を開始できません。".into());
    }
    Ok(rx)
}

fn update_session(state: &watch::Sender<bool>, event: u32) {
    match event {
        WTS_SESSION_LOCK | WTS_SESSION_LOGOFF | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT => {
            state.send_replace(false);
        }
        WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => {
            state.send_replace(true);
        }
        _ => {}
    }
}

#[test]
fn lock_invalidates_both_sides_even_if_windows_is_immediately_unlocked() {
    let (state, host) = watch::channel(true);
    let client = state.subscribe();
    update_session(&state, WTS_SESSION_LOCK);
    assert!(!*state.borrow());
    update_session(&state, WTS_SESSION_UNLOCK);
    assert!(host.has_changed().unwrap() && client.has_changed().unwrap());
    assert!(!state.subscribe().has_changed().unwrap());
}

unsafe extern "system" fn session_event(
    hwnd: RawWindow,
    msg: u32,
    w: usize,
    l: isize,
    id: usize,
    _: usize,
) -> isize {
    match msg {
        WM_WTSSESSION_CHANGE => update_session(&UNLOCKED, w as u32),
        WM_NCDESTROY => unsafe {
            UNLOCKED.send_replace(false);
            WTSUnRegisterSessionNotification(hwnd);
            RemoveWindowSubclass(hwnd, Some(session_event), id);
        },
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, msg, w, l) }
}

pub fn monitor(window: &tauri::WebviewWindow) {
    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    // Setup and all subclass callbacks run on the window thread.
    unsafe {
        if SetWindowSubclass(hwnd.0, Some(session_event), 1, 0) != 0
            && WTSRegisterSessionNotification(hwnd.0, NOTIFY_FOR_THIS_SESSION) != 0
        {
            UNLOCKED.send_replace(true);
        }
    }
}

pub fn cancel_sessions() {
    #[cfg(test)]
    let _exclusive = TEST_SESSIONS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    UNLOCKED.send_modify(|_| {});
}

// The lock state is global. Tests that rely on it staying put hold the read
// side, so a parallel test's cancel_sessions() waits for them.
#[cfg(test)]
static TEST_SESSIONS: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[cfg(test)]
pub fn steady_sessions() -> std::sync::RwLockReadGuard<'static, ()> {
    TEST_SESSIONS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
