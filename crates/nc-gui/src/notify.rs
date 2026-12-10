// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Desktop notifications (`Systray::showMessage`, plan §5.2): the
//! freedesktop notification service on Linux and macOS's user
//! notifications through `notify-rust`, toasts on Windows. Each one is sent
//! from a thread of its own: the D-Bus round trip must not hold the window.

use crate::autostart::{APP_ID, APP_NAME};

/// Shows a notification; failures are only logged (no notification
/// service on a bare X11 session, toasts without a registered app id).
pub fn show(title: &str, body: &str) {
    let (title, body) = (title.to_owned(), body.to_owned());
    std::thread::spawn(move || {
        if let Err(e) = send(&title, &body) {
            log::info!(target: "nextcloud.gui.notify", "notification not shown: {e}");
        }
    });
}

#[cfg(not(windows))]
fn send(title: &str, body: &str) -> Result<(), String> {
    let mut n = notify_rust::Notification::new();
    n.appname(APP_NAME).summary(title).body(body);
    #[cfg(all(unix, not(target_vendor = "apple")))]
    {
        // upstream: the desktop entry hint and no expiry (-1 = server default)
        n.hint(notify_rust::Hint::DesktopEntry(APP_ID.to_owned()))
            .icon("folder-sync");
    }
    #[cfg(target_vendor = "apple")]
    let _ = APP_ID;
    n.show().map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(windows)]
fn send(title: &str, body: &str) -> Result<(), String> {
    use tauri_winrt_notification::Toast;
    static REGISTERED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let registered = *REGISTERED.get_or_init(|| match register_app_id() {
        Ok(()) => true,
        Err(e) => {
            log::info!(target: "nextcloud.gui.notify", "toast app id not registered: {e}");
            false
        }
    });
    // An app id Windows does not know is accepted but never shown: fall
    // back to PowerShell's when the registration failed.
    let app_id = if registered {
        APP_ID
    } else {
        Toast::POWERSHELL_APP_ID
    };
    Toast::new(app_id)
        .title(title)
        .text1(body)
        .show()
        .map_err(|e| e.to_string())
}

/// Declares our AppUserModelID to the notification platform, the way
/// unpackaged apps do without an installer: a per-user
/// `Software\Classes\AppUserModelId\<id>` key naming the app and its icon
/// (a PNG written next to the user's local data). Windows caches the name
/// and icon at an id's first toast, so this runs before the first one.
#[cfg(windows)]
fn register_app_id() -> Result<(), String> {
    let dir = dirs::data_local_dir()
        .ok_or("no local data folder")?
        .join("nc-client");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let icon_path = dir.join("app-icon.png");
    write_png(&icon_path, &crate::icons::app_icon(256))?;
    let key = windows_registry::CURRENT_USER
        .create(format!("Software\\Classes\\AppUserModelId\\{APP_ID}"))
        .map_err(|e| e.to_string())?;
    key.set_string("DisplayName", APP_NAME)
        .and_then(|()| key.set_string("IconUri", &*icon_path.to_string_lossy()))
        .map_err(|e| e.to_string())
}

#[cfg(windows)]
fn write_png(path: &std::path::Path, icon: &crate::icons::Rgba) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), icon.size, icon.size);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .and_then(|mut w| w.write_image_data(&icon.pixels))
        .map_err(|e| e.to_string())
}
