//! Windows notifications sent from Rust. Windows shows a toast only for an
//! AppUserModelID it knows, and the installer's shortcut carries none, so
//! cmdn registers its identifier for the current user first.

use std::{fs::File, io::BufWriter, path::Path, sync::OnceLock};

use tauri::{AppHandle, Runtime};
use tauri_plugin_notification::NotificationExt;
use winreg::{RegKey, enums::HKEY_CURRENT_USER};

/// The longest title and body of a program's notification, in characters.
pub const TITLE_LENGTH: usize = 100;
pub const BODY_LENGTH: usize = 500;

pub fn show<R: Runtime>(app: &AppHandle<R>, profile: &Path, title: &str, body: &str) {
    // Programs can send notifications often, so the sender is registered once per process.
    static REGISTERED: OnceLock<()> = OnceLock::new();
    REGISTERED.get_or_init(|| {
        if let Err(error) = register(app, profile) {
            eprintln!("Could not register the notification sender: {error}");
        }
    });
    if let Err(error) = app.notification().builder().title(title).body(body).show() {
        eprintln!("Could not show a notification: {error}");
    }
}

/// The title and body for a notification a program sent through the page,
/// or `None` when nothing is left to show.
pub fn program_toast(title: &str, body: &str) -> Option<(String, String)> {
    let title = clean(title, TITLE_LENGTH);
    let body = clean(body, BODY_LENGTH);
    if title.is_empty() && body.is_empty() {
        return None;
    }
    let title = if title.is_empty() {
        "cmdn".into()
    } else {
        title
    };
    Some((title, body))
}

/// Makes a program's text fit a toast, as cleanText does in the page: control
/// characters and bidirectional overrides become spaces, runs of spaces
/// collapse, and text longer than `limit` characters ends in an ellipsis.
pub fn clean(text: &str, limit: usize) -> String {
    let mut characters = Vec::new();
    for character in text.chars() {
        let character = if character.is_control()
            || matches!(character, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
        {
            ' '
        } else {
            character
        };
        if character == ' ' && characters.last().is_none_or(|last| *last == ' ') {
            continue;
        }
        characters.push(character);
    }
    if characters.last() == Some(&' ') {
        characters.pop();
    }
    if characters.len() > limit {
        characters.truncate(limit.saturating_sub(1));
        characters.push('…');
    }
    characters.into_iter().collect()
}

fn register<R: Runtime>(app: &AppHandle<R>, profile: &Path) -> std::io::Result<()> {
    let identifier = &app.config().identifier;
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(format!(r"Software\Classes\AppUserModelId\{identifier}"))?;
    key.set_value("DisplayName", &"cmdn")?;
    let icon = profile.join("notification.png");
    if write_icon(app, &icon).is_ok() {
        key.set_value("IconUri", &icon.to_string_lossy().as_ref())?;
    }
    Ok(())
}

fn write_icon<R: Runtime>(
    app: &AppHandle<R>,
    path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let icon = app.default_window_icon().ok_or("no icon")?;
    std::fs::create_dir_all(path.parent().ok_or("no folder")?)?;
    let mut encoder = png::Encoder::new(
        BufWriter::new(File::create(path)?),
        icon.width(),
        icon.height(),
    );
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(icon.rgba())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{BODY_LENGTH, TITLE_LENGTH, clean, program_toast};

    #[test]
    fn cleaning_replaces_control_characters_and_collapses_spaces() {
        assert_eq!(
            clean("  Build\tfinished\r\n\x1b[31mok\x07  ", 100),
            "Build finished [31mok"
        );
        assert_eq!(clean("a\u{85}b\u{7f}c", 100), "a b c");
        assert_eq!(clean("safe\u{202E}txt.exe\u{2066}", 100), "safe txt.exe");
        assert_eq!(clean("\n\t ", 100), "");
    }

    #[test]
    fn cleaning_keeps_other_text() {
        assert_eq!(clean("こんにちは　cmdn · ok", 100), "こんにちは　cmdn · ok");
        assert_eq!(clean("😀 done", 100), "😀 done");
    }

    #[test]
    fn cleaning_cuts_long_text_by_characters() {
        assert_eq!(clean("abcdef", 6), "abcdef");
        assert_eq!(clean("abcdefg", 6), "abcde…");
        assert_eq!(clean(&"あ".repeat(10), 4), "あああ…");
        assert_eq!(clean(&"😀".repeat(10), 3), "😀😀…");
        // Text the page already cut is left as it is.
        assert_eq!(clean("abcde…", 6), "abcde…");
    }

    #[test]
    fn program_toasts_are_limited() {
        let (title, body) = program_toast(&"t".repeat(1000), &"b".repeat(10_000)).unwrap();
        assert_eq!(title.chars().count(), TITLE_LENGTH);
        assert_eq!(body.chars().count(), BODY_LENGTH);
        assert!(title.ends_with('…') && body.ends_with('…'));
    }

    #[test]
    fn program_toasts_need_some_text() {
        assert_eq!(program_toast("\x07", " \n"), None);
        assert_eq!(
            program_toast("", "Build finished"),
            Some(("cmdn".into(), "Build finished".into()))
        );
        assert_eq!(
            program_toast("Title · next-cmd", ""),
            Some(("Title · next-cmd".into(), String::new()))
        );
    }

    /// Shows a real notification through the plugin as cmdn.workspace and
    /// leaves the registration in place, as cmdn itself would.
    #[test]
    #[ignore = "shows a Windows notification; run by hand"]
    fn shows_a_notification() {
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().identifier = "cmdn.workspace".into();
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_notification::init())
            .build(context)
            .unwrap();
        let profile = tempfile::tempdir().unwrap();
        super::show(
            app.handle(),
            profile.path(),
            "cmdn",
            "ブラウザーから操作に「テスト <&>」を登録しました",
        );
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
}
