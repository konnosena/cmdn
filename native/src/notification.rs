//! Windows notifications sent from Rust. Windows shows a toast only for an
//! AppUserModelID it knows, and the installer's shortcut carries none, so
//! cmdn registers its identifier for the current user first.

use std::{fs::File, io::BufWriter, path::Path};

use tauri::{AppHandle, Runtime};
use tauri_plugin_notification::NotificationExt;
use winreg::{RegKey, enums::HKEY_CURRENT_USER};

pub fn show<R: Runtime>(app: &AppHandle<R>, profile: &Path, body: String) {
    if let Err(error) = register(app, profile) {
        eprintln!("Could not register the notification sender: {error}");
    }
    if let Err(error) = app.notification().builder().title("cmdn").body(body).show() {
        eprintln!("Could not show a notification: {error}");
    }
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
            "新しいスマホ「テスト <&>」を登録しました".into(),
        );
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
}
