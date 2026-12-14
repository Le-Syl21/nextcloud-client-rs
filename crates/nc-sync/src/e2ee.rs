// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The engine side of end-to-end encryption: `EncryptedFolderMetadataHandler`
//! (fetching, locking and uploading the metadata of an encrypted folder),
//! the folder lock jobs with their journal bookkeeping
//! (`LockEncryptFolderApiJob`, `UnlockEncryptFolderApiJob`) and the root
//! lookup of `FolderMetadata` (`startFetchRootE2eeFolderMetadata`), from
//! nextcloud/desktop v34.0.5 (docs/e2ee-plan.md, phases E4 and E5).

use std::future::Future;
use std::pin::Pin;

use nc_dav::account::Account;
use nc_dav::client_status::ClientStatusReportingStatus;
use nc_dav::jobs::{JobOptions, Target};
use nc_e2ee::Certificate;
use nc_e2ee::metadata::{FolderMetadata, FolderType, RootEncryptedFolderInfo};
use nc_journal::utility::{no_leading_slash_path, no_trailing_slash_path, trailing_slash_path};

use crate::utility::full_remote_path_to_remote_sync_root_relative;
use nc_journal::csync::ItemEncryptionStatus;
use nc_journal::journal::SyncJournalDb;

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
    /// `_isNewMetadataCreated`: the folder had no metadata (404 with
    /// `AllowEmptyMetadata`), so the first upload is a POST.
    pub is_new: bool,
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
    let mut is_new = false;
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
            is_new = true;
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
        is_new,
    })
}

/// The token of a lock taken by this client, as kept in
/// `e2EeLockedFolders`: `base64(RSA-OAEP(token))` with the user's
/// certificate. Reading it back gives `base64(token)`; upstream unlocks
/// with that text, which the server refuses, so a stale lock only goes away
/// when it expires. It is decoded here (D9).
fn stored_lock_token(account: &Account, stored: &[u8]) -> Option<String> {
    let keys = account.e2e()?;
    let b64 = nc_e2ee::keys::decrypt_string_asymmetric(&keys.private_key, stored)?;
    let token = nc_e2ee::helper::from_b64(b64.as_bytes());
    Some(String::from_utf8_lossy(&token).into_owned())
}

/// `UnlockEncryptFolderApiJob` with its journal side: any answer drops the
/// stored token. `rollback` is `setShouldRollbackMetadataChanges(true)`
/// (`?abort=true`). Returns the HTTP status (0 without an answer).
pub async fn unlock_encrypt_folder(
    account: &Account,
    journal: &SyncJournalDb,
    folder_id: &str,
    token: &str,
    rollback: bool,
) -> u16 {
    let status = nc_dav::e2ee_jobs::unlock_folder(
        account,
        folder_id,
        token,
        rollback,
        &JobOptions::default(),
    )
    .await;
    if status != 0 {
        journal.delete_e2ee_locked_folder(folder_id.as_bytes());
    }
    status
}

/// `LockEncryptFolderApiJob`: a lock this client left behind on the folder
/// is lifted first (with rollback), then the folder is locked and the
/// token kept, encrypted, in the journal until the unlock.
pub async fn lock_encrypt_folder(
    account: &Account,
    journal: &SyncJournalDb,
    folder_id: &str,
    counter: u64,
) -> Result<String, nc_dav::e2ee_jobs::E2eeJobError> {
    let stored = journal.e2ee_locked_folder(folder_id.as_bytes());
    if !stored.is_empty() {
        log::debug!(target: LOG, "lock folder started for {folder_id} but we need to first lift the previous lock");
        match stored_lock_token(account, &stored) {
            Some(token) => {
                unlock_encrypt_folder(account, journal, folder_id, &token, true).await;
            }
            None => {
                // Upstream stops here and never answers; a token that cannot
                // be read cannot unlock anything either.
                log::warn!(target: LOG, "decrypt failed");
                journal.delete_e2ee_locked_folder(folder_id.as_bytes());
            }
        }
    }
    let token =
        nc_dav::e2ee_jobs::lock_folder(account, folder_id, counter, &JobOptions::default()).await?;
    if let Some(keys) = account.e2e() {
        match nc_e2ee::keys::encrypt_string_asymmetric(&keys.certificate, token.as_bytes()) {
            Some(encrypted) => {
                journal.set_e2ee_locked_folder(folder_id.as_bytes(), encrypted.as_bytes())
            }
            None => log::warn!(target: LOG, "encrypt failed"),
        }
    }
    Ok(token)
}

/// The start of `SyncEngine::startSync`: every lock this client left
/// behind (a crash, an abort between lock and unlock) is lifted, with
/// rollback.
pub async fn unlock_stale_folders(account: &Account, journal: &SyncJournalDb) {
    for (folder_id, stored) in journal.e2ee_locked_folders() {
        let folder_id = String::from_utf8_lossy(&folder_id).into_owned();
        log::info!(target: "nextcloud.sync.engine", "start unlock job for folderId: {folder_id}");
        match stored_lock_token(account, &stored) {
            Some(token) => {
                unlock_encrypt_folder(account, journal, &folder_id, &token, true).await;
            }
            None => {
                // Upstream returns from startSync here (the sync never
                // starts); the token is useless, so it is dropped.
                log::warn!(target: "nextcloud.sync.engine", "decrypt failed");
                journal.delete_e2ee_locked_folder(folder_id.as_bytes());
            }
        }
    }
}

/// `EncryptedFolderMetadataHandler`, the write side included.
pub struct MetadataHandler<'a> {
    account: &'a Account,
    journal: &'a SyncJournalDb,
    folder_full_remote_path: String,
    remote_folder_root: String,
    path_for_top_level_folder: String,
    folder_id: String,
    metadata: Option<FolderMetadata>,
    token: String,
    is_folder_locked: bool,
    is_new_metadata_created: bool,
}

impl<'a> MetadataHandler<'a> {
    /// `EncryptedFolderMetadataHandler(account, folderFullRemotePath,
    /// remoteFolderRoot, journal, pathForTopLevelFolder)`.
    pub fn new(
        account: &'a Account,
        journal: &'a SyncJournalDb,
        folder_full_remote_path: &str,
        remote_folder_root: &str,
        path_for_top_level_folder: &str,
    ) -> Self {
        Self {
            account,
            journal,
            folder_full_remote_path: normalized_root(folder_full_remote_path),
            remote_folder_root: remote_folder_root.to_owned(),
            path_for_top_level_folder: path_for_top_level_folder.to_owned(),
            folder_id: String::new(),
            metadata: None,
            token: String::new(),
            is_folder_locked: false,
            is_new_metadata_created: false,
        }
    }

    /// `fetchMetadata(fetchMode)`.
    pub async fn fetch(&mut self, allow_empty_metadata: bool) -> Result<(), MetadataFetchError> {
        let fetched = fetch_metadata(
            self.account,
            &self.folder_full_remote_path,
            &self.remote_folder_root,
            &self.path_for_top_level_folder,
            None,
            allow_empty_metadata,
        )
        .await?;
        self.folder_id = fetched.folder_id;
        self.is_new_metadata_created = fetched.is_new;
        self.metadata = Some(fetched.metadata);
        Ok(())
    }

    /// `fetchMetadata(rootInfo, fetchMode)`: with the keys of the
    /// top-level folder already known (a re-encryption after a user change).
    pub async fn fetch_with_root_info(
        &mut self,
        root_info: RootEncryptedFolderInfo,
        allow_empty_metadata: bool,
    ) -> Result<(), MetadataFetchError> {
        let fetched = fetch_metadata(
            self.account,
            &self.folder_full_remote_path,
            &self.remote_folder_root,
            &self.path_for_top_level_folder,
            Some(root_info),
            allow_empty_metadata,
        )
        .await?;
        self.folder_id = fetched.folder_id;
        self.is_new_metadata_created = fetched.is_new;
        self.metadata = Some(fetched.metadata);
        Ok(())
    }

    /// `setFolderToken(token)`: the lock token of the top-level folder,
    /// for the metadata of a folder below it (no lock of its own).
    pub fn set_folder_token(&mut self, token: &str) {
        self.token = token.to_owned();
    }

    /// `setPrefetchedMetadataAndId(metadata, id)`.
    pub fn set_prefetched_metadata_and_id(&mut self, metadata: FolderMetadata, id: &str) {
        if !metadata.is_valid() || id.is_empty() {
            log::warn!(target: LOG, "invalid metadata or id argument");
            return;
        }
        self.folder_id = id.to_owned();
        self.is_new_metadata_created = metadata.initial_metadata().is_empty();
        self.metadata = Some(metadata);
    }

    /// `folderMetadata()`.
    pub fn metadata(&self) -> Option<&FolderMetadata> {
        self.metadata.as_ref()
    }

    /// `folderMetadata()` for changes.
    pub fn metadata_mut(&mut self) -> Option<&mut FolderMetadata> {
        self.metadata.as_mut()
    }

    /// `folderId()`.
    pub fn folder_id(&self) -> &str {
        &self.folder_id
    }

    /// `folderToken()`.
    pub fn folder_token(&self) -> &str {
        &self.token
    }

    /// `isFolderLocked()`.
    pub fn is_folder_locked(&self) -> bool {
        self.is_folder_locked
    }

    /// `lockFolder()` (with `validateBeforeLock`).
    async fn lock_folder(&mut self) -> Result<(), MetadataFetchError> {
        let error = |code: i32| MetadataFetchError {
            code,
            message: "Error locking folder.".to_owned(),
        };
        if self.is_folder_locked {
            log::warn!(target: LOG, "Error locking folder {} already locked", self.folder_id);
            return Err(error(-1));
        }
        let Some(metadata) = self.metadata.as_ref().filter(|m| m.is_valid()) else {
            log::warn!(target: LOG, "Error locking folder {} invalid or null metadata", self.folder_id);
            return Err(error(-1));
        };
        let counter = if self.account.capabilities().client_side_encryption_version() >= 2.0 {
            metadata.new_counter()
        } else {
            0
        };
        match lock_encrypt_folder(self.account, self.journal, &self.folder_id, counter).await {
            Ok(token) => {
                log::debug!(target: LOG, "Folder {} Locked Successfully for Upload, Fetching Metadata", self.folder_id);
                self.token = token;
                self.is_folder_locked = true;
                Ok(())
            }
            Err(e) => {
                log::warn!(target: LOG, "Error locking folder {}", self.folder_id);
                Err(error(i32::from(e.code)))
            }
        }
    }

    /// `uploadMetadata(uploadMode)`: locks the folder unless a token is
    /// held, uploads the metadata (POST the first time, PUT after), and
    /// with `keep_lock == false` unlocks again. `Err` carries the code of
    /// `uploadFinished`.
    pub async fn upload(&mut self, keep_lock: bool) -> Result<(), MetadataFetchError> {
        if self.token.is_empty() {
            self.lock_folder().await?;
        }
        // startUploadMetadata
        log::debug!(target: LOG, "Metadata created, sending to the server.");
        let result = self.send_metadata().await;
        match result {
            Ok(()) => {
                log::debug!(target: LOG, "Uploading of the metadata success.");
                if !keep_lock && self.is_folder_locked {
                    self.unlock().await;
                }
                Ok(())
            }
            Err(code) => {
                log::warn!(target: LOG, "Update metadata error for folder {} with error {code}", self.folder_id);
                if self.is_folder_locked && !keep_lock {
                    log::debug!(target: LOG, "Unlocking the folder.");
                    self.unlock().await;
                    return Err(MetadataFetchError {
                        code,
                        message: "Failed to upload metadata".to_owned(),
                    });
                }
                Err(MetadataFetchError {
                    code,
                    message: String::new(),
                })
            }
        }
    }

    async fn send_metadata(&mut self) -> Result<(), i32> {
        let Some(metadata) = self.metadata.as_mut().filter(|m| m.is_valid()) else {
            return Err(-1);
        };
        metadata.update_self_certificate();
        let Some(encrypted) = metadata.encrypted_metadata() else {
            return Err(-1);
        };
        let signature = metadata.metadata_signature().to_owned();
        let opts = JobOptions::default();
        let sent = if self.is_new_metadata_created {
            nc_dav::e2ee_jobs::store_metadata(
                self.account,
                &self.folder_id,
                &self.token,
                &encrypted,
                &signature,
                &opts,
            )
            .await
        } else {
            nc_dav::e2ee_jobs::update_metadata(
                self.account,
                &self.folder_id,
                &self.token,
                &encrypted,
                &signature,
                &opts,
            )
            .await
        };
        match sent {
            Ok(()) => {
                // The next upload of this metadata is an update.
                self.is_new_metadata_created = false;
                Ok(())
            }
            Err(e) => Err(i32::from(e.code)),
        }
    }

    /// `unlockFolder(result)`: the HTTP status of the unlock (204 when the
    /// folder was not locked, 200 without a token). As upstream, the
    /// metadata uploaded under the lock is kept (no `?abort=true`).
    pub async fn unlock(&mut self) -> u16 {
        if !self.is_folder_locked {
            log::warn!(target: LOG, "Folder is not locked.");
            return 204;
        }
        if self.token.is_empty() {
            return 200;
        }
        log::debug!(target: LOG, "Calling Unlock");
        let status = unlock_encrypt_folder(
            self.account,
            self.journal,
            &self.folder_id,
            &self.token,
            false,
        )
        .await;
        if status == 200 {
            log::debug!(target: LOG, "Successfully Unlocked");
            self.is_folder_locked = false;
        } else {
            log::debug!(target: LOG, "Unlock Error");
        }
        status
    }
}

/// `UpdateE2eeFolderUsersMetadataJob::Operation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderUsersOperation {
    /// Give a user access to a top-level folder (a share).
    Add,
    /// Take a user's access away (a share removed).
    Remove,
    /// Store a nested folder's metadata again with the new keys of its
    /// top-level folder.
    ReEncrypt,
}

/// `UpdateE2eeFolderUsersMetadataJob::finished(code, message)` with what
/// the callers read from the job afterwards.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderUsersOutcome {
    /// 200 on success, else an HTTP status or -1.
    pub code: i32,
    pub message: String,
    /// `encryptionStatus()` of the folder (`encryptedMetadataEncryptionStatus`).
    pub encryption_status: i32,
    /// `encryptionStatus()` of each re-encrypted nested folder, by
    /// `path()` (`_subJobSyncItems` of a migration is keyed the same way).
    pub sub_folders: Vec<(String, i32)>,
}

impl FolderUsersOutcome {
    fn failed(code: i32, message: String) -> Self {
        Self {
            code,
            message,
            ..Self::default()
        }
    }
}

/// `UpdateE2eeFolderUsersMetadataJob(account, journal, syncFolderRemotePath,
/// operation, fullRemotePath, folderUserId, …, certificate)` then
/// `start()`: on a top-level folder, adds or removes a user in its
/// metadata under the folder lock (a new metadata key), stores every
/// nested folder's metadata again with that key, then unlocks. For
/// `Add` without a certificate, the user's certificate is fetched from the
/// server (upstream looks in the keychain first and caches it there; the
/// server is the source either way).
// The arguments of upstream's constructor.
#[allow(clippy::too_many_arguments)]
pub async fn update_folder_users_metadata(
    account: &Account,
    journal: &SyncJournalDb,
    sync_folder_remote_path: &str,
    operation: FolderUsersOperation,
    full_remote_path: &str,
    folder_user_id: &str,
    folder_user_display_name: &str,
    certificate: Option<Certificate>,
) -> FolderUsersOutcome {
    const LOG_USERS: &str = "nextcloud.gui.updatee2eefolderusersmetadatajob";
    let sync_folder = normalized_root(sync_folder_remote_path);
    let full_remote_path = no_leading_slash_path(full_remote_path).to_owned();
    let error_updating = || format!("Error updating metadata for a folder {full_remote_path}");
    let relative = full_remote_path_to_remote_sync_root_relative(&full_remote_path, &sync_folder);
    let Some(top) = journal
        .get_root_e2e_folder_record(&relative)
        .ok()
        .flatten()
        .filter(|r| r.is_valid())
    else {
        log::warn!(target: LOG_USERS, "Could not get root E2ee folder recort for path {full_remote_path}");
        return FolderUsersOutcome::failed(-1, error_updating());
    };
    let mut handler = MetadataHandler::new(
        account,
        journal,
        &full_remote_path,
        &sync_folder,
        &top.path_str(),
    );
    // start
    let certificate = match (operation, certificate) {
        (FolderUsersOperation::Add, Some(c)) => Some(c),
        (FolderUsersOperation::Add, None) => {
            // getUsersPublicKeyFromServer
            let (_, found) = nc_dav::e2ee_jobs::get_users_certificates(
                account,
                &[folder_user_id.to_owned()],
                &JobOptions::default(),
            )
            .await;
            let cert = found
                .iter()
                .find(|(u, _)| u == folder_user_id)
                .and_then(|(_, pem)| Certificate::from_pem(pem.as_bytes()).ok());
            if cert.is_none() {
                return FolderUsersOutcome::failed(
                    404,
                    format!("Could not fetch public key for user {folder_user_display_name}"),
                );
            }
            cert
        }
        (_, c) => c,
    };
    // slotStartE2eeMetadataJobs
    let root_info = RootEncryptedFolderInfo::new(RootEncryptedFolderInfo::create_root_path(
        &relative,
        &top.path_str(),
    ));
    // slotFetchMetadataJobFinished
    if let Err(e) = handler.fetch_with_root_info(root_info, true).await {
        log::error!(target: LOG_USERS, "fetch metadata finished with error {} {}", e.code, e.message);
        return FolderUsersOutcome::failed(-1, error_updating());
    }
    // startUpdate
    {
        let Some(metadata) = handler.metadata_mut() else {
            return FolderUsersOutcome::failed(-1, error_updating());
        };
        let result = match operation {
            FolderUsersOperation::Add => {
                metadata.add_user(folder_user_id, certificate.as_ref().expect("certificate"))
            }
            FolderUsersOperation::Remove => metadata.remove_user(folder_user_id),
            FolderUsersOperation::ReEncrypt => true,
        };
        if !result {
            log::warn!(target: LOG_USERS, "Could not perform operation {operation:?} on metadata");
            return FolderUsersOutcome::failed(-1, error_updating());
        }
    }
    // uploadMetadata(KeepLock), then slotUpdateMetadataFinished
    if let Err(e) = handler.upload(true).await {
        log::warn!(target: LOG_USERS, "Update metadata error for folder {} with error {} {}", handler.folder_id(), e.code, e.message);
        let status = handler.unlock().await;
        if status != 200 {
            log::warn!(target: LOG_USERS, "Failed to unlock a folder {} {status}", handler.folder_id());
        }
        return FolderUsersOutcome::failed(e.code, format!("{}:{}", error_updating(), e.message));
    }
    let (key_enc, key_dec, checksums) = {
        let m = handler.metadata().expect("uploaded metadata");
        (
            m.binary_metadata_key_for_encryption().to_vec(),
            m.binary_metadata_key_for_decryption().to_vec(),
            m.key_checksums().clone(),
        )
    };
    // scheduleSubJobs: every folder below, re-encrypted under this lock.
    let mut nested = Vec::new();
    let _ = journal.get_files_below_path(relative.as_bytes(), |record| {
        if record.is_directory() {
            nested.push(format!(
                "{}{}",
                trailing_slash_path(&sync_folder),
                String::from_utf8_lossy(&record.e2e_mangled_name)
            ));
        }
    });
    let mut outcome = FolderUsersOutcome {
        code: 200,
        ..FolderUsersOutcome::default()
    };
    let token = handler.folder_token().to_owned();
    let mut success = true;
    // `_subJobs.values().last()->start()` one after the other.
    for path in nested.iter().rev() {
        match reencrypt_nested_folder(
            account,
            journal,
            &sync_folder,
            path,
            &token,
            (&key_enc, &key_dec, &checksums),
        )
        .await
        {
            Ok(status) => outcome
                .sub_folders
                .push((no_leading_slash_path(path).to_owned(), status)),
            Err(message) => {
                log::warn!(target: LOG_USERS, "sub job finished with error {message}");
                success = false;
                break;
            }
        }
    }
    // unlockFolder / slotFolderUnlocked
    let status = handler.unlock().await;
    if status != 200 {
        log::warn!(target: LOG_USERS, "Failed to unlock a folder {} {status}", handler.folder_id());
        outcome.code = i32::from(status);
        outcome.message = "Failed to unlock a folder.".to_owned();
    } else if !success {
        // upstream reports the unlock status here; the folder is left
        // half re-encrypted, which the caller must know.
        outcome.code = -1;
        outcome.message = error_updating();
    }
    outcome.encryption_status = handler
        .metadata()
        .filter(|m| m.is_valid())
        .map_or(0, FolderMetadata::encrypted_metadata_encryption_status);
    outcome
}

/// A `ReEncrypt` sub job of [`update_folder_users_metadata`]: the nested
/// folder's metadata read with the top-level folder's keys and stored again
/// under its lock. Returns `encryptionStatus()`.
async fn reencrypt_nested_folder(
    account: &Account,
    journal: &SyncJournalDb,
    sync_folder: &str,
    full_remote_path: &str,
    token: &str,
    keys: (&[u8], &[u8], &std::collections::BTreeSet<String>),
) -> Result<i32, String> {
    let full_remote_path = no_leading_slash_path(full_remote_path).to_owned();
    let error_updating = || format!("Error updating metadata for a folder {full_remote_path}");
    let relative = full_remote_path_to_remote_sync_root_relative(&full_remote_path, sync_folder);
    let Some(top) = journal
        .get_root_e2e_folder_record(&relative)
        .ok()
        .flatten()
        .filter(|r| r.is_valid())
    else {
        return Err(error_updating());
    };
    let mut handler = MetadataHandler::new(
        account,
        journal,
        &full_remote_path,
        sync_folder,
        &top.path_str(),
    );
    let mut root_info = RootEncryptedFolderInfo::new(RootEncryptedFolderInfo::create_root_path(
        &relative,
        &top.path_str(),
    ));
    root_info.binary_key_for_encryption = keys.0.to_vec();
    root_info.binary_key_for_decryption = keys.1.to_vec();
    root_info.key_checksums = keys.2.clone();
    handler
        .fetch_with_root_info(root_info, true)
        .await
        .map_err(|_| error_updating())?;
    handler.set_folder_token(token);
    handler
        .upload(true)
        .await
        .map_err(|e| format!("{}:{}", error_updating(), e.message))?;
    Ok(handler
        .metadata()
        .filter(|m| m.is_valid())
        .map_or(0, FolderMetadata::encrypted_metadata_encryption_status))
}

/// `EncryptFolderJob::finished` status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncryptFolderResult {
    /// The folder is encrypted; the encryption status of its metadata.
    Success(ItemEncryptionStatus),
    /// `Error` with `errorString()`.
    Error(String),
}

/// `EncryptFolderJob(account, journal, path, pathNonEncrypted,
/// remoteSyncRootPath, fileId)` then `start()`: sets the encryption flag of
/// the (empty) folder, marks its journal record encrypted and stores its
/// first, empty metadata under a lock. `create_record` is what upstream does
/// with the propagator and the item when the folder has no journal record
/// yet (a folder just made by `PropagateRemoteMkdir`): it gets the
/// encryption status to record and writes the record.
pub async fn encrypt_folder(
    account: &Account,
    journal: &SyncJournalDb,
    path: &str,
    path_non_encrypted: &str,
    remote_sync_root_path: &str,
    file_id: &str,
    create_record: Option<&dyn Fn(ItemEncryptionStatus) -> bool>,
) -> EncryptFolderResult {
    use nc_journal::csync::JournalDbEncryptionStatus;
    let current_path = if path_non_encrypted.is_empty() {
        path
    } else {
        path_non_encrypted
    };
    let current_path_relative =
        full_remote_path_to_remote_sync_root_relative(current_path, remote_sync_root_path);
    let full_remote_path = format!(
        "{}{current_path_relative}",
        trailing_slash_path(no_leading_slash_path(remote_sync_root_path))
    );
    // slotSetEncryptionFlag
    if let Err(e) =
        nc_dav::e2ee_jobs::set_encryption_flag(account, file_id, true, &JobOptions::default()).await
    {
        log::debug!(target: "nextcloud.sync.propagator.encryptfolder", "Error on the encryption flag of {file_id} HTTP code: {}", e.code);
        return EncryptFolderResult::Error(e.message);
    }
    // slotEncryptionFlagSuccess
    let mut rec = journal
        .get_file_record(current_path.as_bytes())
        .ok()
        .flatten()
        .unwrap_or_default();
    if !rec.is_valid() {
        if let Some(create_record) = create_record {
            log::warn!(target: "nextcloud.sync.propagator.encryptfolder", "No valid record found in local DB for fileId {file_id} going to create it now...");
            if create_record(ItemEncryptionStatus::EncryptedMigratedV2_0) {
                rec = journal
                    .get_file_record(current_path.as_bytes())
                    .ok()
                    .flatten()
                    .unwrap_or_default();
            }
        } else {
            log::warn!(target: "nextcloud.sync.propagator.encryptfolder", "No valid record found in local DB for fileId {file_id}");
        }
    }
    if rec.is_valid() && !rec.is_e2e_encrypted() {
        rec.e2e_encryption_status = JournalDbEncryptionStatus::EncryptedMigratedV2_0;
        if let Err(e) = journal.set_file_record(&rec) {
            log::warn!(target: "nextcloud.sync.propagator.encryptfolder", "Error when setting the file record to the database {} {e}", rec.path_str());
        }
    }
    // uploadMetadata
    let top = match journal.get_root_e2e_folder_record(&current_path_relative) {
        Ok(r) => r.unwrap_or_default(),
        Err(_) => return EncryptFolderResult::Error(String::new()),
    };
    let root_info = RootEncryptedFolderInfo::new(RootEncryptedFolderInfo::create_root_path(
        &current_path_relative,
        &top.path_str(),
    ));
    let folder_type = if root_info.path == "/" {
        FolderType::Root
    } else {
        FolderType::Nested
    };
    let mut empty_metadata = folder_metadata(
        account,
        remote_sync_root_path,
        Vec::new(),
        Vec::new(),
        root_info,
        folder_type,
    )
    .await;
    let encrypted = if empty_metadata.is_valid() {
        empty_metadata.encrypted_metadata()
    } else {
        None
    };
    if encrypted.is_none_or(|e| e.is_empty()) {
        return EncryptFolderResult::Error(
            "Could not generate the metadata for encryption, Unlocking the folder.\nThis can be an issue with your OpenSSL libraries.".to_owned(),
        );
    }
    let mut handler = MetadataHandler::new(
        account,
        journal,
        &full_remote_path,
        remote_sync_root_path,
        &top.path_str(),
    );
    handler.set_prefetched_metadata_and_id(empty_metadata, file_id);
    // slotUploadMetadataFinished
    if let Err(e) = handler.upload(false).await {
        log::warn!(target: "nextcloud.sync.propagator.encryptfolder", "Update metadata error for folder {file_id} with error {}", e.message);
        return EncryptFolderResult::Error(e.message);
    }
    EncryptFolderResult::Success(item_encryption_status(
        handler
            .metadata()
            .map_or(0, FolderMetadata::encrypted_metadata_encryption_status),
    ))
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
