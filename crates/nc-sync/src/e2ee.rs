// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The engine side of end-to-end encryption: `EncryptedFolderMetadataHandler`
//! (fetching the metadata of an encrypted folder) and the root lookup of
//! `FolderMetadata` (`startFetchRootE2eeFolderMetadata`), from
//! nextcloud/desktop v34.0.5 (docs/e2ee-plan.md, phase E4).
//!
//! Only the read side is here: writing (locking, metadata upload) is
//! phase E5.

use std::future::Future;
use std::pin::Pin;

use nc_dav::account::Account;
use nc_dav::client_status::ClientStatusReportingStatus;
use nc_dav::jobs::{JobOptions, Target};
use nc_e2ee::metadata::{FolderMetadata, FolderType, RootEncryptedFolderInfo};
use nc_journal::utility::{no_leading_slash_path, no_trailing_slash_path, trailing_slash_path};

use crate::utility::full_remote_path_to_remote_sync_root_relative;
use nc_journal::csync::ItemEncryptionStatus;

const LOG: &str = "nextcloud.sync.propagator.encryptedfoldermetadatahandler";

/// `Constants::e2EeTagSize`: the GCM tag appended to an encrypted file.
pub const E2EE_TAG_SIZE: i64 = 16;

/// `fetchFinished(code, message)` when the code is not 200.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetadataFetchError {
    /// HTTP status, `-1` for a local failure.
    pub code: i32,
    pub message: String,
}

/// The metadata of a folder and its numeric file id (`_folderId`).
#[derive(Debug)]
pub struct FetchedFolderMetadata {
    pub metadata: FolderMetadata,
    pub folder_id: String,
}

/// `fromMedataVersionToItemEncryptionStatus` on the journal value of
/// [`nc_e2ee::metadata::MetadataVersion::item_encryption_status`].
pub fn item_encryption_status(status: i32) -> ItemEncryptionStatus {
    match status {
        3 => ItemEncryptionStatus::EncryptedMigratedV2_0,
        2 => ItemEncryptionStatus::EncryptedMigratedV1_2,
        1 => ItemEncryptionStatus::Encrypted,
        _ => ItemEncryptionStatus::NotEncrypted,
    }
}

/// `FolderMetadata`'s `_remoteFolderRoot`.
fn normalized_root(remote_folder_root: &str) -> String {
    no_leading_slash_path(no_trailing_slash_path(remote_folder_root)).to_owned()
}

/// `new FolderMetadata(account, remoteFolderRoot, metadata, rootInfo,
/// signature, folderType)` until `setupComplete`: for a nested folder
/// whose root keys are not known yet, the root folder's metadata is
/// fetched first (`startFetchRootE2eeFolderMetadata`).
pub fn folder_metadata<'a>(
    account: &'a Account,
    remote_folder_root: &'a str,
    metadata: Vec<u8>,
    signature: Vec<u8>,
    mut root_info: RootEncryptedFolderInfo,
    folder_type: FolderType,
) -> Pin<Box<dyn Future<Output = FolderMetadata> + 'a>> {
    Box::pin(async move {
        if root_info.needs_root_fetch(folder_type) {
            // startFetchRootE2eeFolderMetadata
            let root = normalized_root(remote_folder_root);
            let path = format!("{}{}", trailing_slash_path(&root), root_info.path);
            let fetched = fetch_metadata(
                account,
                &path,
                remote_folder_root,
                "/",
                Some(RootEncryptedFolderInfo::make_default()),
                true,
            )
            .await;
            // slotRootE2eeFolderMetadataReceived
            let root_metadata = match fetched {
                Ok(f) => Some(f.metadata),
                Err(e) => {
                    log::warn!(target: LOG, "Could not fetch root folder metadata {} {}", e.code, e.message);
                    account
                        .report_client_status(ClientStatusReportingStatus::E2EeErrorGeneralError);
                    None
                }
            };
            root_info.apply_fetched_root(root_metadata.as_ref(), &metadata);
        }
        let m = FolderMetadata::from_existing(
            account.e2e_context(),
            &metadata,
            &root_info,
            &signature,
            folder_type,
        );
        if m.error_reported() {
            account.report_client_status(ClientStatusReportingStatus::E2EeErrorGeneralError);
        }
        m
    })
}

/// `EncryptedFolderMetadataHandler(account, folderFullRemotePath,
/// remoteFolderRoot, journal, pathForTopLevelFolder)` then
/// `fetchMetadata(fetchMode)` (or `fetchMetadata(rootInfo, fetchMode)`
/// with `root_info`): the folder's file id by PROPFIND, then its metadata.
/// `allow_empty_metadata` is `FetchMode::AllowEmptyMetadata` (a 404 gives
/// new, empty metadata).
pub async fn fetch_metadata(
    account: &Account,
    folder_full_remote_path: &str,
    remote_folder_root: &str,
    path_for_top_level_folder: &str,
    root_info: Option<RootEncryptedFolderInfo>,
    allow_empty_metadata: bool,
) -> Result<FetchedFolderMetadata, MetadataFetchError> {
    let folder = normalized_root(folder_full_remote_path);
    let root = normalized_root(remote_folder_root);
    let root_info = match root_info {
        Some(info) => info,
        None => {
            let relative = full_remote_path_to_remote_sync_root_relative(&folder, &root);
            RootEncryptedFolderInfo::new(RootEncryptedFolderInfo::create_root_path(
                &relative,
                path_for_top_level_folder,
            ))
        }
    };
    if root_info.path.is_empty() {
        log::warn!(target: LOG, "Error fetching metadata for {folder}. Invalid rootEncryptedFolderInfo!");
        return Err(MetadataFetchError {
            code: -1,
            message: "Error fetching metadata.".to_owned(),
        });
    }
    let opts = JobOptions::default();
    // fetchFolderEncryptedId
    log::debug!(target: LOG, "Folder is encrypted, let's get the Id from it.");
    let folder_id = match nc_dav::jobs::ls_col(
        account,
        &Target::Dav(folder.clone()),
        &["resourcetype", "http://owncloud.org/ns:fileid"],
        &opts,
    )
    .await
    {
        Ok((listing, _)) => {
            let Some(first) = listing.subfolders.first() else {
                return Err(MetadataFetchError {
                    code: -1,
                    message: "Error fetching encrypted folder ID.".to_owned(),
                });
            };
            let info = listing.folder_infos.get(first).cloned().unwrap_or_default();
            String::from_utf8_lossy(&info.file_id).into_owned()
        }
        Err(reply) => {
            log::warn!(target: LOG, "Error retrieving the Id of the encrypted folder.");
            return Err(MetadataFetchError {
                code: i32::from(reply.http_status),
                message: reply.error_string(),
            });
        }
    };
    // startFetchMetadata
    log::debug!(target: LOG, "Received id of folder. Fetching metadata...");
    let (raw, signature) = match nc_dav::e2ee_jobs::get_metadata(account, &folder_id, &opts).await {
        Ok(f) => (f.json, f.signature),
        Err(e) => {
            // slotMetadataReceivedError: with AllowEmptyMetadata a 404
            // means the folder has no metadata yet.
            if !(allow_empty_metadata && e.code == 404) {
                log::warn!(target: LOG, "Error fetching metadata for folder {folder}");
                return Err(MetadataFetchError {
                    code: i32::from(e.code),
                    message: "Error fetching metadata.".to_owned(),
                });
            }
            log::warn!(target: LOG, "Error Getting the encrypted metadata. Pretend we got empty metadata. In case when posting it for the first time.");
            (Vec::new(), Vec::new())
        }
    };
    let folder_type = if root_info.path == "/" {
        FolderType::Root
    } else {
        FolderType::Nested
    };
    let metadata = folder_metadata(
        account,
        remote_folder_root,
        raw,
        signature,
        root_info,
        folder_type,
    )
    .await;
    if !metadata.is_valid() {
        log::warn!(target: LOG, "Error parsing or decrypting metadata for folder {folder}");
        return Err(MetadataFetchError {
            code: -1,
            message: "Error parsing or decrypting metadata.".to_owned(),
        });
    }
    Ok(FetchedFolderMetadata {
        metadata,
        folder_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encryption_status_from_metadata_version() {
        use nc_e2ee::metadata::MetadataVersion as V;
        assert_eq!(
            item_encryption_status(V::Version2_1.item_encryption_status()),
            ItemEncryptionStatus::EncryptedMigratedV2_0
        );
        assert_eq!(
            item_encryption_status(V::Version1_2.item_encryption_status()),
            ItemEncryptionStatus::EncryptedMigratedV1_2
        );
        assert_eq!(
            item_encryption_status(V::Version1.item_encryption_status()),
            ItemEncryptionStatus::Encrypted
        );
        assert_eq!(
            item_encryption_status(V::VersionUndefined.item_encryption_status()),
            ItemEncryptionStatus::NotEncrypted
        );
    }
}
