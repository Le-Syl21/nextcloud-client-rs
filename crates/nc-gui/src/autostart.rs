// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! "Launch on system startup" (upstream `Utility::setLaunchOnStartup` and
//! `hasSystemLaunchOnStartup`, `utility_{unix,win,mac}.cpp`):
//!
//! * Linux: `~/.config/autostart/<app id>.desktop`, system-wide in
//!   `/etc/xdg/autostart`;
//! * Windows: the `HKCU\…\Run` value, system-wide under `HKLM`;
//! * macOS (v1, plan §8.4): a LaunchAgent in `~/Library/LaunchAgents`,
//!   system-wide in `/Library/LaunchAgents`.
//!
//! The program is started with `--background` (no window).

use std::path::{Path, PathBuf};

/// The application id (decision D1).
pub const APP_ID: &str = "io.github.le_syl21.nc_client";
/// The display name.
pub const APP_NAME: &str = "nc-client";
/// The argument of an automatic start.
pub const BACKGROUND_ARG: &str = "--background";

/// Where the start entries live (the user's and the system's).
#[derive(Clone, Debug)]
pub struct Autostart {
    #[cfg_attr(windows, allow(dead_code))]
    user_dir: Option<PathBuf>,
    #[cfg_attr(windows, allow(dead_code))]
    system_dir: PathBuf,
    exe: PathBuf,
}

/// The AppImage this program runs from (`$APPIMAGE`, when that file
/// exists).
#[cfg(all(unix, not(target_os = "macos")))]
fn appimage_path(var: Option<std::ffi::OsString>) -> Option<PathBuf> {
    var.map(PathBuf::from).filter(|p| p.is_file())
}

impl Autostart {
    /// The standard places, for the running program.
    pub fn native() -> Self {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from(APP_NAME));
        // `setLaunchOnStartup`: inside an AppImage the entry starts the
        // AppImage, not the program of its temporary mount
        #[cfg(all(unix, not(target_os = "macos")))]
        let exe = appimage_path(std::env::var_os("APPIMAGE")).unwrap_or(exe);
        #[cfg(target_os = "macos")]
        let (user_dir, system_dir) = (
            dirs::home_dir().map(|h| h.join("Library/LaunchAgents")),
            PathBuf::from("/Library/LaunchAgents"),
        );
        #[cfg(not(target_os = "macos"))]
        let (user_dir, system_dir) = (
            dirs::config_dir().map(|c| c.join("autostart")),
            PathBuf::from("/etc/xdg/autostart"),
        );
        Self {
            user_dir,
            system_dir,
            exe,
        }
    }

    /// Other places (tests).
    pub fn with_dirs(user_dir: &Path, system_dir: &Path, exe: &Path) -> Self {
        Self {
            user_dir: Some(user_dir.to_owned()),
            system_dir: system_dir.to_owned(),
            exe: exe.to_owned(),
        }
    }

    #[cfg(not(windows))]
    fn file_name() -> String {
        if cfg!(target_os = "macos") {
            format!("{APP_ID}.plist")
        } else {
            format!("{APP_ID}.desktop")
        }
    }

    #[cfg(not(windows))]
    fn user_file(&self) -> Option<PathBuf> {
        self.user_dir.as_ref().map(|d| d.join(Self::file_name()))
    }

    /// The entry written for this program.
    #[cfg(not(windows))]
    pub fn entry(&self) -> String {
        let exe = self.exe.to_string_lossy();
        if cfg!(target_os = "macos") {
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                 <plist version=\"1.0\">\n<dict>\n\
                 \t<key>Label</key>\n\t<string>{APP_ID}</string>\n\
                 \t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>{}</string>\n\t\t<string>{BACKGROUND_ARG}</string>\n\t</array>\n\
                 \t<key>RunAtLoad</key>\n\t<true/>\n\
                 </dict>\n</plist>\n",
                xml_escape(&exe)
            )
        } else {
            // utility_unix.cpp setLaunchOnStartup_private
            format!(
                "[Desktop Entry]\n\
                 Name={APP_NAME}\n\
                 GenericName=File Synchronizer\n\
                 Exec=\"{}\" {BACKGROUND_ARG}\n\
                 Terminal=false\n\
                 Icon={APP_ID}\n\
                 Categories=Network\n\
                 Type=Application\n\
                 StartupNotify=false\n\
                 X-GNOME-Autostart-enabled=true\n\
                 X-GNOME-Autostart-Delay=10\n",
                desktop_escape(&exe)
            )
        }
    }

    /// Whether the system starts the program for every user (the switch
    /// is then shown on and disabled, as upstream).
    pub fn system_enabled(&self) -> bool {
        #[cfg(windows)]
        {
            windows_run(windows_registry::LOCAL_MACHINE)
                .and_then(|k| k.get_string(APP_NAME).ok())
                .is_some()
        }
        #[cfg(not(windows))]
        {
            self.system_dir.join(Self::file_name()).exists()
        }
    }

    /// Whether the user's start entry exists.
    pub fn enabled(&self) -> bool {
        #[cfg(windows)]
        {
            windows_run(windows_registry::CURRENT_USER)
                .and_then(|k| k.get_string(APP_NAME).ok())
                .is_some()
        }
        #[cfg(not(windows))]
        {
            self.user_file().is_some_and(|f| f.exists())
        }
    }

    /// Writes or removes the user's start entry.
    pub fn set_enabled(&self, enable: bool) -> std::io::Result<()> {
        #[cfg(windows)]
        {
            let key = windows_registry::CURRENT_USER
                .create(RUN_KEY)
                .map_err(std::io::Error::other)?;
            if enable {
                key.set_string(
                    APP_NAME,
                    format!("\"{}\" {BACKGROUND_ARG}", self.exe.display()),
                )
                .map_err(std::io::Error::other)
            } else {
                match key.remove_value(APP_NAME) {
                    Ok(()) => Ok(()),
                    Err(_) if !self.enabled() => Ok(()),
                    Err(e) => Err(std::io::Error::other(e)),
                }
            }
        }
        #[cfg(not(windows))]
        {
            let file = self
                .user_file()
                .ok_or_else(|| std::io::Error::other("no configuration directory"))?;
            if enable {
                if let Some(dir) = file.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::write(&file, self.entry())
            } else {
                match std::fs::remove_file(&file) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                    _ => Ok(()),
                }
            }
        }
    }
}

#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

#[cfg(windows)]
fn windows_run(root: &windows_registry::Key) -> Option<windows_registry::Key> {
    root.open(RUN_KEY).ok()
}

/// The quoting of an `Exec=` argument (Desktop Entry spec: `"`, `` ` ``,
/// `$` and `\` are escaped inside double quotes).
#[cfg(not(windows))]
fn desktop_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(not(windows))]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn enabling_writes_the_entry_and_disabling_removes_it() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("user");
        let system = dir.path().join("system");
        let a = Autostart::with_dirs(&user, &system, Path::new("/opt/nc client/nc-client"));
        assert!(!a.enabled());
        a.set_enabled(true).unwrap();
        assert!(a.enabled());
        let text = std::fs::read_to_string(user.join(Autostart::file_name())).unwrap();
        assert!(text.contains(BACKGROUND_ARG), "{text}");
        assert!(text.contains("/opt/nc client/nc-client"), "{text}");
        a.set_enabled(false).unwrap();
        assert!(!a.enabled());
        // disabling twice is fine
        a.set_enabled(false).unwrap();
    }

    #[test]
    fn a_system_entry_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let system = dir.path().join("system");
        std::fs::create_dir_all(&system).unwrap();
        let a = Autostart::with_dirs(&dir.path().join("user"), &system, Path::new("/x"));
        assert!(!a.system_enabled());
        std::fs::write(system.join(Autostart::file_name()), "").unwrap();
        assert!(a.system_enabled());
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn an_appimage_starts_itself() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("nc-client.AppImage");
        assert_eq!(appimage_path(Some(image.clone().into())), None);
        std::fs::write(&image, "").unwrap();
        assert_eq!(appimage_path(Some(image.clone().into())), Some(image));
        assert_eq!(appimage_path(None), None);
    }

    #[test]
    fn exec_arguments_are_quoted() {
        assert_eq!(desktop_escape(r#"/a "b"/$c"#), r#"/a \"b\"/\$c"#);
    }
}
