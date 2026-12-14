// SPDX-FileCopyrightText: 2018 Nextcloud GmbH and Nextcloud contributors
// SPDX-License-Identifier: GPL-2.0-or-later
//
// Port of upstream `src/libsync/propagateuploadencrypted.cpp`,
// `basepropagateremotedeleteencrypted.cpp`,
// `propagateremotedeleteencrypted.cpp` and
// `propagateremotedeleteencryptedrootfolder.cpp` (nextcloud/desktop v34.0.5).

//! The encrypted side of uploads, folder creation and deletion on the
//! server: the parent folder's metadata is fetched, changed and uploaded
//! under the folder lock, and the file goes to the server under its random
//! name with the lock token.

use std::collections::BTreeMap;

use nc_dav::{JobOptions, NetworkError, Target};
use nc_e2ee::helper::{generate_random, generate_random_filename};
use nc_e2ee::metadata::EncryptedFile;
use nc_journal::journal::SyncJournalFileRecord;
use nc_journal::utility::{no_leading_slash_path, no_trailing_slash_path, trailing_slash_path};

use super::{Done, JobCtx, Outcome, classify_error};
use crate::e2ee::{MetadataFetchError, MetadataHandler, item_encryption_status};
use crate::item::{ErrorCategory, Status, from_end_to_end_encryption_api_version};
use crate::utility::full_remote_path_to_remote_sync_root_relative;

const LOG: &str = "nextcloud.sync.propagator.upload.encrypted";

/// `QFileInfo(path).fileName()`.
fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// `QFileInfo(path).path()`.
fn dir_path(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(i) => &path[..i],
        None => ".",
    }
}

/// The remote parent of an item to create on the server inside an
/// encrypted folder (`PropagateUploadFileCommon::start`,
/// `PropagateRemoteMkdir::slotMkdir`): `None` when the parent is not
/// encrypted (or E2EE is not available), else the parent's mangled path.
pub(super) fn encrypted_remote_parent(
    ctx: &JobCtx,
    parent_path: &str,
    parent_rec: &SyncJournalFileRecord,
) -> Option<String> {
    if !ctx
        .shared
        .account
        .capabilities()
        .client_side_encryption_available()
        || !parent_rec.is_valid()
        || !parent_rec.is_e2e_encrypted()
    {
        return None;
    }
    Some(if parent_rec.e2e_mangled_name.is_empty() {
        parent_path.to_owned()
    } else {
        String::from_utf8_lossy(&parent_rec.e2e_mangled_name).into_owned()
    })
}

/// What `PropagateUploadEncrypted::finalized` hands to the upload: the
/// encrypted file and its remote name, the folder still locked.
pub(super) struct EncryptedUpload<'a> {
    pub handler: MetadataHandler<'a>,
    /// The encrypted temporary file (`None` for a folder).
    pub temp_file: Option<String>,
    /// `trailingSlash(remoteParentPath) + encryptedFilename`.
    pub remote_file: String,
    pub size: i64,
}

impl EncryptedUpload<'_> {
    /// `folderToken()`.
    pub fn token(&self) -> &str {
        self.handler.folder_token()
    }

    /// `unlockFolder()` and the removal of the temporary file.
    pub async fn finish(mut self) -> u16 {
        if let Some(tmp) = self.temp_file.take()
            && let Err(e) = std::fs::remove_file(&tmp)
        {
            log::warn!(target: LOG, "Could not remove the encrypted temporary file {tmp}: {e}");
        }
        if self.handler.is_folder_locked() {
            self.handler.unlock().await
        } else {
            200
        }
    }
}

/// `QMimeDatabase::mimeTypeForFile(info).name()`, from the extension: the
/// type only describes the file to other clients.
fn mime_type(local: &str, is_dir: bool) -> String {
    if is_dir {
        // Other clients expect "httpd/unix-directory" instead of "inode/directory"
        return "httpd/unix-directory".to_owned();
    }
    mime_guess::from_path(local)
        .first_raw()
        .unwrap_or("application/octet-stream")
        .to_owned()
}

/// `PropagateUploadEncrypted::start` .. `slotUploadMetadataFinished`: the
/// parent metadata gets the entry of the item (new key and name for a new
/// file, a new IV every time), the file is encrypted into a temporary file
/// and the metadata is uploaded, keeping the lock for the upload itself.
/// `None` is `error()`; the folder is then unlocked again (upstream leaves
/// it locked until the lock expires or the next sync start).
pub(super) async fn setup_encrypted_upload<'a>(
    ctx: &'a JobCtx,
    remote_parent_path: &str,
) -> Option<EncryptedUpload<'a>> {
    let shared = &ctx.shared;
    let remote_parent_path = no_leading_slash_path(remote_parent_path).to_owned();
    let root_path = trailing_slash_path(no_leading_slash_path(&shared.remote_folder));
    let remote_parent_absolute =
        no_trailing_slash_path(&format!("{root_path}{remote_parent_path}")).to_owned();
    let rec = shared
        .journal
        .get_root_e2e_folder_record(&full_remote_path_to_remote_sync_root_relative(
            &remote_parent_absolute,
            &shared.remote_folder,
        ))
        .ok()
        .flatten()
        .filter(SyncJournalFileRecord::is_valid)?;
    let mut handler = MetadataHandler::new(
        &shared.account,
        &shared.journal,
        &remote_parent_absolute,
        &shared.remote_folder,
        &rec.path_str(),
    );
    // slotFetchMetadataJobFinished
    if let Err(e) = handler.fetch(true).await {
        log::debug!(target: LOG, "Metadata Received, Preparing it for the new file. {}", e.message);
        return None;
    }
    let file = ctx.item.borrow().file.clone();
    let local = shared.full_local_path(&file);
    let name = file_name(&file).to_owned();
    let is_dir = std::path::Path::new(&local).is_dir();
    let metadata = handler.metadata()?;
    // Find existing metadata for this file
    let found = metadata
        .files()
        .iter()
        .rfind(|f| f.original_filename == name)
        .cloned();
    let existing_status = metadata.existing_metadata_encryption_status();
    // New encrypted file so set it all up!
    let mut encrypted_file = found.unwrap_or_else(|| EncryptedFile {
        encryption_key: generate_random(16),
        encrypted_filename: generate_random_filename(),
        original_filename: name.clone(),
        mimetype: mime_type(&local, is_dir),
        ..EncryptedFile::default()
    });
    encrypted_file.initialization_vector = generate_random(16);
    let remote_file = format!(
        "{}{}",
        trailing_slash_path(&remote_parent_path),
        encrypted_file.encrypted_filename
    );
    {
        let mut i = ctx.item.borrow_mut();
        i.encrypted_file_name = remote_file.clone();
        i.e2e_encryption_status_remote = item_encryption_status(existing_status);
        i.e2e_encryption_server_capability = from_end_to_end_encryption_api_version(
            shared
                .account
                .capabilities()
                .client_side_encryption_version(),
        );
    }
    log::debug!(target: LOG, "Creating the encrypted file.");
    let mut temp_file = None;
    let mut size = 0;
    if !is_dir {
        let out = std::env::temp_dir().join(&encrypted_file.encrypted_filename);
        let tag = (|| -> std::io::Result<_> {
            let mut input = std::fs::File::open(&local)?;
            let mut output = std::fs::File::create(&out)?;
            nc_e2ee::helper::file_encryption(
                &encrypted_file.encryption_key,
                &encrypted_file.initialization_vector,
                &mut input,
                &mut output,
            )
        })();
        let out = out.to_string_lossy().into_owned();
        match tag {
            Ok(tag) => encrypted_file.authentication_tag = tag.to_vec(),
            Err(e) => {
                log::warn!(target: LOG, "There was an error encrypting the file, aborting upload. {e}");
                let _ = std::fs::remove_file(&out);
                return None;
            }
        }
        size = crate::filesystem::get_size(&out);
        temp_file = Some(out);
    }
    log::debug!(target: LOG, "Creating the metadata for the encrypted file.");
    let added = handler
        .metadata_mut()
        .is_some_and(|m| m.add_encrypted_file(encrypted_file));
    let upload = EncryptedUpload {
        handler,
        temp_file,
        remote_file,
        size,
    };
    if !added {
        log::warn!(target: LOG, "There was an error encrypting the file, aborting upload. Invalid metadata file name.");
        upload.finish().await;
        return None;
    }
    log::debug!(target: LOG, "Metadata created, sending to the server.");
    let mut upload = upload;
    if let Err(e) = upload.handler.upload(true).await {
        log::warn!(target: LOG, "Update metadata error for folder {} with error {}", upload.handler.folder_id(), e.message);
        upload.finish().await;
        return None;
    }
    log::debug!(target: LOG, "Uploading of the metadata success, Encrypting the file");
    Some(upload)
}

/// `BasePropagateRemoteDeleteEncrypted` state: the first error kept.
struct DeleteState<'a> {
    handler: Option<MetadataHandler<'a>>,
    network_error: NetworkError,
    error_string: String,
}

impl DeleteState<'_> {
    fn store_first_error(&mut self, err: NetworkError) {
        if self.network_error == NetworkError::NoError {
            self.network_error = err;
        }
    }

    fn store_first_error_string(&mut self, s: String) {
        if self.error_string.is_empty() {
            self.error_string = s;
        }
    }

    /// `unlockFolder(result)` + `slotFolderUnLockFinished`: false when the
    /// unlock failed.
    async fn unlock(&mut self, ctx: &JobCtx) -> bool {
        let Some(h) = self.handler.as_mut().filter(|h| h.is_folder_locked()) else {
            return true;
        };
        let status = h.unlock().await;
        if status != 200 {
            ctx.item.borrow_mut().http_error_code = status;
            //: %1 is the HTTP status code. %2 is the encrypted folder identifier.
            self.error_string = format!(
                "\"{status} Failed to unlock encrypted folder {}\".",
                h.folder_id()
            );
            ctx.item.borrow_mut().error_string = self.error_string.clone();
            return false;
        }
        true
    }

    /// `taskFailed()`.
    async fn task_failed(&mut self, ctx: &JobCtx) -> bool {
        log::warn!(target: "nextcloud.sync.propagator.remove.encrypted", "Task failed for job {}", ctx.item.borrow().file);
        self.unlock(ctx).await;
        false
    }

    /// `fetchMetadataForPath(path)`: `Err(None)` when the journal has no
    /// root record (`taskFailed`).
    async fn fetch_metadata_for_path<'a>(
        ctx: &'a JobCtx,
        path: &str,
    ) -> Result<(MetadataHandler<'a>, Result<(), MetadataFetchError>), ()> {
        let shared = &ctx.shared;
        let rec = shared
            .journal
            .get_root_e2e_folder_record(no_leading_slash_path(path))
            .ok()
            .flatten()
            .filter(SyncJournalFileRecord::is_valid)
            .ok_or(())?;
        let mut handler = MetadataHandler::new(
            &shared.account,
            &shared.journal,
            &shared.full_remote_path(path),
            &shared.remote_folder,
            &rec.path_str(),
        );
        let fetched = handler.fetch(false).await;
        Ok((handler, fetched))
    }

    /// `deleteRemoteItem(filename)` + `slotDeleteRemoteItemFinished`.
    async fn delete_remote_item(&mut self, ctx: &JobCtx, filename: &str) -> bool {
        let token = self
            .handler
            .as_ref()
            .filter(|h| h.metadata().is_some_and(|m| m.is_valid()))
            .map(|h| h.folder_token().to_owned())
            .unwrap_or_default();
        let reply = delete(ctx, filename, &token).await;
        let err = reply.error;
        {
            let mut i = ctx.item.borrow_mut();
            i.http_error_code = reply.http_status;
            i.response_time_stamp = reply.response_timestamp();
            i.request_id = reply.request_id.as_bytes().to_vec();
        }
        if err != NetworkError::NoError && err != NetworkError::ContentNotFoundError {
            self.store_first_error_string(reply.error_string());
            self.store_first_error(err);
            return self.task_failed(ctx).await;
        }
        // A 404 reply is also considered a success here: We want to make sure
        // a file is gone from the server. It not being there in the first place
        // is ok.
        if reply.http_status != 204 && reply.http_status != 404 {
            self.store_first_error_string(format!(
                "Wrong HTTP code returned by server. Expected 204, but received \"{} {}\".",
                reply.http_status, reply.reason_phrase
            ));
            return self.task_failed(ctx).await;
        }
        let (original_file, is_dir) = {
            let i = ctx.item.borrow();
            (i.original_file.clone(), i.is_directory())
        };
        if ctx
            .shared
            .journal
            .delete_file_record(&original_file, is_dir)
            .is_err()
        {
            log::warn!(target: "nextcloud.sync.propagator.remove.encrypted", "Failed to delete file record from local DB {original_file}");
        }
        ctx.shared.journal.commit("Remote Remove", true);
        self.unlock(ctx).await
    }
}

/// `DeleteJob` with `setFolderToken` and `setSkipTrashbin(true)`.
async fn delete(ctx: &JobCtx, filename: &str, token: &str) -> nc_dav::Reply {
    let headers: Vec<(&str, Vec<u8>)> = if token.is_empty() {
        Vec::new()
    } else {
        vec![("e2e-token", token.as_bytes().to_vec())]
    };
    nc_dav::jobs::delete(
        &ctx.shared.account,
        &Target::Dav(ctx.shared.full_remote_path(filename)),
        &headers,
        true,
        &JobOptions::with_cancel(ctx.shared.soft_abort.child_token()),
    )
    .await
}

/// `PropagateRemoteDeleteEncrypted::start` .. `finished`.
async fn delete_encrypted_file<'a>(ctx: &'a JobCtx, st: &mut DeleteState<'a>) -> bool {
    let encrypted_file_name = ctx.item.borrow().encrypted_file_name.clone();
    let Ok((handler, fetched)) =
        DeleteState::fetch_metadata_for_path(ctx, dir_path(&encrypted_file_name)).await
    else {
        return st.task_failed(ctx).await;
    };
    st.handler = Some(handler);
    // slotFetchMetadataJobFinished
    if fetched.as_ref().is_err_and(|e| e.code == 404) {
        return st.delete_remote_item(ctx, &encrypted_file_name).await;
    }
    let file = ctx.item.borrow().file.clone();
    let name = file_name(&file).to_owned();
    let Some(metadata) = st
        .handler
        .as_mut()
        .and_then(MetadataHandler::metadata_mut)
        .filter(|m| m.is_valid())
    else {
        return st.task_failed(ctx).await;
    };
    // Find existing metadata for this file
    if !metadata.remove_encrypted_file(&name) {
        // file is not found in the metadata, but we still need to remove it
        return st.delete_remote_item(ctx, &encrypted_file_name).await;
    }
    // slotUpdateMetadataJobFinished: the item is deleted whatever the
    // upload of the metadata gave.
    if let Some(h) = st.handler.as_mut() {
        let _ = h.upload(true).await;
    }
    st.delete_remote_item(ctx, &encrypted_file_name).await
}

/// `PropagateRemoteDeleteEncryptedRootFolder::start` .. `finished`.
async fn delete_encrypted_root_folder<'a>(ctx: &'a JobCtx, st: &mut DeleteState<'a>) -> bool {
    let file = ctx.item.borrow().file.clone();
    let mut nested: BTreeMap<String, SyncJournalFileRecord> = BTreeMap::new();
    let listed = ctx
        .shared
        .journal
        .list_files_in_path(file.as_bytes(), |record| {
            nested.insert(
                String::from_utf8_lossy(&record.e2e_mangled_name).into_owned(),
                record.clone(),
            );
        })
        .is_ok();
    if listed && !nested.is_empty() {
        let Ok((handler, fetched)) = DeleteState::fetch_metadata_for_path(ctx, &file).await else {
            return st.task_failed(ctx).await;
        };
        st.handler = Some(handler);
        let no_metadata = fetched.as_ref().is_err_and(|e| e.code == 404);
        if !no_metadata {
            let Some(metadata) = st
                .handler
                .as_mut()
                .and_then(MetadataHandler::metadata_mut)
                .filter(|m| m.is_valid())
            else {
                return st.task_failed(ctx).await;
            };
            metadata.remove_all_encrypted_files();
            let uploaded = match st.handler.as_mut() {
                Some(h) => h.upload(true).await,
                None => Ok(()),
            };
            if uploaded.is_err() {
                return st.task_failed(ctx).await;
            }
        }
        // deleteNestedRemoteItem for each, then
        // slotDeleteNestedRemoteItemFinished
        let token = st
            .handler
            .as_ref()
            .map(|h| h.folder_token().to_owned())
            .unwrap_or_default();
        for (encrypted_file_name, nested_item) in nested {
            let reply = delete(ctx, &encrypted_file_name, &token).await;
            if nested_item.is_valid() {
                if ctx
                    .shared
                    .journal
                    .delete_file_record(&nested_item.path_str(), nested_item.is_directory())
                    .is_err()
                {
                    log::warn!(target: "nextcloud.sync.propagator.remove.encrypted.rootfolder", "Failed to delete file record from local DB {}", nested_item.path_str());
                }
                ctx.shared.journal.commit("Remote Remove", true);
            }
            let err = reply.error;
            {
                let mut i = ctx.item.borrow_mut();
                i.response_time_stamp = reply.response_timestamp();
                i.request_id = reply.request_id.as_bytes().to_vec();
            }
            if err != NetworkError::NoError && err != NetworkError::ContentNotFoundError {
                st.store_first_error(err);
                st.store_first_error_string(reply.error_string());
                log::warn!(target: "nextcloud.sync.propagator.remove.encrypted.rootfolder", "Delete nested item finished with error {err:?}.");
            } else if reply.http_status != 204 && reply.http_status != 404 {
                st.store_first_error_string(format!(
                    "Wrong HTTP code returned by server. Expected 204, but received \"{} {}\".",
                    reply.http_status, reply.reason_phrase
                ));
                let mut i = ctx.item.borrow_mut();
                if i.http_error_code == 0 {
                    i.http_error_code = reply.http_status;
                }
            }
        }
        if st.network_error != NetworkError::NoError || ctx.item.borrow().http_error_code != 0 {
            log::error!(target: "nextcloud.sync.propagator.remove.encrypted.rootfolder", "Delete of nested items finished with error. Failing the entire sequence.");
            return st.task_failed(ctx).await;
        }
        if !st.unlock(ctx).await {
            return st.task_failed(ctx).await;
        }
    }
    // decryptAndRemoteDelete
    let file_id = String::from_utf8_lossy(&ctx.item.borrow().file_id).into_owned();
    if let Err(e) = nc_dav::e2ee_jobs::set_encryption_flag(
        &ctx.shared.account,
        &file_id,
        false,
        &JobOptions::default(),
    )
    .await
    {
        ctx.item.borrow_mut().http_error_code = e.code;
        return st.task_failed(ctx).await;
    }
    st.handler = None;
    st.delete_remote_item(ctx, &file).await
}

/// The encrypted branch of `PropagateRemoteDelete::start`.
pub(super) async fn remote_delete_encrypted(ctx: &JobCtx) -> Outcome {
    let encrypted_file_name = ctx.item.borrow().encrypted_file_name.clone();
    let mut st = DeleteState {
        handler: None,
        network_error: NetworkError::NoError,
        error_string: String::new(),
    };
    ctx.shared.active_add(ctx.id, false);
    let success = if encrypted_file_name.is_empty() {
        delete_encrypted_root_folder(ctx, &mut st).await
    } else {
        delete_encrypted_file(ctx, &mut st).await
    };
    ctx.shared.active_remove(ctx.id);
    if success {
        return Some(Done::ok());
    }
    let mut status = Status::NormalError;
    if st.network_error != NetworkError::NoError
        && st.network_error != NetworkError::ContentNotFoundError
    {
        let code = ctx.item.borrow().http_error_code;
        status = classify_error(
            st.network_error,
            code,
            Some(&ctx.shared.another_sync_needed),
            &[],
        );
    }
    Some(Done::new(
        status,
        st.error_string,
        ErrorCategory::GenericError,
    ))
}

/// `UpdateE2eeFolderMetadataJob::start` and its slots
/// (`updatee2eefoldermetadatajob.cpp`): the folder's metadata fetched, its
/// file drop moved into the files (or the metadata brought to the version
/// the server wants), uploaded under a lock of its own, then the folder is
/// discovered again in the next sync.
pub(super) async fn update_e2ee_folder_metadata(
    ctx: JobCtx,
    encrypted_remote_path: String,
) -> Outcome {
    const LOG_UPDATE: &str = "nextcloud.sync.propagator.updatee2eefoldermetadatajob";
    let shared = &ctx.shared;
    let remote_root = shared.remote_folder.clone();
    let full = no_leading_slash_path(&shared.full_remote_path(&encrypted_remote_path)).to_owned();
    let failed = |message: &str| {
        Some(Done::new(
            Status::FatalError,
            message.to_owned(),
            ErrorCategory::GenericError,
        ))
    };
    let relative = full_remote_path_to_remote_sync_root_relative(&full, &remote_root);
    let Some(rec) = shared
        .journal
        .get_root_e2e_folder_record(&relative)
        .ok()
        .flatten()
        .filter(SyncJournalFileRecord::is_valid)
    else {
        return failed("Failed to update folder metadata.");
    };
    log::debug!(target: LOG_UPDATE, "Folder is encrypted, let's fetch metadata.");
    let mut handler = MetadataHandler::new(
        &shared.account,
        &shared.journal,
        &full,
        &remote_root,
        &rec.path_str(),
    );
    // slotFetchMetadataJobFinished
    if let Err(e) = handler.fetch(true).await {
        log::warn!(target: LOG_UPDATE, "Error Getting the encrypted metadata.");
        return failed(&e.message);
    }
    let changed = handler.metadata_mut().is_some_and(|m| {
        m.is_valid() && (m.move_from_file_drop_to_files() || m.encrypted_metadata_need_update())
    });
    if !changed {
        // unlockFolder(Failure) on a folder that is not locked.
        return failed("Failed to update folder metadata.");
    }
    let result = handler.upload(false).await;
    // slotUpdateMetadataFinished
    let status = match &result {
        Ok(()) => {
            log::debug!(target: LOG_UPDATE, "Uploading of the metadata success, Encrypting the file");
            Status::Success
        }
        Err(e) => {
            log::warn!(target: LOG_UPDATE, "Update metadata error for folder {} with error {} {}", handler.folder_id(), e.code, e.message);
            Status::FatalError
        }
    };
    let file = ctx.item.borrow().file.clone();
    shared
        .journal
        .schedule_path_for_remote_discovery(file.as_bytes());
    shared.another_sync_needed.set(true);
    Some(Done::new(
        status,
        result.err().map(|e| e.message).unwrap_or_default(),
        ErrorCategory::NoError,
    ))
}

/// `UpdateMigratedE2eeMetadataJob::start`: the top-level folder migrated
/// to metadata 2.x by adding the user itself to it
/// (`UpdateE2eeFolderUsersMetadataJob::Add` with the account's
/// certificate), which stores every folder below again; the encryption
/// status of the folders is then the new one.
pub(super) async fn update_migrated_e2ee_metadata(
    ctx: JobCtx,
    full_remote_path: String,
    sub_job_items: Vec<(String, crate::item::SyncFileItemPtr)>,
) -> Outcome {
    let shared = &ctx.shared;
    let account = &shared.account;
    let Some(keys) = account.e2e() else {
        return Some(Done::new(
            Status::NormalError,
            "End-to-end encryption is not set up.",
            ErrorCategory::GenericError,
        ));
    };
    let outcome = crate::e2ee::update_folder_users_metadata(
        account,
        &shared.journal,
        &shared.remote_folder,
        crate::e2ee::FolderUsersOperation::Add,
        &full_remote_path,
        &account.dav_user(),
        &account.dav_display_name(),
        Some(keys.certificate.clone()),
    )
    .await;
    // slotSubJobFinished: the nested folders' items get their new status.
    let capability = from_end_to_end_encryption_api_version(
        account.capabilities().client_side_encryption_version(),
    );
    for (path, status) in &outcome.sub_folders {
        if let Some((_, item)) = sub_job_items.iter().find(|(k, _)| k == path) {
            let mut i = item.borrow_mut();
            i.e2e_encryption_status = item_encryption_status(*status);
            i.e2e_encryption_status_remote = item_encryption_status(*status);
            i.e2e_encryption_server_capability = capability;
        }
    }
    if outcome.code == 200 {
        let status = item_encryption_status(outcome.encryption_status);
        let item = {
            let mut i = ctx.item.borrow_mut();
            i.e2e_encryption_status = status;
            i.e2e_encryption_status_remote = status;
            i.clone()
        };
        if let Err(e) =
            shared.update_metadata_with(&item, crate::vfs::UpdateMetadataTypes::DATABASE_METADATA)
        {
            log::warn!(target: LOG, "Could not record the migrated folder {}: {e}", item.file);
        }
        Some(Done::ok())
    } else {
        Some(Done::new(
            Status::NormalError,
            outcome.message,
            ErrorCategory::GenericError,
        ))
    }
}
