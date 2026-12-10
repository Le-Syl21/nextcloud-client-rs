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
    // Without a Start-menu shortcut carrying our AppUserModelID, Windows
    // only shows toasts attributed to PowerShell (plan §5.2, decision D7).
    let _ = APP_NAME;
    Toast::new(APP_ID)
        .title(title)
        .text1(body)
        .show()
        .or_else(|_| {
            Toast::new(Toast::POWERSHELL_APP_ID)
                .title(title)
                .text1(body)
                .show()
        })
        .map_err(|e| e.to_string())
}
