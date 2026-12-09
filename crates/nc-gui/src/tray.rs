// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The tray icon (plan §3.2, §4.3 and §4.4): our state icons, the tooltip
//! of `slotComputeOverallSyncStatus` and the tray menu, through
//! `tray-icon` (StatusNotifierItem over D-Bus on Linux, no GTK).
//!
//! The menu is rebuilt when what it shows changes, at most once a second
//! (there is no `aboutToShow` on every backend, and on Linux the menu is a
//! snapshot).

use std::time::{Duration, Instant};

use nc_daemon::tray_status::{StateIcon, TrayState};
use rust_i18n::t;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::icons::{self, Flavour};
use crate::model::Model;

/// What the user asked through the tray.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Show the main window (left click, "Open").
    Open,
    AddAccount,
    PauseAll,
    ResumeAll,
    Settings,
    Quit,
    /// Open a folder's local path.
    OpenFolder(String),
    /// Double click (Windows): the current account's local folder.
    OpenFirstFolder,
}

impl Action {
    fn id(&self) -> String {
        match self {
            Action::Open => "open".to_owned(),
            Action::AddAccount => "add-account".to_owned(),
            Action::PauseAll => "pause-all".to_owned(),
            Action::ResumeAll => "resume-all".to_owned(),
            Action::Settings => "settings".to_owned(),
            Action::Quit => "quit".to_owned(),
            Action::OpenFolder(alias) => format!("folder:{alias}"),
            Action::OpenFirstFolder => "first-folder".to_owned(),
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            "open" => Action::Open,
            "add-account" => Action::AddAccount,
            "pause-all" => Action::PauseAll,
            "resume-all" => Action::ResumeAll,
            "settings" => Action::Settings,
            "quit" => Action::Quit,
            "first-folder" => Action::OpenFirstFolder,
            _ => Action::OpenFolder(id.strip_prefix("folder:")?.to_owned()),
        })
    }
}

/// The `monoIcons` setting ("Use monochrome icons").
static MONO: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(cfg!(target_os = "macos"));

/// The icon flavour of the tray on this OS (`monoIcons` off: colours;
/// on: white glyphs, or on macOS a template image tinted by the menu bar).
fn flavour() -> Flavour {
    if !MONO.load(std::sync::atomic::Ordering::Relaxed) {
        Flavour::Colored
    } else if cfg!(target_os = "macos") {
        Flavour::Black
    } else {
        Flavour::White
    }
}

/// Shows `state` (a template image on macOS with monochrome icons).
fn set_icon(tray: &TrayIcon, state: StateIcon) -> tray_icon::Result<()> {
    #[cfg(target_os = "macos")]
    if flavour() == Flavour::Black {
        return tray.set_icon_templated(tray_icon(state));
    }
    tray.set_icon(tray_icon(state))
}

/// The pixel size asked of the icons (the backends scale it).
const ICON_SIZE: u32 = 64;

fn tray_icon(state: StateIcon) -> Option<Icon> {
    let img = icons::render(state, flavour(), ICON_SIZE);
    Icon::from_rgba(img.pixels, img.size, img.size)
        .map_err(|e| log::warn!(target: "nextcloud.gui", "tray icon: {e}"))
        .ok()
}

/// Elides `text` in the middle beyond `max` characters (the 320 px popup).
pub fn elide_middle(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max || max < 3 {
        return text.to_owned();
    }
    let keep = max - 1;
    let head = keep.div_ceil(2);
    let tail = keep - head;
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(&chars[chars.len() - tail..]);
    out
}

/// The menu's content, as plain data (what decides a rebuild, and what the
/// tests check).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuModel {
    /// One submenu per account: its label and its folders (alias, label).
    pub accounts: Vec<(String, Vec<(String, String)>)>,
    pub pause_all: bool,
    pub resume_all: bool,
}

impl MenuModel {
    pub fn of(model: &Model) -> Self {
        let accounts = model
            .snapshot
            .accounts
            .iter()
            .map(|a| {
                let server = a
                    .url
                    .split_once("://")
                    .map(|(_, rest)| rest)
                    .unwrap_or(&a.url)
                    .trim_end_matches('/');
                let label = elide_middle(&format!("{} ({server})", a.display_name), 40);
                let folders = model
                    .folders_of(&a.id)
                    .map(|f| (f.alias.clone(), f.local_path.clone()))
                    .collect();
                (label, folders)
            })
            .collect();
        let control = model.sync_control();
        Self {
            accounts,
            pause_all: control.pause_all,
            resume_all: control.resume_all,
        }
    }

    fn build(&self) -> Menu {
        let menu = Menu::new();
        let item = |a: Action, label: &str| MenuItem::with_id(a.id(), label, true, None);
        let warn = |r: tray_icon::menu::Result<()>| {
            if let Err(e) = r {
                log::warn!(target: "nextcloud.gui", "tray menu: {e}");
            }
        };
        warn(menu.append(&item(Action::Open, &t!("tray_open"))));
        warn(menu.append(&PredefinedMenuItem::separator()));
        for (label, folders) in &self.accounts {
            let sub = Submenu::new(label, true);
            let local = if cfg!(target_os = "macos") {
                t!("tray_reveal_folder")
            } else {
                t!("tray_local_folder")
            };
            match folders.as_slice() {
                [] => warn(sub.append(&MenuItem::new(t!("tray_no_folder"), false, None))),
                [(alias, _)] => warn(sub.append(&item(Action::OpenFolder(alias.clone()), &local))),
                many => {
                    for (alias, path) in many {
                        let label = format!("{local}: {}", elide_middle(path, 40));
                        warn(sub.append(&item(Action::OpenFolder(alias.clone()), &label)));
                    }
                }
            }
            warn(menu.append(&sub));
        }
        warn(menu.append(&item(Action::AddAccount, &t!("tray_add_account"))));
        if self.pause_all || self.resume_all {
            warn(menu.append(&PredefinedMenuItem::separator()));
        }
        if self.pause_all {
            warn(menu.append(&item(Action::PauseAll, &t!("tray_pause_all"))));
        }
        if self.resume_all {
            warn(menu.append(&item(Action::ResumeAll, &t!("tray_resume_all"))));
        }
        warn(menu.append(&PredefinedMenuItem::separator()));
        warn(menu.append(&item(Action::Settings, &t!("tray_settings"))));
        warn(menu.append(&item(Action::Quit, &t!("tray_quit"))));
        menu
    }
}

/// The tray icon and what it last showed.
pub struct Tray {
    icon: TrayIcon,
    state: Option<TrayState>,
    menu: MenuModel,
    /// The language the menu was built in.
    locale: String,
    last_menu: Instant,
    menu_pending: bool,
}

/// How often the menu may be rebuilt.
const MENU_THROTTLE: Duration = Duration::from_secs(1);

impl Tray {
    /// Creates the tray icon (on the main thread, once the event loop
    /// exists). Tray clicks and menu choices go to `on_action`.
    pub fn new(
        model: &Model,
        on_action: impl Fn(Action) + Send + Sync + Clone + 'static,
    ) -> Result<Self, String> {
        let menu = MenuModel::of(model);
        let mut builder = TrayIconBuilder::new()
            .with_id(crate::autostart::APP_ID)
            .with_title(crate::autostart::APP_NAME)
            .with_menu(Box::new(menu.build()))
            .with_tooltip(crate::autostart::APP_NAME);
        if let Some(icon) = tray_icon(StateIcon::Offline) {
            #[cfg(target_os = "macos")]
            {
                builder = builder.with_icon_templated(icon);
            }
            #[cfg(not(target_os = "macos"))]
            {
                builder = builder.with_icon(icon);
            }
        }
        let icon = builder.build().map_err(|e| e.to_string())?;
        let act = on_action.clone();
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
            if let Some(a) = Action::from_id(&e.id.0) {
                act(a);
            }
        })));
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| match e {
            // §4.3: a left click shows the window (Linux: the host sends
            // Activate; Windows and macOS also open the menu)
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } if !cfg!(target_os = "macos") => on_action(Action::Open),
            TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } => on_action(Action::OpenFirstFolder),
            _ => {}
        }));
        Ok(Self {
            icon,
            state: None,
            menu,
            locale: rust_i18n::locale().to_string(),
            last_menu: Instant::now(),
            menu_pending: false,
        })
    }

    /// Shows `state` and the menu of `model`. Returns when to call again
    /// for a throttled menu rebuild.
    /// Switches between coloured and monochrome icons.
    pub fn set_mono(&mut self, mono: bool) {
        if MONO.swap(mono, std::sync::atomic::Ordering::Relaxed) != mono {
            // redraw the icon on the next update
            self.state = None;
        }
    }

    pub fn update(&mut self, state: TrayState, model: &Model) -> Option<Duration> {
        if self.state.as_ref().map(|s| s.icon) != Some(state.icon)
            && let Err(e) = set_icon(&self.icon, state.icon)
        {
            log::warn!(target: "nextcloud.gui", "tray icon: {e}");
        }
        if self.state.as_ref().map(|s| &s.tooltip) != Some(&state.tooltip)
            && let Err(e) = self.icon.set_tooltip(Some(&state.tooltip))
        {
            log::warn!(target: "nextcloud.gui", "tray tooltip: {e}");
        }
        self.state = Some(state);

        let menu = MenuModel::of(model);
        let locale = rust_i18n::locale().to_string();
        if menu != self.menu || locale != self.locale {
            self.menu = menu;
            self.locale = locale;
            self.menu_pending = true;
        }
        if self.menu_pending {
            let since = self.last_menu.elapsed();
            if since < MENU_THROTTLE {
                return Some(MENU_THROTTLE - since);
            }
            self.icon.set_menu(Some(Box::new(self.menu.build())));
            self.last_menu = Instant::now();
            self.menu_pending = false;
        }
        None
    }
}

/// Whether a tray can be shown. On Linux that needs a
/// StatusNotifierWatcher on the session bus (missing on bare X11 window
/// managers and on GNOME without the AppIndicator extension, §4.4).
pub fn host_available() -> bool {
    #[cfg(all(unix, not(target_vendor = "apple")))]
    {
        let check = || -> zbus::Result<bool> {
            let conn = zbus::blocking::Connection::session()?;
            let dbus = zbus::blocking::fdo::DBusProxy::new(&conn)?;
            Ok(dbus.name_has_owner("org.kde.StatusNotifierWatcher".try_into()?)?)
        };
        check().unwrap_or(false)
    }
    #[cfg(not(all(unix, not(target_vendor = "apple"))))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_ids_round_trip() {
        for a in [
            Action::Open,
            Action::AddAccount,
            Action::PauseAll,
            Action::ResumeAll,
            Action::Settings,
            Action::Quit,
            Action::OpenFirstFolder,
            Action::OpenFolder("3".into()),
        ] {
            assert_eq!(Action::from_id(&a.id()), Some(a));
        }
        assert_eq!(Action::from_id("nonsense"), None);
    }

    #[test]
    fn long_labels_are_elided_in_the_middle() {
        assert_eq!(elide_middle("short", 10), "short");
        let e = elide_middle("abcdefghijklmnopqrstuvwxyz", 9);
        assert_eq!(e.chars().count(), 9);
        assert_eq!(e, "abcd…wxyz");
    }
}
