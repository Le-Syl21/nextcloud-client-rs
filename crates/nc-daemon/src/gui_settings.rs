// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The client-wide settings of the official client's General and Advanced
//! pages (`generalsettings.cpp`, `advancedsettings.cpp`), read and written
//! for a GUI through the control endpoint (`get-settings`,
//! `set-settings`): the same keys, in the same groups, with the same
//! defaults as `ConfigFile`, so the official client reads what we write.

use serde_json::{Map, Value, json};

use crate::config_file::{APP_NAME, ConfigFile};
use crate::settings::Settings;

/// The kind of a setting's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Bool,
    /// An integer, with its minimum.
    Int(i64),
}

/// One editable key: its name in the control protocol, its key in the
/// configuration file, its kind.
#[derive(Clone, Copy, Debug)]
pub struct Key {
    pub name: &'static str,
    pub kind: Kind,
}

/// The keys a GUI may change. `remotePollInterval` lives in the
/// `[Nextcloud]` group (`ConfigFile`'s connection keys), the others in
/// `[General]`.
pub const KEYS: &[Key] = &[
    // General
    Key {
        name: "launchOnSystemStartup",
        kind: Kind::Bool,
    },
    Key {
        name: "monoIcons",
        kind: Kind::Bool,
    },
    Key {
        name: "optionalServerNotifications",
        kind: Kind::Bool,
    },
    Key {
        name: "showChatNotifications",
        kind: Kind::Bool,
    },
    Key {
        name: "showCallNotifications",
        kind: Kind::Bool,
    },
    Key {
        name: "showQuotaWarningNotifications",
        kind: Kind::Bool,
    },
    Key {
        name: "logToTemporaryLogDir",
        kind: Kind::Bool,
    },
    // Advanced
    Key {
        name: "useNewBigFolderSizeLimit",
        kind: Kind::Bool,
    },
    Key {
        name: "newBigFolderSizeLimit",
        kind: Kind::Int(0),
    },
    Key {
        name: "notifyExistingFoldersOverLimit",
        kind: Kind::Bool,
    },
    Key {
        name: "stopSyncingExistingFoldersOverLimit",
        kind: Kind::Bool,
    },
    Key {
        name: "confirmExternalStorage",
        kind: Kind::Bool,
    },
    Key {
        name: "moveToTrash",
        kind: Kind::Bool,
    },
    Key {
        name: "showInExplorerNavigationPane",
        kind: Kind::Bool,
    },
    Key {
        name: "remotePollInterval",
        kind: Kind::Int(5_000),
    },
];

fn file_key(name: &str) -> String {
    if name == "remotePollInterval" {
        format!("{APP_NAME}/{name}")
    } else {
        name.to_owned()
    }
}

/// The current values, defaults included (`ConfigFile`'s getters). Also
/// read-only values a GUI needs for its virtual files entries:
/// `showExperimentalOptions`, `showVirtualFilesOption`
/// (`Theme::showVirtualFilesOption`) and `bestAvailableVfsMode`.
pub fn read(settings: &Settings) -> Value {
    let cfg = ConfigFile::new(settings);
    let (use_limit, limit) = cfg.new_big_folder_size_limit();
    let b = |key: &str, default: bool| settings.bool_or(key, default);
    json!({
        "launchOnSystemStartup": b("launchOnSystemStartup", false),
        "monoIcons": b("monoIcons", cfg!(target_os = "macos")),
        "optionalServerNotifications": b("optionalServerNotifications", true),
        "showChatNotifications": b("showChatNotifications", true),
        "showCallNotifications": b("showCallNotifications", true),
        "showQuotaWarningNotifications": b("showQuotaWarningNotifications", true),
        "logToTemporaryLogDir": b("logToTemporaryLogDir", false),
        "useNewBigFolderSizeLimit": use_limit,
        "newBigFolderSizeLimit": limit,
        "notifyExistingFoldersOverLimit": cfg.notify_existing_folders_over_limit(),
        "stopSyncingExistingFoldersOverLimit": cfg.stop_syncing_existing_folders_over_limit(),
        "confirmExternalStorage": cfg.confirm_external_storage(),
        "moveToTrash": cfg.move_to_trash(),
        "showInExplorerNavigationPane": cfg.show_in_explorer_navigation_pane(),
        "remotePollInterval": cfg.remote_poll_interval().as_millis() as i64,
        "showExperimentalOptions": cfg.show_experimental_options(),
        "showVirtualFilesOption": cfg.show_virtual_files_option(),
        "bestAvailableVfsMode": nc_sync::vfs::best_available_vfs_mode().as_str(),
    })
}

/// Writes `values` into `settings`; an unknown key or a value of the wrong
/// kind refuses the whole change.
pub fn write(settings: &mut Settings, values: &Map<String, Value>) -> Result<(), String> {
    let mut checked = Vec::new();
    for (name, value) in values {
        let Some(key) = KEYS.iter().find(|k| k.name == name) else {
            return Err(format!("unknown setting: {name}"));
        };
        let v: crate::settings::Value = match (key.kind, value) {
            (Kind::Bool, Value::Bool(b)) => (*b).into(),
            (Kind::Int(min), Value::Number(n)) => match n.as_i64() {
                Some(i) if i >= min => i.into(),
                _ => return Err(format!("{name}: expected an integer from {min}")),
            },
            (Kind::Bool, _) => return Err(format!("{name}: expected true or false")),
            (Kind::Int(min), _) => return Err(format!("{name}: expected an integer from {min}")),
        };
        checked.push((file_key(name), v));
    }
    for (key, v) in checked {
        settings.set_value(&key, v);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_round_trip() {
        let mut s = Settings::new();
        let v = read(&s);
        assert_eq!(v["newBigFolderSizeLimit"], 500);
        assert_eq!(v["useNewBigFolderSizeLimit"], true);
        assert_eq!(v["remotePollInterval"], 30_000);
        assert_eq!(v["moveToTrash"], false);

        let change = json!({"moveToTrash": true, "newBigFolderSizeLimit": 200,
            "remotePollInterval": 60000});
        write(&mut s, change.as_object().unwrap()).unwrap();
        let v = read(&s);
        assert_eq!(v["moveToTrash"], true);
        assert_eq!(v["newBigFolderSizeLimit"], 200);
        assert_eq!(v["remotePollInterval"], 60_000);
        assert_eq!(
            s.raw_value("Nextcloud/remotePollInterval").as_deref(),
            Some("60000")
        );
    }

    #[test]
    fn refuses_unknown_keys_and_bad_values() {
        let mut s = Settings::new();
        for bad in [
            json!({"timeout": 3}),
            json!({"moveToTrash": 1}),
            json!({"remotePollInterval": 100}),
            json!({"moveToTrash": true, "nope": true}),
            json!({"showExperimentalOptions": true}),
        ] {
            assert!(write(&mut s, bad.as_object().unwrap()).is_err(), "{bad}");
        }
        assert!(!s.contains("moveToTrash"));
    }
}
