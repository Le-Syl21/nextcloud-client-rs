// SPDX-FileCopyrightText: 2024 Nextcloud GmbH and Nextcloud contributors
// SPDX-License-Identifier: GPL-2.0-or-later
//
// Port of upstream `src/libsync/bulkpropagatordownloadjob.{h,cpp}` and
// `OwncloudPropagator::addBulkPropagateDownloadItem`
// (nextcloud/desktop v34.0.5).

//! `BulkPropagatorDownloadJob`: with the cfapi VFS, the new virtual files of
//! a directory are created in one `CfCreatePlaceholders` call.

use nc_journal::remote_permissions::Permission;

use super::{ErrorCategory, JobId, JobState, NodeKind, Propagator, Status, filesystem};
use crate::item::{LockOwnerType, LockStatus, SyncFileItemPtr};
use crate::vfs::ConvertToPlaceholderResult;
use nc_journal::csync::ItemType;

const LOG: &str = "nextcloud.sync.propagator.bulkdownload";

impl Propagator {
    /// `addBulkPropagateDownloadItem(item, directories)`: the item goes to
    /// the bulk download job of the innermost directory, created on first
    /// use.
    pub(super) fn add_bulk_propagate_download_item(
        &mut self,
        item: &SyncFileItemPtr,
        directories: &[(String, JobId)],
    ) {
        let top = directories.last().expect("root").1;
        let sub = self.directory(top).sub_jobs;
        let found = self
            .composite(sub)
            .jobs_to_do
            .iter()
            .copied()
            .find(|j| matches!(self.nodes[*j].kind, NodeKind::BulkDownload(_)));
        let job = match found {
            Some(job) => job,
            None => {
                let job = self.add_node(NodeKind::BulkDownload(Vec::new()));
                self.composite_append_job(sub, job);
                job
            }
        };
        // addDownloadItem
        {
            let i = item.borrow();
            debug_assert!(
                i.is_directory()
                    || i.item_type == ItemType::VirtualFileDehydration
                    || i.item_type == ItemType::VirtualFile
            );
            if i.is_directory()
                || (i.item_type != ItemType::VirtualFileDehydration
                    && i.item_type != ItemType::VirtualFile)
            {
                log::warn!(target: LOG, "Failed to process bulk download for a non-virtual file {}", i.original_file);
                return;
            }
        }
        if let NodeKind::BulkDownload(files) = &mut self.nodes[job].kind {
            files.push(item.clone());
        }
    }

    fn bulk_download_files(&mut self, id: JobId) -> &mut Vec<SyncFileItemPtr> {
        match &mut self.nodes[id].kind {
            NodeKind::BulkDownload(files) => files,
            _ => panic!("not a bulk download job"),
        }
    }

    /// `BulkPropagatorDownloadJob::scheduleSelfOrChild`.
    pub(super) fn bulk_download_schedule_self_or_child(&mut self, id: JobId) -> bool {
        if self.bulk_download_files(id).is_empty() {
            return false;
        }
        self.nodes[id].state = JobState::Running;
        let status = self.bulk_download_start(id);
        self.nodes[id].state = JobState::Finished;
        // done(status): finished(status)
        self.emit_job_finished(id, status);
        false
    }

    /// `BulkPropagatorDownloadJob::start`: the status it finishes with.
    fn bulk_download_start(&mut self, id: JobId) -> Status {
        if self.shared.abort_requested.get() {
            return self.bulk_download_abort_with_error(None, Status::NormalError, String::new());
        }
        // v35: no placeholder through a link
        let all = std::mem::take(self.bulk_download_files(id));
        let mut kept = Vec::with_capacity(all.len());
        for file_to_download in all {
            let file = file_to_download.borrow().file.clone();
            if !self.shared.local_path_contains_symlink(&file) {
                kept.push(file_to_download);
                continue;
            }
            log::warn!(target: LOG, "Do not create a placeholder through a symlink {file}");
            {
                let mut i = file_to_download.borrow_mut();
                i.status = Status::FileIgnored;
                i.error_string = super::SYMLINK_NOT_SUPPORTED.to_owned();
            }
            self.emit_item_completed(&file_to_download, ErrorCategory::NoError);
        }
        *self.bulk_download_files(id) = kept;
        if self.bulk_download_files(id).is_empty() {
            return Status::Success;
        }
        let files = self.bulk_download_files(id).clone();
        for file_to_download in &files {
            let file = file_to_download.borrow().file.clone();
            debug_assert_eq!(file_to_download.borrow().item_type, ItemType::VirtualFile);
            if self.shared.local_file_name_clash(&file) {
                file_to_download.borrow_mut().status = Status::FileNameClash;
                self.emit_item_completed(file_to_download, ErrorCategory::GenericError);
                let native = file.replace('/', "\\");
                log::warn!(target: LOG, "File {native} can not be downloaded because of a local file name clash!");
                return self.bulk_download_abort_with_error(
                    Some(file_to_download),
                    Status::FileNameClash,
                    format!(
                        "File {native} can not be downloaded because of a local file name clash!"
                    ),
                );
            }
        }

        let vfs = self.shared.options.vfs.clone();
        debug_assert_eq!(vfs.mode(), crate::vfs::VfsMode::WindowsCfApi);
        if let Err(e) = vfs.create_placeholders(&files) {
            log::error!(target: LOG, "Could not create placholders: {e}");
            for file_to_download in &files {
                file_to_download.borrow_mut().status = Status::NormalError;
                self.emit_item_completed(file_to_download, ErrorCategory::GenericError);
            }
            return self.bulk_download_abort_with_error(None, Status::NormalError, e);
        }

        for file_to_download in &files {
            if let Err(status) = self.bulk_download_update_metadata(file_to_download) {
                return status;
            }
            let (remote_perm, file) = {
                let i = file_to_download.borrow();
                (i.remote_perm, i.file.clone())
            };
            if !remote_perm.is_null() && !remote_perm.has_permission(Permission::CanWrite) {
                // make sure ReadOnly flag is preserved for placeholder, similarly to regular files
                filesystem::set_file_read_only(&self.shared.full_local_path(&file), true);
            }
            file_to_download.borrow_mut().status = Status::Success;
            self.emit_item_completed(file_to_download, ErrorCategory::GenericError);
        }
        self.bulk_download_files(id).clear();
        Status::Success
    }

    /// `BulkPropagatorDownloadJob::updateMetadata`; `Err` carries the
    /// status the job finished with.
    fn bulk_download_update_metadata(&mut self, item: &SyncFileItemPtr) -> Result<(), Status> {
        let file = item.borrow().file.clone();
        let full_file_name = self.shared.full_local_path(&file);
        let result = self.shared.update_metadata(&item.borrow());
        match result {
            Err(e) => {
                return Err(self.bulk_download_abort_with_error(
                    Some(item),
                    Status::FatalError,
                    format!("Error updating metadata: {e}"),
                ));
            }
            Ok(ConvertToPlaceholderResult::Locked) => {
                return Err(self.bulk_download_abort_with_error(
                    Some(item),
                    Status::SoftError,
                    format!("The file {file} is currently in use"),
                ));
            }
            Ok(_) => {}
        }
        self.shared.journal.commit("download file start2", true);
        let i = item.borrow();
        let is_lock_owned_by_current_user = i.lock_owner_id == self.shared.account.dav_user();
        let is_user_lock_owned_by_current_user =
            i.lock_owner_type == LockOwnerType::UserLock && is_lock_owned_by_current_user;
        let is_token_lock_owned_by_current_user =
            i.lock_owner_type == LockOwnerType::TokenLock && is_lock_owned_by_current_user;
        let read_only =
            !i.remote_perm.is_null() && !i.remote_perm.has_permission(Permission::CanWrite);
        if i.locked == LockStatus::LockedItem
            && !is_user_lock_owned_by_current_user
            && !is_token_lock_owned_by_current_user
        {
            log::debug!(target: LOG, "{full_file_name} file is locked: making it read only");
            filesystem::set_file_read_only(&full_file_name, true);
        } else {
            log::debug!(target: LOG, "{full_file_name} file is not locked: making it {}", if read_only { "read only" } else { "read write" });
            filesystem::set_file_read_only_weak(&full_file_name, read_only);
        }
        Ok(())
    }

    /// `BulkPropagatorDownloadJob::abortWithError`: returns the status of
    /// `done(status)`. The synchronous abort of a plain `PropagatorJob`
    /// does nothing.
    fn bulk_download_abort_with_error(
        &mut self,
        item: Option<&SyncFileItemPtr>,
        status: Status,
        error: String,
    ) -> Status {
        log::info!(target: LOG, "finished with status {status:?} {error}");
        if let Some(item) = item {
            {
                let mut i = item.borrow_mut();
                i.error_string = error;
                i.status = status;
            }
            self.emit_item_completed(item, ErrorCategory::GenericError);
        }
        status
    }
}
