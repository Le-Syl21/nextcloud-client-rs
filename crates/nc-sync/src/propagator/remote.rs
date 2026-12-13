// SPDX-FileCopyrightText: 2018 Nextcloud GmbH and Nextcloud contributors
// SPDX-FileCopyrightText: 2014 ownCloud GmbH
// SPDX-License-Identifier: GPL-2.0-or-later
//
// Port of upstream `src/libsync/propagateremotedelete.cpp`,
// `propagateremotemkdir.cpp` and `propagateremotemove.cpp`
// (nextcloud/desktop v34.0.5); the encrypted parts are in `encrypted.rs`.

//! The jobs that act on the server: DELETE, MKCOL (+ PROPFIND of the new
//! folder's permissions) and MOVE.

use nc_dav::{JobOptions, NetworkError, Target};
use nc_journal::remote_permissions::{MountedPermissionAlgorithm, Permission, RemotePermissions};

use super::{Done, JobCtx, Outcome, classify_error, error_category_from_network_error};
use crate::filesystem::{self, FilePermissionsRestore, FolderPermissions};
use crate::item::{
    ErrorCategory, LockStatus, Status, SyncFileItem, SynchronizationOptions,
    current_msecs_since_epoch,
};
use crate::vfs::{ConvertToPlaceholderResult, VfsMode};
use nc_journal::csync::ItemType;
use nc_journal::pinstate::PinState;

fn opts(ctx: &JobCtx) -> JobOptions {
    JobOptions::with_cancel(ctx.shared.soft_abort.child_token())
}

fn lock_if_header(ctx: &JobCtx, file: &str, lock_token: &str) -> Vec<u8> {
    format!(
        "<{}{}> (<opaquelocktoken:{}>)",
        ctx.shared.account.dav_url_string(),
        file,
        lock_token
    )
    .into_bytes()
}

/// `PropagateRemoteDelete::start` + `slotDeleteJobFinished`.
pub(super) async fn remote_delete(ctx: JobCtx) -> Outcome {
    if ctx.shared.abort_requested.get() {
        return None;
    }
    let encrypted = {
        let i = ctx.item.borrow();
        log::info!(target: "nextcloud.sync.propagator.remotedelete", "Start propagate remote delete job for {}", i.file);
        !i.encrypted_file_name.is_empty() || i.is_encrypted()
    };
    if encrypted {
        return super::encrypted::remote_delete_encrypted(&ctx).await;
    }
    let (file, original_file, locked, lock_token, wants, is_dir) = {
        let i = ctx.item.borrow();
        (
            i.file.clone(),
            i.original_file.clone(),
            i.locked,
            i.lock_token.clone(),
            i.wants_specific_actions,
            i.is_directory(),
        )
    };
    let mut headers = Vec::new();
    if locked == LockStatus::LockedItem {
        headers.push(("If", lock_if_header(&ctx, &file, &lock_token)));
    }
    ctx.shared.active_add(ctx.id, false);
    // createDeleteJob(filename): a suffix virtual file is deleted under its
    // remote name (propagateremotedelete.cpp:55-62).
    let mut remote_filename = file.clone();
    if ctx.item.borrow().item_type == ItemType::VirtualFile {
        let vfs = &ctx.shared.options.vfs;
        if vfs.mode() == VfsMode::WithSuffix {
            let n = remote_filename
                .len()
                .saturating_sub(vfs.file_suffix().len());
            if remote_filename.is_char_boundary(n) {
                remote_filename.truncate(n);
            }
        }
    }
    let reply = nc_dav::jobs::delete(
        &ctx.shared.account,
        &Target::Dav(ctx.shared.full_remote_path(&remote_filename)),
        &headers,
        wants == SynchronizationOptions::WantsPermanentDeletion,
        &opts(&ctx),
    )
    .await;
    ctx.shared.active_remove(ctx.id);
    let err = reply.error;
    let http_status = reply.http_status;
    {
        let mut i = ctx.item.borrow_mut();
        i.http_error_code = http_status;
        i.response_time_stamp = reply.response_timestamp();
        i.request_id = reply.request_id.as_bytes().to_vec();
    }
    if err != NetworkError::NoError && err != NetworkError::ContentNotFoundError {
        let status = classify_error(err, http_status, Some(&ctx.shared.another_sync_needed), &[]);
        return Some(Done::new(
            status,
            reply.error_string(),
            error_category_from_network_error(err),
        ));
    }
    // A 404 reply is also considered a success here: We want to make sure
    // a file is gone from the server. It not being there in the first place
    // is ok.
    if http_status != 204 && http_status != 404 {
        // Normally we expect "204 No Content"
        return Some(Done::new(
            Status::NormalError,
            format!(
                "Wrong HTTP code returned by server. Expected 204, but received \"{} {}\".",
                http_status, reply.reason_phrase
            ),
            ErrorCategory::GenericError,
        ));
    }
    if ctx
        .shared
        .journal
        .delete_file_record(&original_file, is_dir)
        .is_err()
    {
        log::warn!(target: "nextcloud.sync.propagator.remotedelete", "could not delete file from local DB {original_file}");
        return Some(Done::new(
            Status::NormalError,
            format!("Could not delete file record {original_file} from local DB"),
            ErrorCategory::GenericError,
        ));
    }
    ctx.shared.journal.commit("Remote Remove", true);
    Some(Done::ok())
}

/// `PropagateItemJob::hasEncryptedAncestor`.
fn has_encrypted_ancestor(ctx: &JobCtx) -> bool {
    let file = ctx.item.borrow().file.clone();
    matches!(
        ctx.shared.journal.find_encrypted_ancestor_for_record(&file),
        Ok(Some(rec)) if rec.is_valid() && rec.is_e2e_encrypted()
    )
}

/// `PropagateRemoteMkdir::start` .. `success`.
pub(super) async fn remote_mkdir(ctx: JobCtx) -> Outcome {
    if ctx.shared.abort_requested.get() {
        return None;
    }
    let file = ctx.item.borrow().file.clone();
    ctx.shared.active_add(ctx.id, false);
    if ctx.delete_existing {
        let _ = nc_dav::jobs::delete(
            &ctx.shared.account,
            &Target::Dav(ctx.shared.full_remote_path(&file)),
            &[],
            false,
            &opts(&ctx),
        )
        .await;
    }
    // slotMkdir
    let (original_file, rename_target) = {
        let i = ctx.item.borrow();
        (i.original_file.clone(), i.rename_target.clone())
    };
    if !original_file.is_empty() && !rename_target.is_empty() && rename_target != original_file {
        let existing_file = ctx
            .shared
            .full_local_path(&ctx.shared.adjust_renamed_path(&original_file));
        let target_file = ctx.shared.full_local_path(&rename_target);
        if let Err(e) = filesystem::rename(&existing_file, &target_file) {
            ctx.shared.active_remove(ctx.id);
            return Some(Done::new(
                Status::NormalError,
                e,
                ErrorCategory::GenericError,
            ));
        }
        ctx.shared
            .emit(super::PropagatorEvent::TouchedFile(existing_file));
        ctx.shared
            .emit(super::PropagatorEvent::TouchedFile(target_file));
    }
    let parent_path = file.rfind('/').map_or("", |p| &file[..p]).to_owned();
    let Ok(parent_rec) = ctx.shared.journal.get_file_record(parent_path.as_bytes()) else {
        ctx.shared.active_remove(ctx.id);
        return Some(Done::new(
            Status::NormalError,
            "",
            ErrorCategory::GenericError,
        ));
    };
    let parent_rec = parent_rec.unwrap_or_default();
    // hasEncryptedAncestor(): we should be encrypted as well since our
    // parent is.
    let mut encrypted_upload = None;
    if has_encrypted_ancestor(&ctx) {
        let remote_parent_path = if parent_rec.e2e_mangled_name.is_empty() {
            parent_path.clone()
        } else {
            String::from_utf8_lossy(&parent_rec.e2e_mangled_name).into_owned()
        };
        match super::encrypted::setup_encrypted_upload(&ctx, &remote_parent_path).await {
            Some(u) => encrypted_upload = Some(u),
            None => {
                log::warn!(target: "nextcloud.sync.propagator.remotemkdir", "Error setting up encryption.");
                ctx.shared.active_remove(ctx.id);
                return Some(Done::new(
                    Status::FatalError,
                    "Failed to create encrypted folder.",
                    ErrorCategory::GenericError,
                ));
            }
        }
    }
    // slotStartMkcolJob / slotStartEncryptedMkcolJob
    if ctx.shared.abort_requested.get() {
        ctx.shared.active_remove(ctx.id);
        if let Some(u) = encrypted_upload {
            u.finish().await;
        }
        return None;
    }
    let (dav_path, headers) = match &encrypted_upload {
        Some(u) => (
            ctx.shared.full_remote_path(&u.remote_file),
            vec![("e2e-token", u.token().as_bytes().to_vec())],
        ),
        None => (ctx.shared.full_remote_path(&file), Vec::new()),
    };
    let reply = nc_dav::jobs::mkcol(
        &ctx.shared.account,
        &Target::Dav(dav_path.clone()),
        &headers,
        &opts(&ctx),
    )
    .await;
    // slotMkcolJobFinished
    ctx.shared.active_remove(ctx.id);
    let uploaded_encrypted = encrypted_upload.is_some();
    if let Some(u) = encrypted_upload {
        // since we are done, we need to unlock a folder in case it was locked
        u.finish().await;
    }
    let err = reply.error;
    {
        let mut i = ctx.item.borrow_mut();
        i.http_error_code = reply.http_status;
        i.response_time_stamp = reply.response_timestamp();
        i.request_id = reply.request_id.as_bytes().to_vec();
        i.file_id = reply.raw_header("OC-FileId").to_vec();
        i.error_string = reply.error_string();
    }
    // finalizeMkColJob
    let http_code = ctx.item.borrow().http_error_code;
    if http_code == 405 {
        // This happens when the directory already exists. Nothing to do.
        log::debug!(target: "nextcloud.sync.propagator.remotemkdir", "Folder {dav_path} already exists.");
    } else if err != NetworkError::NoError {
        let status = classify_error(err, http_code, Some(&ctx.shared.another_sync_needed), &[]);
        let msg = ctx.item.borrow().error_string.clone();
        return Some(Done::new(
            status,
            msg,
            error_category_from_network_error(err),
        ));
    } else if http_code != 201 {
        // Normally we expect "201 Created"
        return Some(Done::new(
            Status::NormalError,
            format!(
                "Wrong HTTP code returned by server. Expected 201, but received \"{} {}\".",
                http_code, reply.reason_phrase
            ),
            ErrorCategory::GenericError,
        ));
    }
    ctx.shared.active_add(ctx.id, false);
    let result = nc_dav::jobs::propfind(
        &ctx.shared.account,
        &dav_path,
        &[
            "http://owncloud.org/ns:share-types",
            "http://owncloud.org/ns:permissions",
            "http://nextcloud.org/ns:is-mount-root",
        ],
        &opts(&ctx),
    )
    .await;
    ctx.shared.active_remove(ctx.id);
    match result {
        Ok(result) => {
            let algorithm = if ctx.shared.account.server_has_mount_root_property() {
                MountedPermissionAlgorithm::UseMountRootProperty
            } else {
                MountedPermissionAlgorithm::WildGuessMountedSubProperty
            };
            let mut i = ctx.item.borrow_mut();
            i.remote_perm = RemotePermissions::from_server_string_with(
                result.get("permissions").map_or("", String::as_str),
                algorithm,
                &result,
            );
            i.shared_by_me = !result.get("share-types").is_none_or(|v| v.is_empty());
            i.is_shared = i.remote_perm.has_permission(Permission::IsShared) || i.shared_by_me;
            i.last_share_state_fetched_timestamp = current_msecs_since_epoch();
        }
        Err(reply) => {
            return Some(Done::new(
                Status::NormalError,
                "",
                error_category_from_network_error(reply.error),
            ));
        }
    }
    if uploaded_encrypted || ctx.item.borrow().is_encrypted() {
        // We still need to mark that folder encrypted in case we were uploading it as encrypted one
        // Another scenario, is we are creating a new folder because of move operation on an encrypted folder that works via remove + re-upload
        ctx.shared.active_add(ctx.id, false);
        let file_id = String::from_utf8_lossy(&ctx.item.borrow().file_id).into_owned();
        let create_record = |status| {
            ctx.item.borrow_mut().e2e_encryption_status = status;
            let item = ctx.item.borrow().clone();
            ctx.shared.update_metadata(&item).is_ok()
        };
        let result = crate::e2ee::encrypt_folder(
            &ctx.shared.account,
            &ctx.shared.journal,
            dav_path.strip_prefix('/').unwrap_or(&dav_path),
            &file,
            &ctx.shared.remote_folder,
            &file_id,
            Some(&create_record),
        )
        .await;
        // slotEncryptFolderFinished
        match result {
            crate::e2ee::EncryptFolderResult::Success(status) => {
                ctx.shared.active_remove(ctx.id);
                let mut i = ctx.item.borrow_mut();
                i.e2e_encryption_status = status;
                i.e2e_encryption_status_remote = status;
                if i.is_encrypted() {
                    i.e2e_encryption_server_capability =
                        crate::item::from_end_to_end_encryption_api_version(
                            ctx.shared
                                .account
                                .capabilities()
                                .client_side_encryption_version(),
                        );
                }
            }
            crate::e2ee::EncryptFolderResult::Error(_) => {
                ctx.shared.active_remove(ctx.id);
                return Some(Done::new(
                    Status::FatalError,
                    format!("Failed to encrypt a folder {file}"),
                    ErrorCategory::GenericError,
                ));
            }
        }
    }
    // success(): Never save the etag on first mkdir.
    // Only fully propagated directories should have the etag set.
    let mut item_copy: SyncFileItem = ctx.item.borrow().clone();
    item_copy.etag.clear();
    // save the file id already so we can detect rename or remove
    match ctx.shared.update_metadata(&item_copy) {
        Err(e) => {
            return Some(Done::new(
                Status::FatalError,
                format!("Error writing metadata to the database: {e}"),
                ErrorCategory::GenericError,
            ));
        }
        Ok(ConvertToPlaceholderResult::Locked) => {
            return Some(Done::new(
                Status::FatalError,
                format!("The file {} is currently in use", item_copy.file),
                ErrorCategory::GenericError,
            ));
        }
        Ok(_) => {}
    }
    Some(Done::ok())
}

/// `PropagateRemoteMove::start` + `slotMoveJobFinished`.
pub(super) async fn remote_move(ctx: JobCtx) -> Outcome {
    if ctx.shared.abort_requested.get() {
        return None;
    }
    let (file, rename_target, original_file) = {
        let i = ctx.item.borrow();
        (
            i.file.clone(),
            i.rename_target.clone(),
            i.original_file.clone(),
        )
    };
    let origin = ctx.shared.adjust_renamed_path(&file);
    if origin == rename_target {
        // The parent has been renamed already so there is nothing more to do.
        return finalize(&ctx);
    }
    let mut remote_source = ctx.shared.full_remote_path(&origin);
    let mut remote_destination = clean_path(&format!(
        "{}{}",
        ctx.shared.account.dav_url_path(),
        ctx.shared.full_remote_path(&rename_target)
    ));
    let vfs = ctx.shared.options.vfs.clone();
    let itype = ctx.item.borrow().item_type;
    debug_assert!(
        itype != ItemType::VirtualFileDownload && itype != ItemType::VirtualFileDehydration
    );
    if vfs.mode() == VfsMode::WithSuffix && itype != ItemType::Directory {
        // (propagateremotemove.cpp:116-171)
        let suffix = vfs.file_suffix().to_owned();
        let source_had_suffix = remote_source.ends_with(&suffix);
        let destination_had_suffix = remote_destination.ends_with(&suffix);
        // Remote source and destination definitely shouldn't have the suffix
        if source_had_suffix {
            remote_source.truncate(remote_source.len() - suffix.len());
        }
        if destination_had_suffix {
            remote_destination.truncate(remote_destination.len() - suffix.len());
        }
        let folder_target = rename_target.clone();
        // Users can rename the file *and at the same time* add or remove the vfs
        // suffix. That's a complicated case where a remote rename plus a local hydration
        // change is requested. We don't currently deal with that. Instead, the rename
        // is propagated and the local vfs suffix change is reverted.
        // The discovery would still set up _renameTarget without the changed
        // suffix, since that's what must be propagated to the remote but the local
        // file may have a different name. folderTargetAlt will contain this potential
        // name.
        let mut folder_target_alt = folder_target.clone();
        if itype == ItemType::File {
            debug_assert!(!source_had_suffix && !destination_had_suffix);
            // If foo -> bar.owncloud, the rename target will be "bar"
            folder_target_alt = format!("{folder_target}{suffix}");
        } else if itype == ItemType::VirtualFile {
            debug_assert!(source_had_suffix && destination_had_suffix);
            // If foo.owncloud -> bar, the rename target will be "bar.owncloud"
            if folder_target_alt.ends_with(&suffix) {
                folder_target_alt.truncate(folder_target_alt.len() - suffix.len());
            }
        }
        let local_target = ctx.shared.full_local_path(&folder_target);
        let local_target_alt = ctx.shared.full_local_path(&folder_target_alt);
        // If the expected target doesn't exist but a file with different hydration
        // state does, rename the local file to bring it in line with what the discovery
        // has set up.
        if !filesystem::file_exists(&local_target) && filesystem::file_exists(&local_target_alt) {
            if let Err(error) =
                filesystem::unchecked_rename_replace(&local_target_alt, &local_target)
            {
                return Some(Done::new(
                    Status::NormalError,
                    format!(
                        "Could not rename {folder_target_alt} to {folder_target}, error: {error}"
                    ),
                    ErrorCategory::GenericError,
                ));
            }
            log::info!(target: "nextcloud.sync.propagator.remotemove", "Suffix vfs required local rename of {folder_target_alt} to {folder_target}");
        }
    }
    ctx.shared.active_add(ctx.id, false);
    let reply = nc_dav::jobs::move_(
        &ctx.shared.account,
        &Target::Dav(remote_source),
        &remote_destination,
        &[],
        &opts(&ctx),
    )
    .await;
    ctx.shared.active_remove(ctx.id);
    let err = reply.error;
    {
        let mut i = ctx.item.borrow_mut();
        i.http_error_code = reply.http_status;
        i.response_time_stamp = reply.response_timestamp();
        i.request_id = reply.request_id.as_bytes().to_vec();
    }
    let http_code = reply.http_status;
    if err != NetworkError::NoError {
        let status = classify_error(err, http_code, Some(&ctx.shared.another_sync_needed), &[]);
        let file_path = ctx.shared.full_local_path(&rename_target);
        let file_path_original = ctx.shared.full_local_path(&original_file);
        let _permissions = FilePermissionsRestore::new(
            &filesystem::parent_dir(&file_path_original),
            FolderPermissions::ReadWrite,
        );
        if filesystem::rename(&file_path, &file_path_original).is_err() {
            log::warn!(target: "nextcloud.sync.propagator.remotemove", "Could not MOVE file {file_path_original} to {file_path} with error: {} and failed to restore it !", reply.error_string());
        } else {
            log::warn!(target: "nextcloud.sync.propagator.remotemove", "Could not MOVE file {file_path_original} to {file_path} with error: {} and successfully restored it.", reply.error_string());
            let mut restored_item: SyncFileItem = ctx.item.borrow().clone();
            restored_item.rename_target = original_file.clone();
            match ctx.shared.update_metadata(&restored_item) {
                Err(e) => {
                    return Some(Done::new(
                        Status::FatalError,
                        format!("Error updating metadata: {e}"),
                        ErrorCategory::GenericError,
                    ));
                }
                Ok(ConvertToPlaceholderResult::Locked) => {
                    return Some(Done::new(
                        Status::SoftError,
                        format!("The file {} is currently in use", restored_item.file),
                        ErrorCategory::GenericError,
                    ));
                }
                Ok(_) => {}
            }
        }
        return Some(Done::new(
            status,
            reply.error_string(),
            ErrorCategory::GenericError,
        ));
    }
    if http_code != 201 {
        // Normally we expect "201 Created"
        return Some(Done::new(
            Status::NormalError,
            format!(
                "Wrong HTTP code returned by server. Expected 201, but received \"{} {}\".",
                http_code, reply.reason_phrase
            ),
            ErrorCategory::GenericError,
        ));
    }
    finalize(&ctx)
}

/// `QDir::cleanPath`: collapses `//`, resolves `.` and `..`, drops a
/// trailing `/`.
pub(crate) fn clean_path(p: &str) -> String {
    let absolute = p.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|s| *s != "..") {
                    out.pop();
                } else if !absolute {
                    out.push("..");
                }
            }
            s => out.push(s),
        }
    }
    let joined = out.join("/");
    if absolute {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_owned()
    } else {
        joined
    }
}

/// `PropagateRemoteMove::finalize`.
fn finalize(ctx: &JobCtx) -> Outcome {
    let (file, rename_target, original_file, is_dir) = {
        let i = ctx.item.borrow();
        (
            i.file.clone(),
            i.rename_target.clone(),
            i.original_file.clone(),
            i.is_directory(),
        )
    };
    // Retrieve old db data.
    let old_record = match ctx.shared.journal.get_file_record(original_file.as_bytes()) {
        Ok(r) => r.unwrap_or_default(),
        Err(_) => {
            log::warn!(target: "nextcloud.sync.propagator.remotemove", "Could not get file from local DB {original_file}");
            return Some(Done::new(
                Status::NormalError,
                format!("Could not get file {original_file} from local DB"),
                ErrorCategory::GenericError,
            ));
        }
    };
    let vfs = ctx.shared.options.vfs.clone();
    let pin_state = vfs.pin_state(&original_file);
    let target_file = ctx.shared.full_local_path(&rename_target);
    if filesystem::file_exists(&target_file) {
        // Delete old db data.
        if ctx
            .shared
            .journal
            .delete_file_record(&original_file, false)
            .is_err()
        {
            log::warn!(target: "nextcloud.sync.propagator.remotemove", "could not delete file from local DB {original_file}");
            return Some(Done::new(
                Status::NormalError,
                format!("Could not delete file record {original_file} from local DB"),
                ErrorCategory::GenericError,
            ));
        }
        if !vfs.set_pin_state(&original_file, PinState::Inherited) {
            log::warn!(target: "nextcloud.sync.propagator.remotemove", "Could not set pin state of {original_file} to inherited");
        }
    }
    let mut new_item: SyncFileItem = ctx.item.borrow().clone();
    new_item.lock_token.clear();
    new_item.locked = LockStatus::UnlockedItem;
    if old_record.is_valid() {
        new_item.checksum_header = old_record.checksum_header.clone();
        if new_item.size != old_record.file_size {
            log::warn!(target: "nextcloud.sync.propagator.remotemove", "File sizes differ on server vs sync journal: {} {}", new_item.size, old_record.file_size);
            // the server might have claimed a different size, we take the old one from the DB
            new_item.size = old_record.file_size;
        }
    }
    match ctx.shared.update_metadata(&new_item) {
        Err(e) if filesystem::file_exists(&target_file) => {
            return Some(Done::new(
                Status::FatalError,
                format!("Error updating metadata: {e}"),
                ErrorCategory::GenericError,
            ));
        }
        Ok(ConvertToPlaceholderResult::Locked) => {
            return Some(Done::new(
                Status::SoftError,
                format!("The file {} is currently in use", new_item.file),
                ErrorCategory::GenericError,
            ));
        }
        // (Upstream dereferences the error result when the target file is
        // gone; it goes on here.)
        _ => {}
    }
    if let Some(pin_state) = pin_state
        && pin_state != PinState::Inherited
        && !vfs.set_pin_state(&new_item.rename_target, pin_state)
        && filesystem::file_exists(&target_file)
    {
        return Some(Done::new(
            Status::NormalError,
            "Error setting pin state",
            ErrorCategory::GenericError,
        ));
    }
    if is_dir {
        ctx.shared
            .renamed_directories
            .borrow_mut()
            .insert(file.clone(), rename_target.clone());
        if !super::local::adjust_selective_sync(&ctx.shared.journal, &file, &rename_target) {
            return Some(Done::new(
                Status::FatalError,
                "Error writing metadata to the database",
                ErrorCategory::GenericError,
            ));
        }
    }
    ctx.shared.journal.commit("Remote Rename", true);
    Some(Done::ok())
}

#[cfg(test)]
mod tests {
    use super::clean_path;

    #[test]
    fn derived_clean_path() {
        assert_eq!(clean_path("/a//b/./c/"), "/a/b/c");
        assert_eq!(clean_path("/a/b/../c"), "/a/c");
        assert_eq!(clean_path("/"), "/");
    }
}
