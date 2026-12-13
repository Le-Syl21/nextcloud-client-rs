// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The libcloudproviders export (`src/gui/cloudproviders/*`, v35.0.5):
//! each sync folder is an "account" of our cloud provider, which GNOME
//! Files lists in its sidebar with a status and a menu. This part has no
//! D-Bus: what each folder shows ([`AccountView`]), its menu
//! ([`menus`]) and what its actions do ([`action_for`]); [`dbus`] exports
//! it with the libcloudproviders protocol (the `Provider` and `Account`
//! interfaces under an object manager, the menu as `org.gtk.Menus`, the
//! actions as `org.gtk.Actions`).
//!
//! Files finds a provider through a key file in
//! `$XDG_DATA_DIRS/cloud-providers/` naming our bus name and object path
//! (`contrib/linux/io.github.le_syl21.nc_client.cloud-providers.ini`).

use std::collections::HashMap;

use nc_daemon::sync_result::SyncStatus;
use nc_daemon::ui_event::{CompletedItem, FolderSnapshot, ProgressSummary};
use rust_i18n::t;

use crate::model::Model;
use crate::tray::Action;

/// `LIBCLOUDPROVIDERS_DBUS_BUS_NAME`: ours, not the official client's
/// `com.nextcloudgmbh.Nextcloud`, so both can run.
pub const BUS_NAME: &str = crate::autostart::APP_ID;
/// `LIBCLOUDPROVIDERS_DBUS_OBJECT_PATH`.
pub const OBJECT_PATH: &str = "/io/github/le_syl21/nc_client";
/// `APPLICATION_ICON_NAME`: the icon of the .desktop file.
pub const ICON_NAME: &str = crate::autostart::APP_ID;

/// `CloudProvidersAccountStatus`.
pub mod status {
    pub const INVALID: i32 = 0;
    pub const IDLE: i32 = 1;
    pub const SYNCING: i32 = 2;
    pub const ERROR: i32 = 3;
}

/// How many recently changed files a folder keeps (`length() > 5`, then
/// one more is appended).
const RECENT_MAX: usize = 6;

/// One folder as Files shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountView {
    pub alias: String,
    /// The object name under the provider, numbered in the order the
    /// folders appeared (`_folder_index++`). Upstream's `"Folder/%1"`
    /// would list an empty `Folder` node among zbus' managed objects:
    /// `"Folder%1"` keeps the objects flat.
    pub object: String,
    /// `shortGuiLocalPath()`.
    pub name: String,
    /// `cleanPath()`.
    pub path: String,
    pub status: i32,
    pub status_details: String,
    /// The `pause` action's state.
    pub paused: bool,
    /// The account's server, for "Open in Browser".
    pub url: String,
    pub account: String,
    /// "Recently changed": the label and the full path (empty when the
    /// file is gone).
    pub recent: Vec<(String, String)>,
}

/// `Progress::asResultString(item)`, without the virtual file kinds the
/// completed item does not carry.
pub fn result_string(item: &CompletedItem) -> String {
    match item.instruction.as_str() {
        "Sync" | "New" | "TypeChange" => {
            if item.direction != "Up" {
                t!("cloud_downloaded").into_owned()
            } else {
                t!("cloud_uploaded").into_owned()
            }
        }
        "Conflict" => t!("cloud_conflict").into_owned(),
        "CaseClashConflict" => t!("cloud_case_clash").into_owned(),
        "Remove" => t!("cloud_deleted").into_owned(),
        "EvalRename" | "Rename" => t!("cloud_moved_to", target = item.rename_target).into_owned(),
        "Ignore" => t!("cloud_ignored").into_owned(),
        "StatError" => t!("cloud_stat_error").into_owned(),
        "Error" => t!("cloud_error").into_owned(),
        "UpdateMetadata" => t!("cloud_updated_metadata").into_owned(),
        "UpdateVfsMetadata" => t!("cloud_updated_vfs_metadata").into_owned(),
        "UpdateEncryptionMetadata" => t!("cloud_updated_e2ee_metadata").into_owned(),
        _ => t!("cloud_unknown").into_owned(),
    }
}

/// `shouldShowInRecentsMenu(item)`.
pub fn shows_in_recents(item: &CompletedItem) -> bool {
    item.status != "FileIgnored" && item.instruction != "Eval" && item.instruction != "None"
}

/// The progress line of `slotUpdateProgress` (the remote folder being
/// discovered is not in the progress summary).
pub fn progress_message(p: &ProgressSummary) -> String {
    let eta = p
        .eta_msecs
        .map(nc_sync::utility::duration_to_descriptive_string2);
    if p.total_size == 0 {
        let current = p.current_file;
        let total = p.total_files.max(current);
        match eta {
            Some(eta) => t!(
                "cloud_syncing_files_eta",
                current = current,
                total = total,
                eta = eta
            ),
            None => t!("cloud_syncing_files", current = current, total = total),
        }
        .into_owned()
    } else {
        let size = nc_sync::utility::octets_to_string(p.total_size);
        match eta {
            Some(eta) => t!("cloud_syncing_size_eta", size = size, eta = eta),
            None => t!("cloud_syncing_size", size = size),
        }
        .into_owned()
    }
}

/// The folders' numbers and their recently changed files: what the
/// wrappers keep between updates.
#[derive(Debug, Default)]
pub struct CloudProviders {
    index: HashMap<String, usize>,
    next_index: usize,
    recent: HashMap<String, Vec<(String, String)>>,
}

impl CloudProviders {
    /// `slotUpdateProgress` with a completed item: the "Recently changed"
    /// entry, labelled "file (result, hh:mm)". `folder_path` is the
    /// folder's local path; `time` the current time as "hh:mm".
    pub fn item_completed(
        &mut self,
        alias: &str,
        folder_path: &str,
        item: &CompletedItem,
        time: &str,
    ) {
        if !shows_in_recents(item) {
            return;
        }
        let label = t!(
            "cloud_recent_label",
            file = item.file,
            result = result_string(item),
            time = time
        )
        .into_owned();
        let full = format!("{}/{}", folder_path.trim_end_matches('/'), item.file);
        let list = self.recent.entry(alias.to_owned()).or_default();
        if std::path::Path::new(&full).exists() {
            if list.len() >= RECENT_MAX {
                list.remove(0);
            }
            list.push((label, full));
        } else {
            // Upstream appends gone files without trimming; the list stays
            // bounded here.
            if list.len() >= RECENT_MAX {
                list.remove(0);
            }
            list.push((label, String::new()));
        }
    }

    /// `slotFolderListChanged`: the views of the current folders. Folders
    /// keep their number while they exist; new ones take the next.
    pub fn views(&mut self, model: &Model, home: &str) -> Vec<AccountView> {
        let aliases: Vec<&str> = model
            .snapshot
            .folders
            .iter()
            .map(|f| f.alias.as_str())
            .collect();
        self.index.retain(|a, _| aliases.contains(&a.as_str()));
        self.recent.retain(|a, _| aliases.contains(&a.as_str()));
        model
            .snapshot
            .folders
            .iter()
            .map(|f| {
                let n = *self.index.entry(f.alias.clone()).or_insert_with(|| {
                    self.next_index += 1;
                    self.next_index - 1
                });
                let account = model.account(&f.account);
                let state = account.map(|a| a.state_string.as_str()).unwrap_or_default();
                let (status, details) = folder_status(f, state);
                AccountView {
                    alias: f.alias.clone(),
                    object: format!("Folder{n}"),
                    name: nc_daemon::tray_status::short_gui_local_path(&f.local_path, home),
                    path: nc_platform::paths::clean_path(&f.local_path),
                    status,
                    status_details: details,
                    paused: f.paused,
                    url: account.map(|a| a.url.clone()).unwrap_or_default(),
                    account: f.account.clone(),
                    recent: self.recent.get(&f.alias).cloned().unwrap_or_default(),
                }
            })
            .collect()
    }
}

/// The status and its details (`updateStatusText`: "account state -
/// text"): paused, syncing with its progress, or the last result.
fn folder_status(f: &FolderSnapshot, account_state: &str) -> (i32, String) {
    let details = |text: &str| format!("{account_state} - {text}");
    if f.paused {
        // updatePauseStatus
        return (status::ERROR, details(&t!("cloud_sync_paused")));
    }
    if f.syncing {
        let text = match &f.progress {
            Some(p) => progress_message(p),
            None => t!("cloud_syncing").into_owned(),
        };
        return (status::SYNCING, details(&text));
    }
    match f.status {
        SyncStatus::Success | SyncStatus::Problem => (status::IDLE, details(&f.status_string)),
        // Not synced yet: what the wrapper shows after its constructor.
        SyncStatus::Undefined
        | SyncStatus::NotYetStarted
        | SyncStatus::SyncPrepare
        | SyncStatus::SyncRunning => (status::SYNCING, details(&t!("cloud_syncing"))),
        _ => (status::ERROR, details(&f.status_string)),
    }
}

/// An item of an exported menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuItem {
    /// A label with its action (`cloudprovider.<name>`) and string target.
    Item {
        label: String,
        action: Option<String>,
        target: Option<String>,
    },
    /// A section: the menu number it links to.
    Section(u32),
    /// A submenu with its label.
    Submenu(String, u32),
}

/// The menu number of "Recently changed" (its items change).
pub const RECENT_MENU: u32 = 4;

fn item(label: String, action: &str) -> MenuItem {
    MenuItem::Item {
        label,
        action: Some(format!("cloudprovider.{action}")),
        target: None,
    }
}

/// `getMenuModel()`: menu 0 holds five sections (1, 2, 3, 5, 6); menu 3
/// links the "Recently changed" submenu, menu [`RECENT_MENU`].
pub fn menus(recent: &[(String, String)]) -> Vec<Vec<MenuItem>> {
    let recent_items = if recent.is_empty() {
        vec![MenuItem::Item {
            label: t!("cloud_no_recent").into_owned(),
            action: None,
            target: None,
        }]
    } else {
        recent
            .iter()
            .map(|(label, path)| MenuItem::Item {
                label: label.clone(),
                action: Some("cloudprovider.showfile".to_owned()),
                target: Some(path.clone()),
            })
            .collect()
    };
    vec![
        vec![
            MenuItem::Section(1),
            MenuItem::Section(2),
            MenuItem::Section(3),
            MenuItem::Section(5),
            MenuItem::Section(6),
        ],
        vec![item(
            t!("cloud_open_desktop", app = crate::autostart::APP_NAME).into_owned(),
            "openmaindialog",
        )],
        vec![item(t!("cloud_open_browser").into_owned(), "openwebsite")],
        vec![MenuItem::Submenu(
            t!("cloud_recent").into_owned(),
            RECENT_MENU,
        )],
        recent_items,
        vec![item(t!("cloud_pause").into_owned(), "pause")],
        vec![
            item(t!("cloud_help").into_owned(), "openhelp"),
            item(t!("cloud_settings").into_owned(), "opensettings"),
            item(t!("cloud_log_out").into_owned(), "logout"),
            item(t!("cloud_quit").into_owned(), "quit"),
        ],
    ]
}

/// The actions (`GActionEntry actions[]`): name and whether it takes a
/// string parameter. `pause` has a boolean state.
pub const ACTIONS: &[(&str, bool)] = &[
    ("openmaindialog", false),
    ("openwebsite", false),
    ("quit", false),
    ("logout", false),
    ("openfolder", false),
    ("showfile", true),
    ("openhelp", false),
    ("opensettings", false),
    ("openrecentfile", true),
    ("pause", false),
];

/// What an activated action asks of the application (`activate_action_*`).
pub fn action_for(name: &str, parameter: Option<&str>, view: &AccountView) -> Option<Action> {
    Some(match name {
        "openhelp" => Action::OpenLink(crate::app::HOME_PAGE.to_owned()),
        "opensettings" => Action::Settings,
        "openmaindialog" => Action::Open,
        // activate_action_openrecentfile opens the account too.
        "openwebsite" | "openrecentfile" => Action::OpenLink(view.url.clone()),
        "openfolder" => Action::OpenFolder(view.alias.clone()),
        "showfile" => Action::ShowFile(parameter.filter(|p| !p.is_empty())?.to_owned()),
        "logout" => Action::LogOut(view.account.clone()),
        "quit" => Action::Quit,
        // activate_action_pause: the state flips and the folder follows.
        "pause" => Action::SetFolderPaused(view.alias.clone(), !view.paused),
        _ => return None,
    })
}

#[cfg(all(unix, not(target_vendor = "apple")))]
pub mod dbus;

#[cfg(test)]
mod tests;
