// SPDX-FileCopyrightText: 2020 Nextcloud GmbH and Nextcloud contributors
// SPDX-FileCopyrightText: 2018 ownCloud GmbH
// SPDX-License-Identifier: GPL-2.0-or-later
//
// Port of upstream `src/libsync/vfs/suffix/vfs_suffix.{h,cpp}`
// (nextcloud/desktop v34.0.5).

//! `VfsSuffix`: virtual files as 1-byte `name.nextcloud` files.
//!
//! A dehydrated file is a placeholder named after the real file plus
//! [`APPLICATION_DOTVIRTUALFILE_SUFFIX`], one byte long, with the remote
//! mtime. Its journal row carries the suffixed name and the type
//! `ItemTypeVirtualFile`. Pin states live in the journal's `flags` table.
//! There is no kernel help: hydration happens when the journal row is
//! marked `ItemTypeVirtualFileDownload` (or a parent is pinned
//! `AlwaysLocal`) and the next sync downloads the file.

use std::cell::RefCell;

use super::{
    AvailabilityRecursivity, AvailabilityResult, ConvertToPlaceholderResult, PinState, StatData,
    UpdateMetadataTypes, Vfs, VfsMode, VfsSetupParams, availability_in_db, pin_state_in_db,
    set_pin_state_in_db,
};
use crate::filesystem::{self, FileStat};
use crate::item::{SyncFileItem, SyncFileItemPtr};
use crate::sync_file_status::SyncFileStatus;
use nc_journal::csync::ItemType;

const LOG: &str = "nextcloud.sync.vfs.suffix";

/// `APPLICATION_DOTVIRTUALFILE_SUFFIX`: `"." APPLICATION_VIRTUALFILE_SUFFIX`
/// (`NEXTCLOUD.cmake:87`, `config.h.in:36`).
///
/// It is the official client's suffix, not one of our own: a suffix folder
/// must stay readable by both clients (`ncsync takeover` / `handback`).
pub const APPLICATION_DOTVIRTUALFILE_SUFFIX: &str = ".nextcloud";

/// `VfsSuffix`.
#[derive(Debug, Default)]
pub struct VfsSuffix {
    setup_params: RefCell<VfsSetupParams>,
}

impl VfsSuffix {
    pub fn new() -> Self {
        Self::default()
    }

    fn journal(&self) -> Option<std::sync::Arc<nc_journal::journal::SyncJournalDb>> {
        self.setup_params.borrow().journal.clone()
    }

    fn filesystem_path(&self) -> String {
        self.setup_params.borrow().filesystem_path.clone()
    }
}

impl Vfs for VfsSuffix {
    fn mode(&self) -> VfsMode {
        VfsMode::WithSuffix
    }

    fn file_suffix(&self) -> &str {
        APPLICATION_DOTVIRTUALFILE_SUFFIX
    }

    fn params(&self) -> VfsSetupParams {
        self.setup_params.borrow().clone()
    }

    /// `start(params)` + `startImpl(params)` (`vfs_suffix.cpp:37-56`).
    fn start(&self, params: VfsSetupParams) {
        *self.setup_params.borrow_mut() = params;
        let Some(journal) = self.journal() else {
            return;
        };
        // It is unsafe for the database to contain any ".owncloud" file entries
        // that are not marked as a virtual file. These could be real .owncloud
        // files that were synced before vfs was enabled.
        let mut to_wipe = Vec::new();
        if journal
            .get_files_below_path(b"", |rec| {
                if !rec.is_virtual_file()
                    && rec
                        .path
                        .ends_with(APPLICATION_DOTVIRTUALFILE_SUFFIX.as_bytes())
                {
                    to_wipe.push(rec.path_str());
                }
            })
            .is_err()
        {
            log::warn!(target: LOG, "Could not get files below path \"\" from local DB");
        }
        for path in to_wipe {
            if journal.delete_file_record(&path, false).is_err() {
                log::warn!(target: LOG, "Failed to delete file record from local DB {path}");
            }
        }
    }

    fn stop(&self) {}

    fn unregister_folder(&self) {}

    fn socket_api_pin_state_actions_shown(&self) -> bool {
        true
    }

    fn is_hydrating(&self) -> bool {
        false
    }

    /// `vfs_suffix.cpp:70-81`.
    fn update_metadata(
        &self,
        sync_item: &SyncFileItem,
        file_path: &str,
        _replaces_file: &str,
    ) -> Result<ConvertToPlaceholderResult, String> {
        if sync_item.modtime <= 0 {
            return Err("Error updating metadata due to invalid modification time".to_owned());
        }
        log::debug!(target: LOG, "setModTime {file_path} {}", sync_item.modtime);
        filesystem::set_mod_time(file_path, sync_item.modtime);
        Ok(ConvertToPlaceholderResult::Ok)
    }

    fn update_placeholder_mark_in_sync(
        &self,
        _file_path: &str,
        _item: &SyncFileItem,
    ) -> Result<ConvertToPlaceholderResult, String> {
        // Upstream returns `{QString{}}`: an error with an empty message.
        Err(String::new())
    }

    fn is_place_holder_in_sync(&self, _file_path: &str) -> bool {
        true
    }

    /// `vfs_suffix.cpp:83-111`.
    fn create_placeholder(&self, item: &SyncFileItem) -> Result<(), String> {
        if item.modtime <= 0 {
            return Err("Error updating metadata due to invalid modification time".to_owned());
        }

        // The concrete shape of the placeholder is also used in isDehydratedPlaceholder() below
        let fn_ = format!("{}{}", self.filesystem_path(), item.file);
        if !fn_.ends_with(self.file_suffix()) {
            debug_assert!(false, "vfs file isn't ending with suffix");
            return Err("vfs file isn't ending with suffix".to_owned());
        }

        let size = std::fs::metadata(&fn_).map(|m| m.len()).ok();
        if size.is_some_and(|s| s > 1)
            && !filesystem::verify_file_unchanged(&fn_, item.size, item.modtime)
        {
            return Err(
                "Cannot create a placeholder because a file with the placeholder name already exist"
                    .to_owned(),
            );
        }

        std::fs::write(&fn_, b" ").map_err(|e| e.to_string())?;
        log::debug!(target: LOG, "setModTime {fn_} {}", item.modtime);
        filesystem::set_mod_time(&fn_, item.modtime);
        Ok(())
    }

    /// `vfs_suffix.cpp:113-126`.
    fn create_placeholders(&self, items: &[SyncFileItemPtr]) -> Result<(), String> {
        for one_item in items {
            self.create_placeholder(&one_item.borrow())?;
        }
        Ok(())
    }

    /// `vfs_suffix.cpp:128-154`.
    fn dehydrate_placeholder(&self, item: &SyncFileItem) -> Result<(), String> {
        let mut virtual_item = item.clone();
        virtual_item.file = item.rename_target.clone();
        self.create_placeholder(&virtual_item)?;

        if item.file != item.rename_target {
            // can be the same when renaming foo -> foo.owncloud to dehydrate
            let _ = std::fs::remove_file(format!("{}{}", self.filesystem_path(), item.file));
        }

        let Some(journal) = self.journal() else {
            return Ok(());
        };
        // Move the item's pin state
        let pin = journal
            .internal_pin_states()
            .raw_for_path(item.file.as_bytes());
        if let Some(pin) = pin
            && pin != PinState::Inherited
        {
            self.set_pin_state(&item.rename_target, pin);
            self.set_pin_state(&item.file, PinState::Inherited);
        }

        // Ensure the pin state isn't contradictory
        if self.pin_state(&item.rename_target) == Some(PinState::AlwaysLocal) {
            self.set_pin_state(&item.rename_target, PinState::Unspecified);
        }
        Ok(())
    }

    fn needs_metadata_update(&self, _item: &SyncFileItem) -> bool {
        false
    }

    fn convert_to_placeholder(
        &self,
        _filename: &str,
        _item: &SyncFileItem,
        _replaces_file: &str,
        _update_type: UpdateMetadataTypes,
    ) -> Result<ConvertToPlaceholderResult, String> {
        // Nothing necessary
        Ok(ConvertToPlaceholderResult::Ok)
    }

    /// `vfs_suffix.cpp:162-168`.
    fn is_dehydrated_placeholder(&self, file_path: &str) -> bool {
        if !file_path.ends_with(self.file_suffix()) {
            return false;
        }
        filesystem::file_exists(file_path) && filesystem::get_size(file_path) == 1
    }

    /// `vfs_suffix.cpp:170-177`.
    fn stat_type_virtual_file(&self, stat: &mut FileStat, _stat_data: StatData<'_>) -> bool {
        if stat
            .name
            .ends_with(APPLICATION_DOTVIRTUALFILE_SUFFIX.as_bytes())
        {
            stat.item_type = ItemType::VirtualFile;
            return true;
        }
        false
    }

    fn set_pin_state(&self, folder_path: &str, state: PinState) -> bool {
        log::debug!(target: LOG, "setPinState {folder_path} {state:?}");
        match self.journal() {
            Some(journal) => set_pin_state_in_db(&journal, folder_path, state),
            None => false,
        }
    }

    fn pin_state(&self, folder_path: &str) -> Option<PinState> {
        let journal = self.journal()?;
        pin_state_in_db(&journal, folder_path)
    }

    fn availability(
        &self,
        folder_path: &str,
        _recursive_check: AvailabilityRecursivity,
    ) -> AvailabilityResult {
        match self.journal() {
            Some(journal) => availability_in_db(&journal, folder_path),
            None => Err(super::AvailabilityError::DbError),
        }
    }

    fn file_status_changed(&self, _system_file_name: &str, _file_status: SyncFileStatus) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_journal::journal::SyncJournalDb;
    use std::sync::Arc;

    fn started() -> (tempfile::TempDir, VfsSuffix, Arc<SyncJournalDb>) {
        let dir = tempfile::tempdir().unwrap();
        let journal = Arc::new(SyncJournalDb::new(dir.path().join(".sync_test.db")));
        let vfs = VfsSuffix::new();
        vfs.start(VfsSetupParams {
            filesystem_path: format!("{}/", dir.path().to_string_lossy()),
            journal: Some(journal.clone()),
            ..VfsSetupParams::default()
        });
        (dir, vfs, journal)
    }

    #[test]
    fn placeholder_shape() {
        let (dir, vfs, _journal) = started();
        let item = SyncFileItem {
            file: "a.txt.nextcloud".to_owned(),
            modtime: 1_600_000_000,
            ..SyncFileItem::default()
        };
        vfs.create_placeholder(&item).unwrap();
        let path = format!("{}/a.txt.nextcloud", dir.path().to_string_lossy());
        assert_eq!(std::fs::read(&path).unwrap(), b" ");
        assert_eq!(filesystem::get_mod_time(&path), 1_600_000_000);
        assert!(vfs.is_dehydrated_placeholder(&path));
        assert!(!vfs.is_dehydrated_placeholder(&path.replace(".nextcloud", "")));

        // A real file with the placeholder name is not overwritten.
        std::fs::write(&path, b"content").unwrap();
        assert!(vfs.create_placeholder(&item).is_err());

        let mut st = FileStat {
            name: b"x.nextcloud".to_vec(),
            ..FileStat::default()
        };
        assert!(vfs.stat_type_virtual_file(&mut st, StatData::DirPath("/")));
        assert_eq!(st.item_type, ItemType::VirtualFile);
    }

    #[test]
    fn dehydration_moves_the_pin_state() {
        let (dir, vfs, journal) = started();
        let real = format!("{}/f", dir.path().to_string_lossy());
        std::fs::write(&real, b"data").unwrap();
        vfs.set_pin_state("f", PinState::AlwaysLocal);
        let item = SyncFileItem {
            file: "f".to_owned(),
            rename_target: "f.nextcloud".to_owned(),
            modtime: 1_600_000_000,
            ..SyncFileItem::default()
        };
        vfs.dehydrate_placeholder(&item).unwrap();
        assert!(!std::path::Path::new(&real).exists());
        assert!(vfs.is_dehydrated_placeholder(&format!("{real}.nextcloud")));
        let pins = journal.internal_pin_states();
        assert_eq!(pins.raw_for_path(b"f"), Some(PinState::Inherited));
        // AlwaysLocal on a dehydrated file is contradictory.
        assert_eq!(
            pins.raw_for_path(b"f.nextcloud"),
            Some(PinState::Unspecified)
        );
    }
}
