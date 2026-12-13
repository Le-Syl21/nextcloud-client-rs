// SPDX-FileCopyrightText: 2022 Nextcloud GmbH and Nextcloud contributors
// SPDX-License-Identifier: GPL-2.0-or-later
//
// The folder and server side of upstream `ShareModel::updateData()` and
// `ShareModel::slotPropfindReceived()` (`src/gui/filedetails/sharemodel.cpp`,
// nextcloud/desktop v35.0.5): the GUI's share model asks the engine which
// folder, server path and permissions a local file has; the shares
// themselves go through generic OCS requests.

//! The `share-info` request: what the share dialog needs to know about a
//! local file before it lists its shares.

use nc_dav::capabilities::Capabilities;
use nc_journal::remote_permissions::Permission;
use nc_sync::vfs::VfsMode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::folder_man::FolderMan;

/// `ShareModel::SharedItemType`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SharedItemType {
    #[default]
    File,
    Folder,
    EncryptedFile,
    EncryptedFolder,
    EncryptedTopLevelFolder,
}

/// The sharing capabilities the share dialog reads
/// (`Capabilities::share*()`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SharingCapabilities {
    /// `isValid()`.
    pub valid: bool,
    pub api: bool,
    pub email_password_enforced: bool,
    pub public_link: bool,
    pub public_link_ask_optional_password: bool,
    pub public_link_enforce_password: bool,
    pub public_link_enforce_expire_date: bool,
    pub public_link_expire_date_days: i32,
    pub internal_enforce_expire_date: bool,
    pub internal_expire_date_days: i32,
    pub remote_enforce_expire_date: bool,
    pub remote_expire_date_days: i32,
    pub resharing: bool,
    pub default_permissions: i32,
}

impl SharingCapabilities {
    pub fn of(caps: &Capabilities) -> Self {
        Self {
            valid: caps.is_valid(),
            api: caps.share_api(),
            email_password_enforced: caps.share_email_password_enforced(),
            public_link: caps.share_public_link(),
            public_link_ask_optional_password: caps.share_public_link_ask_optional_password(),
            public_link_enforce_password: caps.share_public_link_enforce_password(),
            public_link_enforce_expire_date: caps.share_public_link_enforce_expire_date(),
            public_link_expire_date_days: caps.share_public_link_expire_date_days(),
            internal_enforce_expire_date: caps.share_internal_enforce_expire_date(),
            internal_expire_date_days: caps.share_internal_expire_date_days(),
            remote_enforce_expire_date: caps.share_remote_enforce_expire_date(),
            remote_expire_date_days: caps.share_remote_expire_date_days(),
            resharing: caps.share_resharing(),
            default_permissions: caps.share_default_permissions(),
        }
    }
}

/// The answer of `share-info`, before its `ok`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShareInfo {
    /// The account id.
    pub account: String,
    /// The server URL (`Account::url()`).
    pub account_url: String,
    /// `Account::davUser()`.
    pub dav_user: String,
    /// `Account::displayName()` (`user@host`), for the owner avatar.
    pub account_display_name: String,
    /// The local path asked for.
    pub local_path: String,
    /// `_sharePath`: the server path, from the user's root.
    pub share_path: String,
    /// `_maxSharingPermissions` (the `share-permissions` the server sent
    /// when it sent them, else the default permissions when the journal
    /// allows resharing).
    pub max_sharing_permissions: i32,
    pub shared_item_type: SharedItemType,
    /// `_isShareDisabledEncryptedFolder`.
    pub share_disabled_encrypted_folder: bool,
    /// `numericFileId()` of the journal record.
    pub numeric_file_id: String,
    /// The `fileid` the server sent (empty when the `PROPFIND` failed).
    pub file_id: String,
    /// `_privateLinkUrl` (`Account::internalLinkUrl(fileId)`), empty when
    /// the server sent no file id.
    pub private_link_url: String,
    /// The error of a failed `PROPFIND` (`serverError`), empty otherwise.
    pub propfind_error: String,
    pub capabilities: SharingCapabilities,
}

/// `Account::internalLinkUrl(fileId)`: `<url>/index.php/f/<fileId>`.
pub fn internal_link_url(account_url: &str, file_id: &str) -> String {
    format!(
        "{}/index.php/f/{file_id}",
        account_url.trim_end_matches('/')
    )
}

/// `_sharePath`: the folder's remote path and the path relative to the
/// folder, without the suffix of a suffix virtual file.
pub fn share_path(
    remote_path_trailing_slash: &str,
    rel_path: &str,
    vfs_suffix: Option<&str>,
) -> String {
    let mut path = format!("{remote_path_trailing_slash}{rel_path}");
    if let Some(suffix) = vfs_suffix.filter(|s| !s.is_empty())
        && path.ends_with(suffix)
    {
        path.truncate(path.len() - suffix.len());
    }
    path
}

/// Answers `share-info` for `local_path`.
pub fn start(fm: &FolderMan, local_path: &str, reply: tokio::sync::oneshot::Sender<Value>) {
    let fail = |reply: tokio::sync::oneshot::Sender<Value>, e: &str| {
        let _ = reply.send(json!({"ok": false, "error": e}));
    };
    let Some(folder) = fm.folder_for_path(local_path) else {
        return fail(reply, "no-folder");
    };
    let account = folder.account().clone();
    let caps = SharingCapabilities::of(&account.capabilities());
    if !caps.valid || !caps.api {
        return fail(reply, "sharing-disabled");
    }
    let clean = nc_sync::touched_files::clean_path(local_path);
    let rel_path: String = clean
        .chars()
        .skip(folder.clean_path().chars().count() + 1)
        .collect();
    let record = folder
        .journal()
        .get_file_record(rel_path.as_bytes())
        .ok()
        .flatten()
        .filter(|r| r.is_valid());
    // lets assume the good
    let resharing_allowed = !record.as_ref().is_some_and(|r| {
        !r.remote_perm.is_null() && !r.remote_perm.has_permission(Permission::CanReshare)
    });
    let suffix = record
        .as_ref()
        .filter(|r| r.is_virtual_file() && folder.vfs().mode() == VfsMode::WithSuffix)
        .map(|_| folder.vfs().file_suffix().to_owned());
    let share_path = share_path(
        &folder.remote_path_trailing_slash(),
        &rel_path,
        suffix.as_deref(),
    );
    let shared_item_type = match &record {
        Some(r) if r.is_directory() && r.is_e2e_encrypted() => {
            if r.e2e_mangled_name.is_empty() {
                SharedItemType::EncryptedTopLevelFolder
            } else {
                SharedItemType::EncryptedFolder
            }
        }
        Some(r) if r.is_directory() => SharedItemType::Folder,
        Some(r) if r.is_e2e_encrypted() => SharedItemType::EncryptedFile,
        Some(_) => SharedItemType::File,
        // Not synced yet: what the disk says.
        None if std::path::Path::new(&clean).is_dir() => SharedItemType::Folder,
        None => SharedItemType::File,
    };
    let share_disabled_encrypted_folder = record.as_ref().is_some_and(|r| {
        r.is_e2e_encrypted()
            && (shared_item_type != SharedItemType::EncryptedTopLevelFolder
                || (r.e2e_encryption_status as i32)
                    < (nc_journal::csync::JournalDbEncryptionStatus::EncryptedMigratedV2_0 as i32))
    });
    let mut info = ShareInfo {
        account: folder.account_id().to_owned(),
        account_url: account.url().to_credential_free_string(),
        dav_user: account.dav_user(),
        account_display_name: account.display_name(),
        local_path: local_path.to_owned(),
        share_path: share_path.clone(),
        max_sharing_permissions: if resharing_allowed {
            caps.default_permissions
        } else {
            0
        },
        shared_item_type,
        share_disabled_encrypted_folder,
        numeric_file_id: record
            .as_ref()
            .map(|r| String::from_utf8_lossy(r.numeric_file_id()).into_owned())
            .unwrap_or_default(),
        capabilities: caps,
        ..Default::default()
    };
    tokio::task::spawn_local(async move {
        let opts = nc_dav::jobs::JobOptions {
            timeout: std::time::Duration::from_secs(10),
            ..Default::default()
        };
        match nc_dav::jobs::propfind(
            &account,
            &share_path,
            &[
                "http://open-collaboration-services.org/ns:share-permissions",
                // numeric file id for fallback private link generation
                "http://owncloud.org/ns:fileid",
                "http://owncloud.org/ns:owner-id",
                "http://owncloud.org/ns:owner-display-name",
            ],
            &opts,
        )
        .await
        {
            Ok(values) => {
                // slotPropfindReceived
                if let Some(p) = values.get("share-permissions").filter(|p| !p.is_empty()) {
                    info.max_sharing_permissions = p.trim().parse().unwrap_or(0);
                }
                info.file_id = values.get("fileid").cloned().unwrap_or_default();
                info.private_link_url = internal_link_url(&info.account_url, &info.file_id);
            }
            Err(r) => info.propfind_error = r.error_string(),
        }
        let mut v = serde_json::to_value(&info).unwrap_or_default();
        v["ok"] = Value::Bool(true);
        let _ = reply.send(v);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_path_strips_the_virtual_file_suffix() {
        assert_eq!(share_path("/", "a/b.txt", None), "/a/b.txt");
        assert_eq!(
            share_path("/Docs/", "b.txt.nextcloud", Some(".nextcloud")),
            "/Docs/b.txt"
        );
        assert_eq!(
            share_path("/Docs/", "b.txt", Some(".nextcloud")),
            "/Docs/b.txt"
        );
        assert_eq!(share_path("/Docs/", "b.txt", Some("")), "/Docs/b.txt");
    }

    #[test]
    fn internal_link() {
        assert_eq!(
            internal_link_url("https://cloud.example.com/", "42"),
            "https://cloud.example.com/index.php/f/42"
        );
    }

    #[test]
    fn sharing_capabilities() {
        let caps = Capabilities::from_json(json!({
            "files_sharing": {
                "api_enabled": true,
                "default_permissions": 19,
                "resharing": true,
                "public": {
                    "enabled": true,
                    "password": {"enforced": true, "askForOptionalPassword": false},
                    "expire_date": {"enabled": true, "days": 7, "enforced": true},
                    "expire_date_internal": {"days": 30, "enforced": false},
                    "expire_date_remote": {"days": 25, "enforced": true},
                },
                "sharebymail": {"password": {"enforced": true}},
            }
        }));
        let s = SharingCapabilities::of(&caps);
        assert!(s.valid && s.api && s.public_link && s.resharing);
        assert!(s.public_link_enforce_password && s.email_password_enforced);
        assert!(!s.public_link_ask_optional_password);
        assert!(s.public_link_enforce_expire_date);
        assert_eq!(s.public_link_expire_date_days, 7);
        assert!(!s.internal_enforce_expire_date);
        assert_eq!(s.internal_expire_date_days, 30);
        assert!(s.remote_enforce_expire_date);
        assert_eq!(s.remote_expire_date_days, 25);
        assert_eq!(s.default_permissions, 19);
        // Older servers: the API and link sharing are assumed enabled.
        let old = SharingCapabilities::of(&Capabilities::from_json(json!({"files_sharing": {}})));
        assert!(old.api && old.public_link);
        let off = SharingCapabilities::of(&Capabilities::from_json(json!({
            "files_sharing": {"api_enabled": false, "public": {"enabled": true}}
        })));
        assert!(!off.api && !off.public_link);
    }
}
