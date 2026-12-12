// SPDX-FileCopyrightText: 2018 ownCloud GmbH
// SPDX-FileCopyrightText: 2020 Nextcloud GmbH and Nextcloud contributors
// SPDX-License-Identifier: LGPL-2.1-or-later
//
// Port of upstream `src/common/vfs.{h,cpp}` (nextcloud/desktop v34.0.5),
// without the Qt plugin loader: the plugins are compiled in.

//! The virtual files interface (`OCC::Vfs`) and its "off" implementation
//! (`VfsOff`).
//!
//! There are different ways of representing files locally that will only be
//! filled with data (hydrated) on demand: suffixed files, or the Windows
//! Cloud Files API. This interface decouples the sync algorithm and the
//! `Folder` from the details of how a particular VFS solution works. The
//! engine reaches it through [`crate::SyncOptions::vfs`].
//!
//! The plugins are [`VfsOff`], [`VfsSuffix`] (`docs/vfs-plan.md`, phases
//! V0 and V1) and, on Windows, `VfsCfApi` (on top of `nc_platform::cfapi`,
//! V4).

use std::cell::RefCell;
use std::fmt;
use std::sync::Arc;

use nc_dav::Account;
use nc_journal::journal::SyncJournalDb;
pub use nc_journal::pinstate::{PinState, VfsItemAvailability};

use crate::filesystem::FileStat;
use crate::item::{SyncFileItem, SyncFileItemPtr};
use crate::sync_file_status::SyncFileStatus;

#[cfg(windows)]
pub mod cfapi;
pub mod suffix;

#[cfg(windows)]
pub use cfapi::VfsCfApi;

pub use suffix::{APPLICATION_DOTVIRTUALFILE_SUFFIX, VfsSuffix};

/// `Vfs::Mode`: the kind of VFS in use (or no VFS).
///
/// Currently plugins and modes are one-to-one but that's not required.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum VfsMode {
    #[default]
    Off,
    WithSuffix,
    WindowsCfApi,
    XAttr,
}

impl VfsMode {
    /// `Vfs::modeToString`. The strings are used in the configuration and
    /// must be stable.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::WithSuffix => "suffix",
            Self::WindowsCfApi => "wincfapi",
            Self::XAttr => "xattr",
        }
    }

    /// `Vfs::modeFromString`, which does not know `xattr` (`vfs.cpp:44-55`).
    pub fn from_mode_string(s: &str) -> Option<Self> {
        match s {
            "off" => Some(Self::Off),
            "suffix" => Some(Self::WithSuffix),
            "wincfapi" => Some(Self::WindowsCfApi),
            _ => None,
        }
    }
}

/// `Vfs::ConvertToPlaceholderResult`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConvertToPlaceholderResult {
    Error,
    Ok,
    Locked,
}

/// `Vfs::UpdateMetadataTypes` (flags of `Vfs::UpdateMetadataType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpdateMetadataTypes(u8);

impl UpdateMetadataTypes {
    /// `Vfs::DatabaseMetadata`.
    pub const DATABASE_METADATA: Self = Self(1 << 0);
    /// `Vfs::FileMetadata`.
    pub const FILE_METADATA: Self = Self(1 << 1);
    /// `Vfs::AllMetadata`.
    pub const ALL_METADATA: Self = Self(Self::DATABASE_METADATA.0 | Self::FILE_METADATA.0);

    /// `testFlag`.
    pub fn test_flag(self, flag: Self) -> bool {
        self.0 & flag.0 == flag.0
    }
}

impl Default for UpdateMetadataTypes {
    fn default() -> Self {
        Self::ALL_METADATA
    }
}

/// `Vfs::AvailabilityError`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AvailabilityError {
    /// Availability can't be retrieved due to db error
    DbError,
    /// Availability not available since the item doesn't exist
    NoSuchItem,
}

/// `Vfs::AvailabilityResult`.
pub type AvailabilityResult = Result<VfsItemAvailability, AvailabilityError>;

/// `Vfs::AvailabilityRecursivity`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AvailabilityRecursivity {
    RecursiveAvailability,
    NotRecursiveAvailability,
}

/// `VfsSetupParams`: the parameters for initializing a Vfs instance.
#[derive(Clone, Default)]
pub struct VfsSetupParams {
    /// The full path to the folder on the local filesystem. Always ends
    /// with `/`.
    pub filesystem_path: String,
    /// Folder display name in Windows Explorer
    pub display_name: String,
    /// Folder alias
    pub alias: String,
    /// Folder registry navigation Pane CLSID
    pub navigation_pane_clsid: String,
    /// The path to the synced folder on the account. Always ends with `/`.
    pub remote_path: String,
    /// Account url, credentials etc for network calls
    pub account: Option<Arc<Account>>,
    /// Access to the sync folder's database. It must live at least until
    /// the [`Vfs::stop`] call.
    pub journal: Option<Arc<SyncJournalDb>>,
    /// Strings potentially passed on to the platform
    pub provider_name: String,
    pub provider_version: String,
    /// When registering with the system we might use a different
    /// presentation to identify the accounts.
    pub multiple_accounts_registered: bool,
}

impl fmt::Debug for VfsSetupParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VfsSetupParams")
            .field("filesystem_path", &self.filesystem_path)
            .field("display_name", &self.display_name)
            .field("alias", &self.alias)
            .field("remote_path", &self.remote_path)
            .field("provider_name", &self.provider_name)
            .field("provider_version", &self.provider_version)
            .finish_non_exhaustive()
    }
}

/// The platform-specific data `csync_vio_local_readdir` passes to
/// [`Vfs::stat_type_virtual_file`] (upstream's `void *stat_data`).
#[derive(Debug)]
pub enum StatData<'a> {
    /// `&handle->path`: the directory being listed (Unix,
    /// `csync_vio_local_unix.cpp:116`).
    DirPath(&'a str),
    /// `&handle->ffd`: the `WIN32_FIND_DATA` of the entry (Windows,
    /// `csync_vio_local_win.cpp:139`). The cfapi plugin may clear its
    /// `FILE_ATTRIBUTE_REPARSE_POINT` (`vfs_cfapi.cpp:290-293`), which the
    /// readdir then sees.
    #[cfg(windows)]
    FindData(&'a mut nc_platform::windows::FindData),
}

/// The `beginHydrating` / `doneHydrating` / `failureHydrating` signals of
/// `OCC::Vfs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HydrationSignal {
    /// `beginHydrating()`: the first hydration of a batch started.
    Begin,
    /// `doneHydrating()`: no hydration is left.
    Done,
    /// `failureHydrating(errorCode, statusCode, errorString, folderRelativePath)`.
    Failure {
        error_code: i32,
        status_code: i32,
        error_string: String,
        folder_path: String,
    },
}

/// Who receives the [`HydrationSignal`]s. They are emitted from the
/// threads of the Cloud Files callbacks and of the hydration, so the
/// listener forwards them (to the folder's event loop).
pub type HydrationListener = Arc<dyn Fn(HydrationSignal) + Send + Sync>;

/// `OCC::Vfs`: how to deal with virtual/placeholder files.
///
/// Upstream's `start()` stores the parameters in the base class and calls
/// the plugin's `startImpl()`; here [`Vfs::start`] does both and each
/// implementation keeps its own copy (returned by [`Vfs::params`]). The
/// db-backed pin state helpers of the base class are the free functions
/// [`set_pin_state_in_db`], [`pin_state_in_db`] and [`availability_in_db`].
///
/// The `beginHydrating` / `doneHydrating` / `failureHydrating` signals go
/// to the listener of [`Vfs::set_hydration_listener`].
pub trait Vfs: fmt::Debug {
    /// `mode()`.
    fn mode(&self) -> VfsMode;

    /// `fileSuffix()`: for `WithSuffix` modes, the suffix (including the
    /// dot).
    fn file_suffix(&self) -> &str;

    /// `params()`: the parameters the instance was started with.
    fn params(&self) -> VfsSetupParams;

    /// `start(params)`: initializes interaction with the VFS provider
    /// (`startImpl`).
    fn start(&self, params: VfsSetupParams);

    /// `stop()`: stop interaction with the VFS provider, like when the
    /// client application quits.
    fn stop(&self);

    /// `unregisterFolder()`: deregister the folder with the sync provider,
    /// like when a folder is removed.
    fn unregister_folder(&self);

    /// `socketApiPinStateActionsShown()`: whether the socket API should
    /// show pin state options.
    fn socket_api_pin_state_actions_shown(&self) -> bool;

    /// `isHydrating()`: a download of a file's data is currently ongoing.
    fn is_hydrating(&self) -> bool;

    /// Connects the `beginHydrating` / `doneHydrating` /
    /// `failureHydrating` signals. Only the plugins that hydrate by
    /// themselves emit them.
    fn set_hydration_listener(&self, _listener: Option<HydrationListener>) {}

    /// `updateMetadata(syncItem, filePath, replacesFile)`: update the
    /// placeholder metadata during discovery.
    fn update_metadata(
        &self,
        sync_item: &SyncFileItem,
        file_path: &str,
        replaces_file: &str,
    ) -> Result<ConvertToPlaceholderResult, String>;

    /// `updatePlaceholderMarkInSync(filePath, item)`.
    fn update_placeholder_mark_in_sync(
        &self,
        file_path: &str,
        item: &SyncFileItem,
    ) -> Result<ConvertToPlaceholderResult, String>;

    /// `isPlaceHolderInSync(filePath)`.
    fn is_place_holder_in_sync(&self, file_path: &str) -> bool;

    /// `createPlaceholder(item)`: create a new dehydrated placeholder.
    /// Called from `PropagateDownload`.
    fn create_placeholder(&self, item: &SyncFileItem) -> Result<(), String>;

    /// `createPlaceholders(items)`: create a list of new dehydrated
    /// placeholders.
    fn create_placeholders(&self, items: &[SyncFileItemPtr]) -> Result<(), String>;

    /// `dehydratePlaceholder(item)`: convert a hydrated placeholder to a
    /// dehydrated one. Called from `PropagateDownload`. This is different
    /// from delete+create because preserving some file metadata (like pin
    /// states) may be essential for some vfs plugins.
    fn dehydrate_placeholder(&self, item: &SyncFileItem) -> Result<(), String>;

    /// `needsMetadataUpdate(item)`: discovery hook, even unchanged files may
    /// need `UPDATE_METADATA` (cfapi wants local hydrated non-placeholder
    /// files to become hydrated placeholder files).
    fn needs_metadata_update(&self, item: &SyncFileItem) -> bool;

    /// `convertToPlaceholder(filename, item, replacesFile, updateType)`:
    /// convert a new file to a hydrated placeholder. Calling it on a file
    /// that already is a placeholder must be acceptable. `replaces_file` can
    /// contain a filesystem path to a placeholder this one supersedes.
    fn convert_to_placeholder(
        &self,
        filename: &str,
        item: &SyncFileItem,
        replaces_file: &str,
        update_type: UpdateMetadataTypes,
    ) -> Result<ConvertToPlaceholderResult, String>;

    /// `isDehydratedPlaceholder(filePath)`: whether the file at the given
    /// absolute path is a dehydrated placeholder.
    fn is_dehydrated_placeholder(&self, file_path: &str) -> bool;

    /// `statTypeVirtualFile(stat, stat_data)`: like
    /// [`Vfs::is_dehydrated_placeholder`] but used from sync discovery. Sets
    /// `stat.item_type` if appropriate. Returning true means that the type
    /// was fully determined.
    fn stat_type_virtual_file(&self, stat: &mut FileStat, stat_data: StatData<'_>) -> bool;

    /// `setPinState(folderPath, state)`: sets the pin state for the item at
    /// a path and for all items below it. `folder_path` is relative to the
    /// sync folder, `""` for the root.
    fn set_pin_state(&self, folder_path: &str, state: PinState) -> bool;

    /// `pinState(folderPath)`: the pin state of an item at a path. `None`
    /// on retrieval error.
    fn pin_state(&self, folder_path: &str) -> Option<PinState>;

    /// `availability(folderPath, recursiveCheck)`: the user-facing
    /// availability of an item at a path.
    fn availability(
        &self,
        folder_path: &str,
        recursive_check: AvailabilityRecursivity,
    ) -> AvailabilityResult;

    /// `fileStatusChanged(systemFileName, fileStatus)` (a slot): update the
    /// in-sync state based on the `SyncFileStatusTracker` signal.
    fn file_status_changed(&self, system_file_name: &str, file_status: SyncFileStatus);
}

/// `Vfs::setPinStateInDb`: wipe the subtree, then set (unless `Inherited`).
pub fn set_pin_state_in_db(journal: &SyncJournalDb, folder_path: &str, state: PinState) -> bool {
    let path = folder_path.as_bytes();
    let pins = journal.internal_pin_states();
    pins.wipe_for_path_and_below(path);
    if state != PinState::Inherited {
        pins.set_for_path(path, state);
    }
    true
}

/// `Vfs::pinStateInDb`.
pub fn pin_state_in_db(journal: &SyncJournalDb, folder_path: &str) -> Option<PinState> {
    journal
        .internal_pin_states()
        .effective_for_path(folder_path.as_bytes())
}

/// `Vfs::availabilityInDb`.
pub fn availability_in_db(journal: &SyncJournalDb, folder_path: &str) -> AvailabilityResult {
    let path = folder_path.as_bytes();
    let pin = journal
        .internal_pin_states()
        .effective_for_path_recursive(path);
    // not being able to retrieve the pin state isn't too bad
    let Some(hydration_status) = journal.has_hydrated_or_dehydrated_files(path) else {
        return Err(AvailabilityError::DbError);
    };

    if hydration_status.has_dehydrated {
        if hydration_status.has_hydrated {
            return Ok(VfsItemAvailability::Mixed);
        }
        if pin == Some(PinState::OnlineOnly) {
            return Ok(VfsItemAvailability::OnlineOnly);
        }
        return Ok(VfsItemAvailability::AllDehydrated);
    } else if hydration_status.has_hydrated {
        if pin == Some(PinState::AlwaysLocal) {
            return Ok(VfsItemAvailability::AlwaysLocal);
        }
        return Ok(VfsItemAvailability::AllHydrated);
    }
    Err(AvailabilityError::NoSuchItem)
}

/// `VfsOff`: the implementation of [`Vfs`] for [`VfsMode::Off`], which does
/// nothing (`vfs.h:328-369`).
#[derive(Debug, Default)]
pub struct VfsOff {
    setup_params: RefCell<VfsSetupParams>,
}

impl VfsOff {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Vfs for VfsOff {
    fn mode(&self) -> VfsMode {
        VfsMode::Off
    }

    fn file_suffix(&self) -> &str {
        ""
    }

    fn params(&self) -> VfsSetupParams {
        self.setup_params.borrow().clone()
    }

    fn start(&self, params: VfsSetupParams) {
        *self.setup_params.borrow_mut() = params;
    }

    fn stop(&self) {}

    fn unregister_folder(&self) {}

    fn socket_api_pin_state_actions_shown(&self) -> bool {
        false
    }

    fn is_hydrating(&self) -> bool {
        false
    }

    fn update_metadata(
        &self,
        _sync_item: &SyncFileItem,
        _file_path: &str,
        _replaces_file: &str,
    ) -> Result<ConvertToPlaceholderResult, String> {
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

    fn create_placeholder(&self, _item: &SyncFileItem) -> Result<(), String> {
        Ok(())
    }

    fn create_placeholders(&self, _items: &[SyncFileItemPtr]) -> Result<(), String> {
        Ok(())
    }

    fn dehydrate_placeholder(&self, _item: &SyncFileItem) -> Result<(), String> {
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
        Ok(ConvertToPlaceholderResult::Ok)
    }

    fn is_dehydrated_placeholder(&self, _file_path: &str) -> bool {
        false
    }

    fn stat_type_virtual_file(&self, _stat: &mut FileStat, _stat_data: StatData<'_>) -> bool {
        false
    }

    fn set_pin_state(&self, _folder_path: &str, _state: PinState) -> bool {
        true
    }

    fn pin_state(&self, _folder_path: &str) -> Option<PinState> {
        Some(PinState::AlwaysLocal)
    }

    fn availability(
        &self,
        _folder_path: &str,
        _recursive_check: AvailabilityRecursivity,
    ) -> AvailabilityResult {
        Ok(VfsItemAvailability::AlwaysLocal)
    }

    fn file_status_changed(&self, _system_file_name: &str, _file_status: SyncFileStatus) {}
}

/// `Vfs::checkAvailability(path, mode)`: whether a folder can use `mode`.
/// Only cfapi has conditions (Windows).
pub fn check_availability(path: &str, mode: VfsMode) -> Result<(), String> {
    #[cfg(windows)]
    if mode == VfsMode::WindowsCfApi {
        return nc_platform::cfapi::check_availability(path);
    }
    let _ = (path, mode);
    Ok(())
}

/// `isVfsPluginAvailable(mode)`. Upstream loads the Qt plugin to find out;
/// here the plugins are compiled in: `off` and `suffix` (built on every OS
/// upstream, no CMake condition) and `cfapi` (Windows only, like
/// upstream's CMake). xattr is out of scope (`docs/vfs-plan.md` §2.5).
pub fn is_vfs_plugin_available(mode: VfsMode) -> bool {
    matches!(mode, VfsMode::Off | VfsMode::WithSuffix)
        || (cfg!(windows) && mode == VfsMode::WindowsCfApi)
}

/// `bestAvailableVfsMode()`: cfapi, then suffix, then xattr, then off.
pub fn best_available_vfs_mode() -> VfsMode {
    if is_vfs_plugin_available(VfsMode::WindowsCfApi) {
        return VfsMode::WindowsCfApi;
    }
    if is_vfs_plugin_available(VfsMode::WithSuffix) {
        return VfsMode::WithSuffix;
    }
    // For now the "suffix" backend has still precedence over the "xattr"
    // backend.
    if is_vfs_plugin_available(VfsMode::XAttr) {
        return VfsMode::XAttr;
    }
    VfsMode::Off
}

/// `createVfsFromPlugin(mode)`: `None` when the plugin is not available.
pub fn create_vfs_from_plugin(mode: VfsMode) -> Option<std::rc::Rc<dyn Vfs>> {
    match mode {
        VfsMode::Off => Some(std::rc::Rc::new(VfsOff::new())),
        VfsMode::WithSuffix => Some(std::rc::Rc::new(VfsSuffix::new())),
        #[cfg(windows)]
        VfsMode::WindowsCfApi => Some(std::rc::Rc::new(VfsCfApi::new())),
        _ => {
            log::error!(target: "plugins", "Could not load plugin: not existent or bad metadata {}", mode.as_str());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_strings() {
        for m in [VfsMode::Off, VfsMode::WithSuffix, VfsMode::WindowsCfApi] {
            assert_eq!(VfsMode::from_mode_string(m.as_str()), Some(m));
        }
        assert_eq!(VfsMode::XAttr.as_str(), "xattr");
        assert_eq!(VfsMode::from_mode_string("xattr"), None);
        assert_eq!(
            create_vfs_from_plugin(VfsMode::WithSuffix).map(|v| v.mode()),
            Some(VfsMode::WithSuffix)
        );
        if cfg!(windows) {
            assert_eq!(best_available_vfs_mode(), VfsMode::WindowsCfApi);
            assert_eq!(
                create_vfs_from_plugin(VfsMode::WindowsCfApi).map(|v| v.mode()),
                Some(VfsMode::WindowsCfApi)
            );
        } else {
            assert_eq!(best_available_vfs_mode(), VfsMode::WithSuffix);
            assert!(create_vfs_from_plugin(VfsMode::WindowsCfApi).is_none());
        }
        assert!(create_vfs_from_plugin(VfsMode::XAttr).is_none());
    }

    #[test]
    fn vfs_off_answers() {
        let vfs = VfsOff::new();
        assert_eq!(vfs.mode(), VfsMode::Off);
        assert_eq!(vfs.file_suffix(), "");
        assert_eq!(vfs.pin_state("a"), Some(PinState::AlwaysLocal));
        assert!(vfs.is_place_holder_in_sync("x"));
        assert!(
            vfs.update_placeholder_mark_in_sync("x", &SyncFileItem::default())
                .is_err()
        );
        assert_eq!(
            vfs.availability("", AvailabilityRecursivity::RecursiveAvailability),
            Ok(VfsItemAvailability::AlwaysLocal)
        );
        let mut st = FileStat::default();
        assert!(!vfs.stat_type_virtual_file(&mut st, StatData::DirPath("/")));
        assert!(UpdateMetadataTypes::ALL_METADATA.test_flag(UpdateMetadataTypes::FILE_METADATA));
        assert!(
            !UpdateMetadataTypes::DATABASE_METADATA.test_flag(UpdateMetadataTypes::FILE_METADATA)
        );
    }

    #[test]
    fn availability_from_db() {
        let dir = tempfile::tempdir().unwrap();
        let db = SyncJournalDb::new(dir.path().join(".sync_test.db"));
        assert_eq!(
            availability_in_db(&db, "a"),
            Err(AvailabilityError::NoSuchItem)
        );
        assert!(set_pin_state_in_db(&db, "a", PinState::OnlineOnly));
        assert_eq!(pin_state_in_db(&db, "a/b"), Some(PinState::OnlineOnly));
        assert!(set_pin_state_in_db(&db, "a", PinState::Inherited));
        assert_eq!(
            db.internal_pin_states().raw_for_path(b"a"),
            Some(PinState::Inherited)
        );
    }
}
