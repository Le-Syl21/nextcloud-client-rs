// SPDX-FileCopyrightText: 2020 Nextcloud GmbH and Nextcloud contributors
// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The Windows Cloud Files API layer of the virtual files: a port of
//! upstream's `src/libsync/vfs/cfapi/cfapiwrapper.cpp` (nextcloud/desktop
//! v34.0.5) without its Qt parts, plus `Vfs::checkAvailability`
//! (`src/common/vfs.cpp:57-80`).
//!
//! * registration: the `SyncRootManager` registry keys, `CfRegisterSyncRoot`
//!   and `CfUnregisterSyncRoot` with upstream's policies (§4.1 of
//!   `docs/vfs-plan.md`);
//! * connection: `CfConnectSyncRoot` with upstream's callback table (fetch
//!   data, cancel fetch data, fetch placeholders, and the four that only
//!   log). The provider side of a callback is a [`CfCallbacks`]
//!   implementation, called on the OS thread-pool thread that runs the
//!   callback; the data path of a hydration is a channel
//!   ([`HydrationEvent`]) instead of upstream's two `QLocalSocket`s (D4);
//! * placeholders: create (one or a batch), convert, update, mark in sync,
//!   dehydrate, pin states and the placeholder info.
//!
//! Paths are the port's `/`-separated strings; they are made native here.
//! Pin states use upstream's `OCC::PinState` names ([`PinState`]); the
//! `CF_PIN_STATE` values stay inside this module.
//!
//! Every function is synchronous and may block on the file system. None of
//! them reads file contents, so none of them hydrates a placeholder.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree, NTSTATUS, STATUS_SUCCESS,
    STATUS_UNSUCCESSFUL,
};
use windows_sys::Win32::Storage::CloudFilters::*;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_SPARSE_FILE,
    FILE_BASIC_INFO, GetFileAttributesW, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING,
};

use crate::paths::{from_long_win_path, long_win_path};

const LOG: &str = "nextcloud.sync.vfs.cfapi.wrapper";

/// `syncRootFlagsFull`: the sync root with the cfapi context menu.
pub const SYNC_ROOT_FLAGS_FULL: u32 = 34;
/// `syncRootFlagsNoCfApiContextMenu`: used when the branding enforces a
/// virtual files sync folder (`Theme::enforceVirtualFilesSyncFolder`).
pub const SYNC_ROOT_FLAGS_NO_CFAPI_CONTEXT_MENU: u32 = 2;

/// `syncRootManagerRegKey` (under `HKEY_LOCAL_MACHINE`).
pub const SYNC_ROOT_MANAGER_REG_KEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager";

/// `forbiddenLeadingCharacterInPath`.
const FORBIDDEN_LEADING_CHARACTER_IN_PATH: char = '#';

/// `HRESULT_FROM_WIN32(ERROR_NOT_A_CLOUD_FILE)`.
const HRESULT_NOT_A_CLOUD_FILE: i32 = (0x8007_0000_u32 | 376) as i32;

/// The `GetCurrentThreadEffectiveToken()` pseudo handle (an inline function
/// of `processthreadsapi.h`, so not in the bindings).
const CURRENT_THREAD_EFFECTIVE_TOKEN: HANDLE = -6isize as HANDLE;

/// `DRIVE_REMOTE` of `GetDriveTypeW`.
const DRIVE_REMOTE: u32 = 4;

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

/// `QDir::toNativeSeparators`.
fn native(path: &str) -> String {
    path.replace('/', "\\")
}

/// `QDir::fromNativeSeparators`.
fn from_native(path: &str) -> String {
    path.replace('\\', "/")
}

/// A NUL-terminated wide string read from a callback structure.
///
/// # Safety
///
/// `p` must be null or point to a NUL-terminated UTF-16 string.
unsafe fn from_wide_ptr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0;
    // SAFETY: the caller guarantees a NUL terminator, so every unit up to
    // it is readable.
    while unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` units were just read.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) })
}

/// `_com_error(hr).ErrorMessage()`: the system message of an `HRESULT`,
/// or `Unknown error 0x…` when it has none.
pub fn hresult_message(hr: i32) -> String {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        FORMAT_MESSAGE_FROM_SYSTEM, FORMAT_MESSAGE_IGNORE_INSERTS, FormatMessageW,
    };
    let mut buf = [0u16; 512];
    // SAFETY: `buf` is valid for its length, which is passed; no inserts.
    let len = unsafe {
        FormatMessageW(
            FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS,
            std::ptr::null(),
            hr as u32,
            0,
            buf.as_mut_ptr(),
            buf.len() as u32,
            std::ptr::null(),
        )
    };
    if len == 0 {
        return format!("Unknown error 0x{:08X}", hr as u32);
    }
    String::from_utf16_lossy(&buf[..len as usize])
        .trim_end()
        .to_owned()
}

/// `OCC::Utility::UnixTimeToLargeIntegerFiletime`.
fn unix_time_to_filetime(t: i64) -> i64 {
    t * 10_000_000 + 116_444_736_000_000_000
}

/// `CF_FS_METADATA` with the four times set to `modtime`.
fn fs_metadata(modtime: i64, size: i64, attributes: u32) -> CF_FS_METADATA {
    let ft = unix_time_to_filetime(modtime);
    CF_FS_METADATA {
        BasicInfo: FILE_BASIC_INFO {
            CreationTime: ft,
            LastAccessTime: ft,
            LastWriteTime: ft,
            ChangeTime: ft,
            FileAttributes: attributes,
        },
        FileSize: size,
    }
}

/// `createErrorMessageForPlaceholderUpdateAndCreate`: names the
/// limitation when a component of the path starts with `#`.
pub fn create_error_message_for_placeholder_update_and_create(
    path: &str,
    original_error_message: &str,
) -> String {
    let path = from_native(path);
    if !path.contains(&format!("/{FORBIDDEN_LEADING_CHARACTER_IN_PATH}")) {
        return original_error_message.to_owned();
    }
    for component in path.split('/') {
        if component.starts_with(FORBIDDEN_LEADING_CHARACTER_IN_PATH) {
            log::info!(target: LOG, "Failed to create/update a placeholder for path \"{path}\" that has a leading '#'.");
            return format!(
                "{original_error_message}: Paths beginning with '#' character are not supported in VFS mode."
            );
        }
    }
    original_error_message.to_owned()
}

// ---------------------------------------------------------------------------
// Placeholder compatibility mode

/// `PHCM_EXPOSE_PLACEHOLDERS`.
const PHCM_EXPOSE_PLACEHOLDERS: i8 = 2;

/// Makes the cloud placeholders visible as such to this process
/// (`RtlSetProcessPlaceholderCompatibilityMode(PHCM_EXPOSE_PLACEHOLDERS)`),
/// once. Upstream does not call it; it relies on the mode Windows gives
/// its executable. Ours (checked in the VM on Windows 11 25H2) start in
/// `PHCM_DISGUISE_PLACEHOLDERS`: a dehydrated placeholder then shows
/// neither `FILE_ATTRIBUTE_SPARSE_FILE` nor the cloud reparse tag, which
/// `isSparseFile` and `statTypeVirtualFile` need. The functions of this
/// module call it themselves; [`crate::windows::find_directory`] callers
/// that look at placeholders call it first.
pub fn expose_placeholders() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        use windows_sys::Wdk::Storage::FileSystem::{
            RtlQueryProcessPlaceholderCompatibilityMode, RtlSetProcessPlaceholderCompatibilityMode,
        };
        // SAFETY: plain calls without arguments other than the mode.
        let (previous, now) = unsafe {
            let previous = RtlSetProcessPlaceholderCompatibilityMode(PHCM_EXPOSE_PLACEHOLDERS);
            (previous, RtlQueryProcessPlaceholderCompatibilityMode())
        };
        log::info!(target: LOG, "Placeholder compatibility mode: {previous} -> {now}");
    });
}

// ---------------------------------------------------------------------------
// Pin states and placeholder info

/// `OCC::PinState` (`src/common/pinstate.h`), as `cfPinStateToPinState`
/// and `pinStateToCfPinState` map it onto `CF_PIN_STATE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinState {
    /// `CF_PIN_STATE_INHERIT`
    Inherited,
    /// `CF_PIN_STATE_PINNED`
    AlwaysLocal,
    /// `CF_PIN_STATE_UNPINNED`
    OnlineOnly,
    /// `CF_PIN_STATE_UNSPECIFIED`
    Unspecified,
    /// `CF_PIN_STATE_EXCLUDED`
    Excluded,
}

/// `cfPinStateToPinState`. Upstream has `Q_UNREACHABLE` for an unknown
/// value and returns `Inherited` in release builds.
fn cf_pin_state_to_pin_state(state: CF_PIN_STATE) -> PinState {
    match state {
        CF_PIN_STATE_UNSPECIFIED => PinState::Unspecified,
        CF_PIN_STATE_PINNED => PinState::AlwaysLocal,
        CF_PIN_STATE_UNPINNED => PinState::OnlineOnly,
        CF_PIN_STATE_EXCLUDED => PinState::Excluded,
        _ => PinState::Inherited,
    }
}

/// `pinStateToCfPinState`.
fn pin_state_to_cf_pin_state(state: PinState) -> CF_PIN_STATE {
    match state {
        PinState::Inherited => CF_PIN_STATE_INHERIT,
        PinState::AlwaysLocal => CF_PIN_STATE_PINNED,
        PinState::OnlineOnly => CF_PIN_STATE_UNPINNED,
        PinState::Unspecified => CF_PIN_STATE_UNSPECIFIED,
        PinState::Excluded => CF_PIN_STATE_EXCLUDED,
    }
}

/// `CfApiWrapper::SetPinRecurseMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetPinRecurseMode {
    /// `CF_SET_PIN_FLAG_NONE`
    NoRecurse,
    /// `CF_SET_PIN_FLAG_RECURSE`
    Recurse,
    /// `CF_SET_PIN_FLAG_RECURSE_ONLY`
    ChildrenOnly,
}

fn pin_recurse_mode_to_cf_set_pin_flags(mode: SetPinRecurseMode) -> CF_SET_PIN_FLAGS {
    match mode {
        SetPinRecurseMode::NoRecurse => CF_SET_PIN_FLAG_NONE,
        SetPinRecurseMode::Recurse => CF_SET_PIN_FLAG_RECURSE,
        SetPinRecurseMode::ChildrenOnly => CF_SET_PIN_FLAG_RECURSE_ONLY,
    }
}

/// `CfApiWrapper::PlaceHolderInfo`: what upstream reads of
/// `CF_PLACEHOLDER_BASIC_INFO`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaceholderInfo {
    /// `PinState`.
    pub pin_state: PinState,
    /// `InSyncState == CF_IN_SYNC_STATE_IN_SYNC`.
    pub in_sync: bool,
    /// `FileIdentity`, as stored by create, convert or update.
    pub file_identity: Vec<u8>,
}

/// `CfApiWrapper::FileHandle`: a handle opened by [`handle_for_path`],
/// closed on drop with the function that matches how it was opened.
#[derive(Debug)]
pub struct FileHandle {
    handle: HANDLE,
    protected: bool,
}

impl FileHandle {
    fn raw(&self) -> HANDLE {
        self.handle
    }
}

impl Drop for FileHandle {
    fn drop(&mut self) {
        if self.protected {
            // SAFETY: the handle came from `CfOpenFileWithOplock` and is
            // closed once.
            unsafe { CfCloseHandle(self.handle) };
        } else {
            // SAFETY: the handle came from `CreateFileW` and is closed once.
            unsafe { CloseHandle(self.handle) };
        }
    }
}

/// The attributes of `path`, `None` when it does not exist
/// (`FileSystem::fileExists` / `isDir`).
fn attributes_of(path: &str) -> Option<u32> {
    expose_placeholders();
    let w = wide(&long_win_path(path));
    // SAFETY: `w` is NUL-terminated.
    let attrs = unsafe { GetFileAttributesW(w.as_ptr()) };
    (attrs != INVALID_FILE_ATTRIBUTES).then_some(attrs)
}

/// `CfApiWrapper::isSparseFile`: `FILE_ATTRIBUTE_SPARSE_FILE`, the mark of
/// a dehydrated placeholder.
///
/// Like upstream, the attributes are not checked for
/// `INVALID_FILE_ATTRIBUTES`, whose bits include the sparse one: a path
/// that does not exist answers true.
pub fn is_sparse_file(path: &str) -> bool {
    expose_placeholders();
    let w = wide(&native(path));
    // SAFETY: `w` is NUL-terminated.
    let attributes = unsafe { GetFileAttributesW(w.as_ptr()) };
    attributes & FILE_ATTRIBUTE_SPARSE_FILE != 0
}

/// `CfApiWrapper::handleForPath`: a directory is opened with
/// `CfOpenFileWithOplock`, a file with `CreateFileW` without access and
/// without sharing. Neither reads data.
pub fn handle_for_path(path: &str) -> Option<FileHandle> {
    if path.is_empty() {
        log::warn!(target: LOG, "empty path");
        return None;
    }
    let Some(attrs) = attributes_of(path) else {
        log::warn!(target: LOG, "does not exist {path}");
        return None;
    };
    if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
        let w = wide(&native(path));
        let mut handle: HANDLE = std::ptr::null_mut();
        // SAFETY: `w` is NUL-terminated and `handle` outlives the call.
        let result =
            unsafe { CfOpenFileWithOplock(w.as_ptr(), CF_OPEN_FILE_FLAG_NONE, &mut handle) };
        if result == 0 {
            return Some(FileHandle {
                handle,
                protected: true,
            });
        }
        log::warn!(target: LOG, "Could not open handle for {path} result: {}", hresult_message(result));
    } else {
        let longpath = long_win_path(path);
        let w = wide(&longpath);
        // SAFETY: `w` is NUL-terminated; no security attributes, no
        // template.
        let handle = unsafe {
            CreateFileW(
                w.as_ptr(),
                0,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE {
            return Some(FileHandle {
                handle,
                protected: false,
            });
        }
        log::error!(target: LOG, "Could not CreateFile for longpath: {longpath} with error: {}", std::io::Error::last_os_error());
    }
    log::warn!(target: LOG, "no handle was created");
    None
}

/// `CfApiWrapper::findPlaceholderInfo`: `None` for a path that does not
/// exist, a file that is not a placeholder, or an error (logged).
pub fn find_placeholder_info(path: &str) -> Option<PlaceholderInfo> {
    attributes_of(path)?;
    let handle = handle_for_path(path)?;
    // A `u64` buffer keeps `CF_PLACEHOLDER_BASIC_INFO` aligned; 512 bytes
    // like upstream.
    let mut buffer = [0u64; 64];
    let mut actual_size = 0u32;
    // SAFETY: the handle is open; `buffer` is valid for the length passed
    // and `actual_size` outlives the call.
    let result = unsafe {
        CfGetPlaceholderInfo(
            handle.raw(),
            CF_PLACEHOLDER_INFO_BASIC,
            buffer.as_mut_ptr().cast(),
            std::mem::size_of_val(&buffer) as u32,
            &mut actual_size,
        )
    };
    if result == 0 {
        let base = buffer.as_ptr().cast::<CF_PLACEHOLDER_BASIC_INFO>();
        // SAFETY: on success the buffer starts with an initialized,
        // aligned `CF_PLACEHOLDER_BASIC_INFO`, followed by
        // `FileIdentityLength` bytes of identity within `actual_size`.
        let info = unsafe { &*base };
        let identity_offset = std::mem::offset_of!(CF_PLACEHOLDER_BASIC_INFO, FileIdentity);
        let available = (actual_size as usize).saturating_sub(identity_offset);
        let identity_len = (info.FileIdentityLength as usize).min(available);
        // SAFETY: `identity_len` bytes from the identity field lie within
        // the returned data, itself within `buffer`.
        let identity = unsafe {
            std::slice::from_raw_parts(base.cast::<u8>().add(identity_offset), identity_len)
        }
        .to_vec();
        return Some(PlaceholderInfo {
            pin_state: cf_pin_state_to_pin_state(info.PinState),
            in_sync: info.InSyncState == CF_IN_SYNC_STATE_IN_SYNC,
            file_identity: identity,
        });
    }
    if result != HRESULT_NOT_A_CLOUD_FILE {
        log::warn!(target: LOG, "Failed to retrieve placeholder info: {}", hresult_message(result));
    }
    // native file, not yet converted
    None
}

/// `CfApiWrapper::setPinState`.
pub fn set_pin_state(path: &str, state: PinState, mode: SetPinRecurseMode) -> Result<(), String> {
    let handle = handle_for_path(path);
    let raw = handle
        .as_ref()
        .map_or(std::ptr::null_mut(), FileHandle::raw);
    // SAFETY: `raw` is an open handle or null (the call then fails); no
    // overlapped I/O.
    let result = unsafe {
        CfSetPinState(
            raw,
            pin_state_to_cf_pin_state(state),
            pin_recurse_mode_to_cf_set_pin_flags(mode),
            std::ptr::null_mut(),
        )
    };
    if result == 0 {
        Ok(())
    } else {
        log::warn!(target: LOG, "Couldn't set pin state {state:?} for {path} with recurse mode {mode:?} : {}", hresult_message(result));
        Err("Couldn't set pin state".to_owned())
    }
}

/// `CfApiWrapper::isPlaceHolderInSync`: true for a path that is not a
/// placeholder.
pub fn is_placeholder_in_sync(path: &str) -> bool {
    find_placeholder_info(path).is_none_or(|info| info.in_sync)
}

/// The parent's default pin for a new placeholder
/// (`createPlaceholderInfo`, `createPlaceholdersInfo`): `OnlineOnly` under
/// an unpinned parent, otherwise `Inherited`.
fn default_pin_state_under(parent: &str) -> PinState {
    match find_placeholder_info(parent) {
        Some(info) if info.pin_state == PinState::OnlineOnly => PinState::OnlineOnly,
        _ => PinState::Inherited,
    }
}

/// The parent directory of a `/`-separated path.
fn parent_of(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['/', '\\']);
    match trimmed.rfind(['/', '\\']) {
        Some(0) => &trimmed[..1],
        Some(i) => &trimmed[..i],
        None => "",
    }
}

fn file_name_of(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['/', '\\']);
    trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed)
}

/// `CfApiWrapper::createPlaceholderInfo`: one dehydrated, in-sync
/// placeholder at `path` with the file id as raw identity, then its
/// default pin state.
pub fn create_placeholder_info(
    path: &str,
    modtime: i64,
    size: i64,
    file_id: &[u8],
) -> Result<(), String> {
    if modtime <= 0 {
        return Err(format!(
            "Could not update metadata due to invalid modification time for {path}: {modtime}"
        ));
    }
    let base = wide(&native(parent_of(path)));
    let relative = wide(file_name_of(path));
    // `QFileInfo(path).isDir()`: the entry usually does not exist yet.
    let is_dir = attributes_of(path).is_some_and(|a| a & FILE_ATTRIBUTE_DIRECTORY != 0);
    let mut entry = CF_PLACEHOLDER_CREATE_INFO {
        RelativeFileName: relative.as_ptr(),
        FsMetadata: fs_metadata(modtime, size, FILE_ATTRIBUTE_NORMAL),
        FileIdentity: file_id.as_ptr().cast(),
        FileIdentityLength: file_id.len() as u32,
        Flags: CF_PLACEHOLDER_CREATE_FLAG_MARK_IN_SYNC,
        Result: 0,
        CreateUsn: 0,
    };
    if is_dir {
        entry.Flags |= CF_PLACEHOLDER_CREATE_FLAG_DISABLE_ON_DEMAND_POPULATION;
        entry.FsMetadata.BasicInfo.FileAttributes = FILE_ATTRIBUTE_DIRECTORY;
        entry.FsMetadata.FileSize = 0;
    }
    log::debug!(target: LOG, "CfCreatePlaceholders {path} {modtime}");
    // SAFETY: `base`, `relative` and `file_id` outlive the call; one entry
    // is passed and written back (`Result`, `CreateUsn`).
    let result = unsafe {
        CfCreatePlaceholders(
            base.as_ptr(),
            &mut entry,
            1,
            CF_CREATE_FLAG_NONE,
            std::ptr::null_mut(),
        )
    };
    if result != 0 {
        log::warn!(target: LOG, "Couldn't create placeholder info for {path} : {}", hresult_message(result));
        return Err("Couldn't create placeholder info".to_owned());
    }
    let state = default_pin_state_under(parent_of(path));
    if set_pin_state(path, state, SetPinRecurseMode::NoRecurse).is_err() {
        return Err("Couldn't set the default inherit pin state".to_owned());
    }
    Ok(())
}

/// `CfApiWrapper::PlaceholdersInfo`: one entry of a batch creation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaceholdersInfo {
    /// The name relative to the batch's base directory.
    pub relative_path: String,
    pub file_id: Vec<u8>,
    pub modtime: i64,
    pub size: i64,
}

/// `CfApiWrapper::createPlaceholdersInfo`: the placeholders of one
/// directory in a single `CfCreatePlaceholders` call (entries with an
/// invalid modification time are skipped), then each one's default pin
/// state.
pub fn create_placeholders_info(
    local_base_path: &str,
    items_info: &[PlaceholdersInfo],
) -> Result<(), String> {
    let filtered: Vec<&PlaceholdersInfo> = items_info
        .iter()
        .filter(|info| {
            if info.modtime <= 0 {
                log::warn!(target: LOG, "Skip invalid modtime file:  {} modtime: {}", info.relative_path, info.modtime);
                return false;
            }
            true
        })
        .collect();
    let base = wide(&native(local_base_path));
    let names: Vec<Vec<u16>> = filtered
        .iter()
        .map(|info| wide(&native(&info.relative_path)))
        .collect();
    let full_path = |info: &PlaceholdersInfo| {
        format!(
            "{}/{}",
            from_native(local_base_path).trim_end_matches('/'),
            from_native(&info.relative_path)
        )
    };
    let mut entries: Vec<CF_PLACEHOLDER_CREATE_INFO> = filtered
        .iter()
        .zip(&names)
        .map(|(info, name)| {
            let mut entry = CF_PLACEHOLDER_CREATE_INFO {
                RelativeFileName: name.as_ptr(),
                FsMetadata: fs_metadata(info.modtime, info.size, FILE_ATTRIBUTE_NORMAL),
                FileIdentity: info.file_id.as_ptr().cast(),
                FileIdentityLength: info.file_id.len() as u32,
                Flags: CF_PLACEHOLDER_CREATE_FLAG_MARK_IN_SYNC,
                Result: 0,
                CreateUsn: 0,
            };
            if attributes_of(&full_path(info)).is_some_and(|a| a & FILE_ATTRIBUTE_DIRECTORY != 0) {
                entry.Flags |= CF_PLACEHOLDER_CREATE_FLAG_DISABLE_ON_DEMAND_POPULATION;
                entry.FsMetadata.BasicInfo.FileAttributes = FILE_ATTRIBUTE_DIRECTORY;
                entry.FsMetadata.FileSize = 0;
            }
            entry
        })
        .collect();
    let mut created = 0u32;
    // SAFETY: `base`, `names` and the file ids outlive the call; `entries`
    // holds `entries.len()` initialized entries that the call writes back.
    let result = unsafe {
        CfCreatePlaceholders(
            base.as_ptr(),
            entries.as_mut_ptr(),
            entries.len() as u32,
            CF_CREATE_FLAG_NONE,
            &mut created,
        )
    };
    if result != 0 {
        log::warn!(target: LOG, "Couldn't create placeholders info : {} number of placeholders created: {created}", hresult_message(result));
        for (info, entry) in filtered.iter().zip(&entries) {
            log::warn!(target: LOG, "{} {}", info.relative_path, hresult_message(entry.Result));
        }
        return Err("Couldn't create placeholder info".to_owned());
    }
    for info in &filtered {
        let path = full_path(info);
        let state = default_pin_state_under(parent_of(&path));
        if set_pin_state(&path, state, SetPinRecurseMode::NoRecurse).is_err() {
            return Err("Couldn't set the default inherit pin state".to_owned());
        }
    }
    Ok(())
}

/// The parts of a `SyncFileItem` that the update and convert functions
/// read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaceholderItem<'a> {
    /// `_modtime`
    pub modtime: i64,
    /// `_size`
    pub size: i64,
    /// `_fileId`
    pub file_id: &'a [u8],
    /// `isDirectory()`: a directory or a virtual directory.
    pub is_directory: bool,
    /// `_type == ItemTypeVirtualDirectory`
    pub is_virtual_directory: bool,
    /// `isEncrypted()`
    pub is_encrypted: bool,
}

/// `updatePlaceholderState`: `CfUpdatePlaceholder` with `MARK_IN_SYNC`
/// (and the metadata when `all_metadata`), then the previous pin state
/// restored, because Windows tends to lose it on updates.
fn update_placeholder_state(
    path: &str,
    item: &PlaceholderItem<'_>,
    replaces_path: &str,
    all_metadata: bool,
) -> Result<(), String> {
    if all_metadata && item.modtime <= 0 {
        return Err(format!(
            "Could not update metadata due to invalid modification time for {path}: {}",
            item.modtime
        ));
    }
    let info = if replaces_path.is_empty() {
        find_placeholder_info(path)
    } else {
        find_placeholder_info(replaces_path)
    };
    let Some(info) = info else {
        return Err("Can't update non existing placeholder info".to_owned());
    };
    let previous_pin_state = info.pin_state;
    // Attributes 0: unchanged.
    let metadata = fs_metadata(item.modtime, item.size, 0);
    log::info!(target: LOG, "updatePlaceholderState {path} {}", item.modtime);
    let update_flags = if item.is_directory && !item.is_encrypted {
        CF_UPDATE_FLAG_MARK_IN_SYNC | CF_UPDATE_FLAG_ENABLE_ON_DEMAND_POPULATION
    } else {
        CF_UPDATE_FLAG_MARK_IN_SYNC
    };
    let handle = handle_for_path(path);
    let raw = handle
        .as_ref()
        .map_or(std::ptr::null_mut(), FileHandle::raw);
    // SAFETY: `raw` is an open handle or null (the call then fails);
    // `metadata` and the file id outlive the call; no ranges, no USN, no
    // overlapped I/O.
    let result = unsafe {
        CfUpdatePlaceholder(
            raw,
            if all_metadata {
                &metadata
            } else {
                std::ptr::null()
            },
            item.file_id.as_ptr().cast(),
            item.file_id.len() as u32,
            std::ptr::null(),
            0,
            update_flags,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    // Upstream does not check this result; it only shows in the log here.
    if result != 0 {
        log::debug!(target: LOG, "CfUpdatePlaceholder {path}: {}", hresult_message(result));
    }
    drop(handle);
    // Pin state tends to be lost on updates, so restore it every time
    if set_pin_state(path, previous_pin_state, SetPinRecurseMode::NoRecurse).is_err() {
        return Err("Couldn't restore pin state".to_owned());
    }
    Ok(())
}

/// `CfApiWrapper::updatePlaceholderInfo`: metadata and in-sync state.
pub fn update_placeholder_info(
    path: &str,
    item: &PlaceholderItem<'_>,
    replaces_path: &str,
) -> Result<(), String> {
    update_placeholder_state(path, item, replaces_path, true)
}

/// `CfApiWrapper::updatePlaceholderMarkInSync`: the in-sync state only.
pub fn update_placeholder_mark_in_sync(
    path: &str,
    item: &PlaceholderItem<'_>,
    replaces_path: &str,
) -> Result<(), String> {
    update_placeholder_state(path, item, replaces_path, false)
}

/// `CfApiWrapper::dehydratePlaceholder`: a placeholder is unpinned, then
/// dehydrated over `[0, size)` and marked in sync; a plain file is
/// converted to a dehydrated placeholder.
pub fn dehydrate_placeholder(
    path: &str,
    modtime: i64,
    size: i64,
    file_id: &[u8],
) -> Result<(), String> {
    if modtime <= 0 {
        return Err(format!(
            "Could not update metadata due to invalid modification time for {path}: {modtime}"
        ));
    }
    if find_placeholder_info(path).is_some() {
        let _ = set_pin_state(path, PinState::OnlineOnly, SetPinRecurseMode::NoRecurse);
        let range = CF_FILE_RANGE {
            StartingOffset: 0,
            Length: size,
        };
        let handle = handle_for_path(path);
        let raw = handle
            .as_ref()
            .map_or(std::ptr::null_mut(), FileHandle::raw);
        // SAFETY: `raw` is an open handle or null (the call then fails);
        // the file id and the one range outlive the call.
        let result = unsafe {
            CfUpdatePlaceholder(
                raw,
                std::ptr::null(),
                file_id.as_ptr().cast(),
                file_id.len() as u32,
                &range,
                1,
                CF_UPDATE_FLAG_MARK_IN_SYNC | CF_UPDATE_FLAG_DEHYDRATE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if result != 0 {
            let message = create_error_message_for_placeholder_update_and_create(
                path,
                "Couldn't update placeholder info",
            );
            log::warn!(target: LOG, "{message} {path} : {}", hresult_message(result));
            return Err(message);
        }
    } else {
        let handle = handle_for_path(path);
        let raw = handle
            .as_ref()
            .map_or(std::ptr::null_mut(), FileHandle::raw);
        // SAFETY: `raw` is an open handle or null (the call then fails);
        // the file id outlives the call.
        let result = unsafe {
            CfConvertToPlaceholder(
                raw,
                file_id.as_ptr().cast(),
                file_id.len() as u32,
                CF_CONVERT_FLAG_MARK_IN_SYNC | CF_CONVERT_FLAG_DEHYDRATE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if result != 0 {
            let message = create_error_message_for_placeholder_update_and_create(
                path,
                "Couldn't convert to placeholder",
            );
            log::warn!(target: LOG, "{message} {path} : {}", hresult_message(result));
            return Err(message);
        }
    }
    Ok(())
}

/// The identity `convertToPlaceholder` and the transferred placeholders
/// give: the file id read as UTF-8, as a NUL-terminated UTF-16 string
/// (`(length + 1) * sizeof(wchar_t)` bytes). Create and update give the
/// raw bytes instead; upstream never reads the identity back.
fn utf16_identity(file_id: &[u8]) -> Vec<u8> {
    String::from_utf8_lossy(file_id)
        .encode_utf16()
        .chain(Some(0))
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// `CfApiWrapper::convertToPlaceholder`: a plain file or directory becomes
/// an in-sync placeholder (a directory a fully populated one, or one
/// populated on demand for a virtual directory), then gets the pin state
/// of `replaces_path` or `Inherited`.
pub fn convert_to_placeholder(
    path: &str,
    item: &PlaceholderItem<'_>,
    replaces_path: &str,
) -> Result<(), String> {
    let identity = utf16_identity(item.file_id);
    let flags = CF_CONVERT_FLAG_MARK_IN_SYNC
        | if item.is_directory {
            if item.is_virtual_directory {
                CF_CONVERT_FLAG_ENABLE_ON_DEMAND_POPULATION
            } else {
                CF_CONVERT_FLAG_ALWAYS_FULL
            }
        } else {
            CF_CONVERT_FLAG_MARK_IN_SYNC
        };
    let handle = handle_for_path(path);
    let raw = handle
        .as_ref()
        .map_or(std::ptr::null_mut(), FileHandle::raw);
    // SAFETY: `raw` is an open handle or null (the call then fails); the
    // identity outlives the call.
    let result = unsafe {
        CfConvertToPlaceholder(
            raw,
            identity.as_ptr().cast(),
            identity.len() as u32,
            flags,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    drop(handle);
    if result != 0 {
        let message = create_error_message_for_placeholder_update_and_create(
            path,
            "Couldn't convert to placeholder",
        );
        log::warn!(target: LOG, "{message} {path} : {}", hresult_message(result));
        return Err(message);
    }
    if !replaces_path.is_empty()
        && let Some(original) = find_placeholder_info(replaces_path)
    {
        return set_pin_state(path, original.pin_state, SetPinRecurseMode::NoRecurse);
    }
    set_pin_state(path, PinState::Inherited, SetPinRecurseMode::NoRecurse)
}

// ---------------------------------------------------------------------------
// Availability

/// `Vfs::checkAvailability` for `WindowsCfApi`: the folder must not be a
/// drive, must be on NTFS and must not be on a network drive. The texts
/// are upstream's.
pub fn check_availability(path: &str) -> Result<(), String> {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let native_path = native(path);
    let canonical = std::fs::canonicalize(long_win_path(path))
        .ok()
        .map(|p| from_long_win_path(&p.to_string_lossy()));
    if canonical
        .as_deref()
        .is_some_and(crate::paths::is_path_windows_drive_partition_root)
    {
        return Err(format!(
            "Please choose a different location. {native_path} is a drive. It doesn't support virtual files."
        ));
    }
    if crate::windows::file_system_for_path(path).as_deref() != Some("NTFS") {
        return Err(format!(
            "Please choose a different location. {native_path} isn't a NTFS file system. It doesn't support virtual files."
        ));
    }
    let root: String = native_path.chars().take(3).collect();
    let w = wide(&root);
    // SAFETY: `w` is NUL-terminated.
    if unsafe { GetDriveTypeW(w.as_ptr()) } == DRIVE_REMOTE {
        return Err(format!(
            "Please choose a different location. {native_path} is a network drive. It doesn't support virtual files."
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Registration

/// `retrieveWindowsSid`: the string SID of the user of the current
/// thread's effective token (`S-1-5-21-…`).
pub fn retrieve_windows_sid() -> Option<String> {
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, GetLastError};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_USER, TokenUser};
    let mut size = 0u32;
    // SAFETY: a size query: no buffer, `size` outlives the call.
    let ok = unsafe {
        GetTokenInformation(
            CURRENT_THREAD_EFFECTIVE_TOKEN,
            TokenUser,
            std::ptr::null_mut(),
            0,
            &mut size,
        )
    };
    // SAFETY: reads the calling thread's last error.
    let last_error = unsafe { GetLastError() };
    if ok != 0 || last_error != ERROR_INSUFFICIENT_BUFFER {
        log::error!(target: LOG, "GetTokenInformation for token size has failed with error {last_error}");
        return None;
    }
    // `u64` units keep the `TOKEN_USER` aligned.
    let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
    // SAFETY: `buffer` holds at least `size` bytes; `size` outlives the
    // call.
    let ok = unsafe {
        GetTokenInformation(
            CURRENT_THREAD_EFFECTIVE_TOKEN,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size,
            &mut size,
        )
    };
    if ok == 0 {
        log::error!(target: LOG, "GetTokenInformation failed with error {}", std::io::Error::last_os_error());
        return None;
    }
    // SAFETY: on success the buffer starts with an initialized, aligned
    // `TOKEN_USER` whose SID points inside the buffer.
    let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut string_sid: *mut u16 = std::ptr::null_mut();
    // SAFETY: `sid` is valid while `buffer` lives; the string is allocated
    // by the call and freed with `LocalFree` below.
    if unsafe { ConvertSidToStringSidW(sid, &mut string_sid) } == 0 {
        return None;
    }
    // SAFETY: the call returned a NUL-terminated string.
    let result = unsafe { from_wide_ptr(string_sid) };
    // SAFETY: allocated by `ConvertSidToStringSidW`, freed once.
    unsafe { LocalFree(string_sid.cast()) };
    Some(result)
}

/// The sync root id: `providerName!windowsSid!accountDisplayName!folderAlias`
/// (`createSyncRootRegistryKeys`, `cfapiwrapper.cpp:787-789`).
pub fn sync_root_id(
    provider_name: &str,
    windows_sid: &str,
    account_display_name: &str,
    folder_alias: &str,
) -> String {
    format!("{provider_name}!{windows_sid}!{account_display_name}!{folder_alias}")
}

/// What [`register_sync_root`] writes and passes to `CfRegisterSyncRoot`
/// (upstream's `registerSyncRoot` arguments).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncRootRegistration {
    /// The provider name (`Theme::appNameGUI()` upstream), the first part
    /// of the sync root id.
    pub provider_name: String,
    /// The provider version (`Theme::version()`).
    pub provider_version: String,
    /// The folder alias, the last part of the sync root id.
    pub folder_alias: String,
    /// `NamespaceCLSID`: the Explorer navigation pane CLSID.
    pub navigation_pane_clsid: String,
    /// `DisplayNameResource`.
    pub display_name: String,
    /// `Account::displayName()` (`user@host[:port]`).
    pub account_display_name: String,
    /// `Flags`: [`SYNC_ROOT_FLAGS_FULL`] or
    /// [`SYNC_ROOT_FLAGS_NO_CFAPI_CONTEXT_MENU`].
    pub flags: u32,
    /// `IconResource`: `<exe>,0` of this executable when `None`.
    pub icon_resource: Option<String>,
    /// `CustomStateHandler` and `ThumbnailProvider`: the CLSIDs of a shell
    /// extension DLL. Upstream always writes its own; we ship none, so
    /// `None` writes neither (docs/vfs-plan.md D6).
    pub shell_extension_clsids: Option<(String, String)>,
}

fn hklm() -> &'static windows_registry::Key {
    windows_registry::LOCAL_MACHINE
}

/// `createSyncRootRegistryKeys`: the `SyncRootManager\<id>` key that makes
/// Explorer show the progress, the states and the navigation pane entry.
/// On failure the key is removed again.
pub fn create_sync_root_registry_keys(reg: &SyncRootRegistration, sync_root_path: &str) -> bool {
    let Some(windows_sid) = retrieve_windows_sid().filter(|s| !s.is_empty()) else {
        log::warn!(target: LOG, "Failed to set Registry keys for shell integration, as windowsSid is empty. Progress bar will not work.");
        return false;
    };
    let id = sync_root_id(
        &reg.provider_name,
        &windows_sid,
        &reg.account_display_name,
        &reg.folder_alias,
    );
    let key_path = format!(r"{SYNC_ROOT_MANAGER_REG_KEY}\{id}");
    log::debug!(target: LOG, "syncRootPath {sync_root_path}  will use DisplayNameResource {}", reg.display_name);
    let icon = reg.icon_resource.clone().unwrap_or_else(|| {
        let exe = std::env::current_exe()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        format!("{},0", native(&from_long_win_path(&exe)))
    });
    let write = || -> windows_registry::Result<()> {
        let key = hklm().create(&key_path)?;
        key.set_u32("Flags", reg.flags)?;
        key.set_expand_string("DisplayNameResource", &reg.display_name)?;
        key.set_expand_string("IconResource", &icon)?;
        hklm()
            .create(format!(r"{key_path}\UserSyncRoots"))?
            .set_string(&windows_sid, sync_root_path)?;
        if let Some((custom_state, thumbnail)) = &reg.shell_extension_clsids {
            key.set_string("CustomStateHandler", custom_state)?;
            key.set_string("ThumbnailProvider", thumbnail)?;
        }
        key.set_string("NamespaceCLSID", &reg.navigation_pane_clsid)?;
        Ok(())
    };
    if let Err(e) = write() {
        log::warn!(target: LOG, "Failed to set Registry keys for shell integration. Progress bar will not work. ({e})");
        let _ = hklm().remove_tree(&key_path);
        return false;
    }
    log::info!(target: LOG, "Successfully set Registry keys for shell integration at: {key_path} . Progress bar will work.");
    true
}

/// The sync root ids under `SyncRootManager` that start with `prefix`.
fn sync_root_ids_with_prefix(prefix: &str) -> Vec<String> {
    let Ok(key) = hklm().open(SYNC_ROOT_MANAGER_REG_KEY) else {
        return Vec::new();
    };
    let Ok(keys) = key.keys() else {
        return Vec::new();
    };
    keys.filter(|id| id.starts_with(prefix)).collect()
}

/// `deleteSyncRootRegistryKey`: removes the keys of this provider, user
/// and account whose `UserSyncRoots` value is `sync_root_path`.
pub fn delete_sync_root_registry_key(
    sync_root_path: &str,
    provider_name: &str,
    account_display_name: &str,
) -> bool {
    if hklm().open(SYNC_ROOT_MANAGER_REG_KEY).is_err() {
        return true;
    }
    let Some(windows_sid) = retrieve_windows_sid().filter(|s| !s.is_empty()) else {
        log::warn!(target: LOG, "Failed to delete Registry key for shell integration on path {sync_root_path} . Because windowsSid is empty.");
        return false;
    };
    let pattern = format!("{provider_name}!{windows_sid}!{account_display_name}");
    let mut result = true;
    for id in sync_root_ids_with_prefix(&pattern) {
        let user_sync_roots = format!(r"{SYNC_ROOT_MANAGER_REG_KEY}\{id}\UserSyncRoots");
        let path = hklm()
            .open(&user_sync_roots)
            .and_then(|k| k.get_string(&windows_sid))
            .unwrap_or_default();
        if path == sync_root_path {
            result = hklm()
                .remove_tree(format!(r"{SYNC_ROOT_MANAGER_REG_KEY}\{id}"))
                .is_ok();
        }
    }
    result
}

/// One value of a saved `SyncRootManager\<id>` key: `subkey` is relative
/// to the key (empty for the key itself, `UserSyncRoots` for the users),
/// `ty` the registry type (`REG_SZ`, `REG_DWORD`...), `data` the raw bytes.
/// Not in upstream: the takeover keeps the official client's key and puts
/// it back at the hand-back (docs/vfs-plan.md §4.6, D5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedRegistryValue {
    pub subkey: String,
    pub name: String,
    pub ty: u32,
    pub data: Vec<u8>,
}

fn registry_type_code(ty: windows_registry::Type) -> u32 {
    use windows_registry::Type;
    match ty {
        Type::U32 => 4,          // REG_DWORD
        Type::U64 => 11,         // REG_QWORD
        Type::String => 1,       // REG_SZ
        Type::ExpandString => 2, // REG_EXPAND_SZ
        Type::MultiString => 7,  // REG_MULTI_SZ
        Type::Bytes => 3,        // REG_BINARY
        Type::Other(n) => n,
    }
}

/// Whether two native folder paths name the same folder (case and trailing
/// separator ignored, as NTFS paths compare).
fn same_native_folder(a: &str, b: &str) -> bool {
    let norm = |p: &str| {
        p.trim_end_matches(['\\', '/'])
            .replace('/', "\\")
            .to_lowercase()
    };
    norm(a) == norm(b)
}

/// The `SyncRootManager` sync root ids (of any provider) whose
/// `UserSyncRoots` value for the current user is `sync_root_path`.
pub fn sync_root_ids_for_path(sync_root_path: &str) -> Vec<String> {
    let Some(windows_sid) = retrieve_windows_sid().filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    sync_root_ids_with_prefix("")
        .into_iter()
        .filter(|id| {
            hklm()
                .open(format!(r"{SYNC_ROOT_MANAGER_REG_KEY}\{id}\UserSyncRoots"))
                .and_then(|k| k.get_string(&windows_sid))
                .is_ok_and(|p| same_native_folder(&p, sync_root_path))
        })
        .collect()
}

/// The values of `SyncRootManager\<id>` and of its `UserSyncRoots`
/// subkey, or `None` when the key does not exist.
pub fn save_sync_root_key(id: &str) -> Option<Vec<SavedRegistryValue>> {
    let base = format!(r"{SYNC_ROOT_MANAGER_REG_KEY}\{id}");
    let key = hklm().open(&base).ok()?;
    let mut out = Vec::new();
    let mut read = |subkey: &str, key: &windows_registry::Key| {
        if let Ok(values) = key.values() {
            for (name, value) in values {
                out.push(SavedRegistryValue {
                    subkey: subkey.to_owned(),
                    name,
                    ty: registry_type_code(value.ty()),
                    data: value.to_vec(),
                });
            }
        }
    };
    read("", &key);
    if let Ok(users) = hklm().open(format!(r"{base}\UserSyncRoots")) {
        read("UserSyncRoots", &users);
    }
    Some(out)
}

/// Writes back a key saved by [`save_sync_root_key`] (the key is replaced).
pub fn restore_sync_root_key(id: &str, values: &[SavedRegistryValue]) -> Result<(), String> {
    let base = format!(r"{SYNC_ROOT_MANAGER_REG_KEY}\{id}");
    let _ = hklm().remove_tree(&base);
    let write = || -> windows_registry::Result<()> {
        hklm().create(&base)?;
        for v in values {
            let path = if v.subkey.is_empty() {
                base.clone()
            } else {
                format!(r"{base}\{}", v.subkey)
            };
            hklm().create(&path)?.set_bytes(
                &v.name,
                windows_registry::Type::from(v.ty),
                &v.data,
            )?;
        }
        Ok(())
    };
    write().map_err(|e| {
        let _ = hklm().remove_tree(&base);
        e.to_string()
    })
}

/// Removes `SyncRootManager\<id>` (no error when it does not exist).
pub fn remove_sync_root_key(id: &str) -> Result<(), String> {
    let base = format!(r"{SYNC_ROOT_MANAGER_REG_KEY}\{id}");
    if hklm().open(&base).is_err() {
        return Ok(());
    }
    hklm().remove_tree(&base).map_err(|e| e.to_string())
}

/// The shell extension DLL's COM registration (`registerShellExtension`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellExtensionClasses {
    /// `CFAPI_SHELLEXT_APPID`: the surrogate both classes run in.
    pub app_id: String,
    /// `CFAPI_SHELLEXT_APPID_DISPLAY_NAME`.
    pub app_id_name: String,
    /// (display name, CLSID) of each class.
    pub classes: Vec<(String, String)>,
}

const APP_ID_REG_KEY: &str = r"Software\Classes\AppID\";
const CLS_ID_REG_KEY: &str = r"Software\Classes\CLSID\";

/// `registerShellExtension` (`vfs_cfapi.cpp:34-76`): the classes of the
/// DLL at `dll_path`, per user, run in a `DllSurrogate` (`dllhost.exe`)
/// with apartment threading.
pub fn register_shell_extension(reg: &ShellExtensionClasses, dll_path: &str) -> bool {
    let hkcu = windows_registry::CURRENT_USER;
    let write = || -> windows_registry::Result<()> {
        let app = hkcu.create(format!("{APP_ID_REG_KEY}{}", reg.app_id))?;
        app.set_string("", &reg.app_id_name)?;
        app.set_string("DllSurrogate", "")?;
        for (name, clsid) in &reg.classes {
            let class = hkcu.create(format!("{CLS_ID_REG_KEY}{clsid}"))?;
            class.set_string("AppID", &reg.app_id)?;
            class.set_string("", name)?;
            let server = hkcu.create(format!(r"{CLS_ID_REG_KEY}{clsid}\InprocServer32"))?;
            server.set_string("", dll_path)?;
            server.set_string("ThreadingModel", "Apartment")?;
        }
        Ok(())
    };
    match write() {
        Ok(()) => true,
        Err(e) => {
            log::warn!(target: LOG, "Register CfAPI shell extensions failed: {e}");
            false
        }
    }
}

/// `unregisterShellExtensions` (`vfs_cfapi.cpp:78-96`).
pub fn unregister_shell_extensions(reg: &ShellExtensionClasses) {
    let hkcu = windows_registry::CURRENT_USER;
    let _ = hkcu.remove_tree(format!("{APP_ID_REG_KEY}{}", reg.app_id));
    for (_, clsid) in &reg.classes {
        let _ = hkcu.remove_tree(format!("{CLS_ID_REG_KEY}{clsid}"));
    }
}

/// `unregisterSyncRootShellExtensions`: removes the `ThumbnailProvider`
/// and `CustomStateHandler` values of a sync root key.
pub fn unregister_sync_root_shell_extensions(
    provider_name: &str,
    folder_alias: &str,
    account_display_name: &str,
) {
    let Some(windows_sid) = retrieve_windows_sid().filter(|s| !s.is_empty()) else {
        log::warn!(target: LOG, "Failed to unregister SyncRoot Shell Extensions!");
        return;
    };
    let id = sync_root_id(
        provider_name,
        &windows_sid,
        account_display_name,
        folder_alias,
    );
    if let Ok(key) = hklm()
        .options()
        .read()
        .write()
        .open(format!(r"{SYNC_ROOT_MANAGER_REG_KEY}\{id}"))
    {
        let _ = key.remove_value("ThumbnailProvider");
        let _ = key.remove_value("CustomStateHandler");
    }
    log::info!(target: LOG, "Successfully unregistered SyncRoot Shell Extensions!");
}

/// `CfApiWrapper::isAnySyncRoot`: whether this provider has a sync root
/// key for this user and account.
pub fn is_any_sync_root(provider_name: &str, account_display_name: &str) -> bool {
    let Some(windows_sid) = retrieve_windows_sid().filter(|s| !s.is_empty()) else {
        log::warn!(target: LOG, "Could not retrieve Windows Sid.");
        return false;
    };
    !sync_root_ids_with_prefix(&format!(
        "{provider_name}!{windows_sid}!{account_display_name}!"
    ))
    .is_empty()
}

/// `CfApiWrapper::registerSyncRoot`: the registry keys (a failure there is
/// only logged, the virtual files work without them), then
/// `CfRegisterSyncRoot` with `CF_REGISTER_FLAG_UPDATE` and upstream's
/// policies: full hydration, partial population, in-sync state preserved
/// for the sync engine, no hard links. `path` is the native folder path
/// (upstream passes it with a trailing separator).
pub fn register_sync_root(path: &str, reg: &SyncRootRegistration) -> Result<(), String> {
    expose_placeholders();
    // even if we fail to register our sync root with shell, we can still
    // proceed with using the VFS
    if !create_sync_root_registry_keys(reg, path) {
        log::warn!(target: LOG, "Failed to create the registry key for path: {path}");
    }
    let p = wide(path);
    let name = wide(&reg.provider_name);
    let version = wide(&reg.provider_version);
    // SAFETY: plain data, all zeroes is valid (null pointers, zero GUID).
    let mut info: CF_SYNC_REGISTRATION = unsafe { std::mem::zeroed() };
    info.StructSize = std::mem::size_of::<CF_SYNC_REGISTRATION>() as u32;
    info.ProviderName = name.as_ptr();
    info.ProviderVersion = version.as_ptr();
    let policies = CF_SYNC_POLICIES {
        StructSize: std::mem::size_of::<CF_SYNC_POLICIES>() as u32,
        Hydration: CF_HYDRATION_POLICY {
            Primary: CF_HYDRATION_POLICY_FULL,
            Modifier: CF_HYDRATION_POLICY_MODIFIER_NONE,
        },
        Population: CF_POPULATION_POLICY {
            Primary: CF_POPULATION_POLICY_PARTIAL,
            Modifier: CF_POPULATION_POLICY_MODIFIER_NONE,
        },
        InSync: CF_INSYNC_POLICY_PRESERVE_INSYNC_FOR_SYNC_ENGINE,
        HardLink: CF_HARDLINK_POLICY_NONE,
        PlaceholderManagement: CF_PLACEHOLDER_MANAGEMENT_POLICY_DEFAULT,
    };
    // SAFETY: `p`, `name` and `version` outlive the call; `info` and
    // `policies` are initialized with their sizes.
    let result =
        unsafe { CfRegisterSyncRoot(p.as_ptr(), &info, &policies, CF_REGISTER_FLAG_UPDATE) };
    if result != 0 {
        return Err(hresult_message(result));
    }
    Ok(())
}

/// The provider name and version a sync root is registered with
/// (`CfGetSyncRootInfoByPath`, `CF_SYNC_ROOT_INFO_PROVIDER`); `path` is any
/// path inside the root. Not in upstream: the takeover checks with it which
/// provider owns a folder (docs/vfs-plan.md D5).
pub fn sync_root_provider(path: &str) -> Result<(String, String), String> {
    let p = wide(path);
    let mut info = CF_SYNC_ROOT_PROVIDER_INFO::default();
    let mut returned = 0u32;
    // SAFETY: `p` is NUL-terminated; `info` is a writable buffer of the
    // size passed, and `returned` a valid out pointer.
    let result = unsafe {
        CfGetSyncRootInfoByPath(
            p.as_ptr(),
            CF_SYNC_ROOT_INFO_PROVIDER,
            (&raw mut info).cast(),
            std::mem::size_of::<CF_SYNC_ROOT_PROVIDER_INFO>() as u32,
            &mut returned,
        )
    };
    if result != 0 {
        return Err(hresult_message(result));
    }
    let text = |w: &[u16]| {
        let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
        String::from_utf16_lossy(&w[..end])
    };
    Ok((text(&info.ProviderName), text(&info.ProviderVersion)))
}

/// `CfApiWrapper::unregisterSyncRoot`: the registry key, then
/// `CfUnregisterSyncRoot`.
pub fn unregister_sync_root(
    path: &str,
    provider_name: &str,
    account_display_name: &str,
) -> Result<(), String> {
    if !delete_sync_root_registry_key(path, provider_name, account_display_name) {
        log::warn!(target: LOG, "Failed to delete the registry key for path: {path}");
    }
    let p = wide(path);
    // SAFETY: `p` is NUL-terminated.
    let result = unsafe { CfUnregisterSyncRoot(p.as_ptr()) };
    if result != 0 {
        return Err(hresult_message(result));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Connection and callbacks

/// `OCC::VirtualItemCreationStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VirtualItemCreationStatus {
    #[default]
    Unknown,
    Success,
    Error,
}

/// One entry of a `FETCH_PLACEHOLDERS` answer (`OCC::PlaceholderCreateInfo`):
/// what the placeholder needs, the creation status filled in by the
/// transfer, and the provider's own data for
/// [`CfCallbacks::finalize_new_placeholders`].
#[derive(Clone, Debug)]
pub struct NewPlaceholder<T> {
    /// `name`: the entry name in the listed directory.
    pub name: String,
    /// `parsedProperties.fileId`
    pub file_id: Vec<u8>,
    /// `parsedProperties.size`
    pub size: i64,
    /// `parsedProperties.modtime`
    pub modtime: i64,
    /// `parsedProperties.isDirectory`
    pub is_directory: bool,
    /// `creationStatus`
    pub creation_status: VirtualItemCreationStatus,
    /// The rest of the entry (upstream's `fullPath`, `parsedProperties`).
    pub data: T,
}

/// What the hydration of one `FETCH_DATA` request sends to the callback
/// thread (upstream's data socket, cancellation socket and
/// `hydrationRequestFinished`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HydrationEvent {
    /// Bytes of the file, in order. An empty chunk is an error.
    Data(Vec<u8>),
    /// The request was cancelled: no more data is transferred.
    Cancelled,
    /// The download is over (success or not: the result comes from
    /// [`CfCallbacks::finalize_hydration`]). Dropping the sender counts
    /// the same.
    Finished,
}

/// The provider side of the callbacks (upstream's `VfsCfApi` slots and
/// `Account::listRemoteFolder`). Each method is called on the OS
/// thread-pool thread of the callback and may block; the implementation
/// does the work elsewhere (the engine thread) and waits for it. It must
/// never be called back from the thread it blocks on.
pub trait CfCallbacks: Send + Sync + 'static {
    /// The provider's data for each new placeholder.
    type Entry: Send;

    /// `VfsCfApi::requestHydration` and its answer
    /// (`hydrationRequestReady` / `hydrationRequestFailed`): start the
    /// hydration of `path` (a `/`-separated absolute path) and return the
    /// receiver of its events, or `None` when it cannot start.
    fn request_hydration(&self, request_id: &str, path: &str) -> Option<Receiver<HydrationEvent>>;

    /// `VfsCfApi::cancelHydration` (`CANCEL_FETCH_DATA`).
    fn cancel_hydration(&self, request_id: &str, path: &str);

    /// `VfsCfApi::finalizeHydrationJob` (blocking): whether the hydration
    /// succeeded (`HydrationJob::Success`).
    fn finalize_hydration(&self, request_id: &str) -> bool;

    /// `params().filesystemPath` and `params().remotePath`: the local root
    /// (`/`-separated) and the remote root (leading `/`).
    fn root_paths(&self) -> (String, String);

    /// `Account::listRemoteFolder` (blocking): the entries of
    /// `server_path` that are not in the journal yet.
    fn list_remote_folder(
        &self,
        remote_sync_root_path: &str,
        server_path: &str,
    ) -> Vec<NewPlaceholder<Self::Entry>>;

    /// `VfsCfApi::finalizeNewPlaceholders` (blocking): the journal rows of
    /// the created placeholders and of the populated directory
    /// (`relative_local_path`). False on failure.
    fn finalize_new_placeholders(
        &self,
        entries: &[NewPlaceholder<Self::Entry>],
        relative_local_path: &str,
    ) -> bool;
}

/// The callback context: the provider while connected, `None` after the
/// disconnection, so a late callback answers with an error instead of
/// reaching a dropped provider. It is leaked on purpose (one small
/// allocation per connection), because Windows may still hold the pointer.
struct Context<C> {
    callbacks: Mutex<Option<Arc<C>>>,
}

/// A connected sync root (`CfConnectSyncRoot`); disconnects on drop.
pub struct Connection<C: CfCallbacks> {
    key: CF_CONNECTION_KEY,
    context: &'static Context<C>,
    connected: bool,
}

impl<C: CfCallbacks> std::fmt::Debug for Connection<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("key", &self.key)
            .field("connected", &self.connected)
            .finish_non_exhaustive()
    }
}

impl<C: CfCallbacks> Connection<C> {
    /// `CfApiWrapper::disconnectSyncRoot`.
    pub fn disconnect(mut self) -> Result<(), String> {
        self.disconnect_impl()
    }

    fn disconnect_impl(&mut self) -> Result<(), String> {
        if !self.connected {
            return Ok(());
        }
        self.connected = false;
        // SAFETY: the key came from a successful `CfConnectSyncRoot` and
        // is disconnected once.
        let result = unsafe { CfDisconnectSyncRoot(self.key) };
        if let Ok(mut c) = self.context.callbacks.lock() {
            *c = None;
        }
        if result != 0 {
            let message = hresult_message(result);
            log::warn!(target: LOG, "Disconnecting sync root failed {message}");
            return Err(message);
        }
        Ok(())
    }
}

impl<C: CfCallbacks> Drop for Connection<C> {
    fn drop(&mut self) {
        let _ = self.disconnect_impl();
    }
}

/// `CfApiWrapper::connectSyncRoot`: connects `path` with upstream's
/// callback table and flags (`REQUIRE_PROCESS_INFO | REQUIRE_FULL_FILE_PATH
/// | BLOCK_SELF_IMPLICIT_HYDRATION`).
pub fn connect_sync_root<C: CfCallbacks>(
    path: &str,
    callbacks: Arc<C>,
) -> Result<Connection<C>, String> {
    let context: &'static Context<C> = Box::leak(Box::new(Context {
        callbacks: Mutex::new(Some(callbacks)),
    }));
    let table = [
        CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_FETCH_DATA,
            Callback: Some(fetch_data_callback::<C>),
        },
        CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_CANCEL_FETCH_DATA,
            Callback: Some(cancel_fetch_data_callback::<C>),
        },
        CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_NOTIFY_FILE_OPEN_COMPLETION,
            Callback: Some(log_only_callback::<0>),
        },
        CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_NOTIFY_FILE_CLOSE_COMPLETION,
            Callback: Some(log_only_callback::<1>),
        },
        CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_VALIDATE_DATA,
            Callback: Some(log_only_callback::<2>),
        },
        CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_FETCH_PLACEHOLDERS,
            Callback: Some(fetch_placeholders_callback::<C>),
        },
        CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_CANCEL_FETCH_PLACEHOLDERS,
            Callback: Some(log_only_callback::<3>),
        },
        // CF_CALLBACK_REGISTRATION_END
        CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_NONE,
            Callback: None,
        },
    ];
    let p = wide(path);
    let mut key: CF_CONNECTION_KEY = 0;
    // SAFETY: `p` and `table` outlive the call (Windows copies the table);
    // the context is leaked, so it outlives every callback; `key` outlives
    // the call.
    let result = unsafe {
        CfConnectSyncRoot(
            p.as_ptr(),
            table.as_ptr(),
            std::ptr::from_ref(context).cast(),
            CF_CONNECT_FLAG_REQUIRE_PROCESS_INFO
                | CF_CONNECT_FLAG_REQUIRE_FULL_FILE_PATH
                | CF_CONNECT_FLAG_BLOCK_SELF_IMPLICIT_HYDRATION,
            &mut key,
        )
    };
    if result != 0 {
        if let Ok(mut c) = context.callbacks.lock() {
            *c = None;
        }
        return Err(hresult_message(result));
    }
    Ok(Connection {
        key,
        context,
        connected: true,
    })
}

/// `QString::number(transferKey.QuadPart, 16)`.
fn request_id_of(transfer_key: i64) -> String {
    if transfer_key < 0 {
        format!("-{:x}", transfer_key.unsigned_abs())
    } else {
        format!("{transfer_key:x}")
    }
}

/// The fields of `CF_CALLBACK_INFO` the callbacks read, copied out.
struct CallbackInfo {
    connection_key: CF_CONNECTION_KEY,
    transfer_key: i64,
    file_size: i64,
    path: String,
    request_id: String,
    process_id: Option<u32>,
    application_id: String,
}

/// Reads a `CF_CALLBACK_INFO`.
///
/// # Safety
///
/// `info` must point to a valid `CF_CALLBACK_INFO`, as Windows passes it
/// to a callback.
unsafe fn read_callback_info(info: *const CF_CALLBACK_INFO) -> CallbackInfo {
    // SAFETY: guaranteed by the caller.
    let info = unsafe { &*info };
    // SAFETY: the volume and the normalized path are NUL-terminated
    // strings of the callback info (`REQUIRE_FULL_FILE_PATH`).
    let path = unsafe { from_wide_ptr(info.VolumeDosName) + &from_wide_ptr(info.NormalizedPath) };
    let (process_id, application_id) = if info.ProcessInfo.is_null() {
        (None, String::new())
    } else {
        // SAFETY: non-null process info of the callback info.
        let p = unsafe { &*info.ProcessInfo };
        // SAFETY: `ApplicationId` is null or a NUL-terminated string.
        (Some(p.ProcessId), unsafe { from_wide_ptr(p.ApplicationId) })
    };
    CallbackInfo {
        connection_key: info.ConnectionKey,
        transfer_key: info.TransferKey,
        file_size: info.FileSize,
        path: from_native(&path),
        request_id: request_id_of(info.TransferKey),
        process_id,
        application_id,
    }
}

/// The provider of a callback, `None` once disconnected.
///
/// # Safety
///
/// `info` must point to a valid `CF_CALLBACK_INFO` of a connection made by
/// [`connect_sync_root::<C>`].
unsafe fn callbacks_of<C: CfCallbacks>(info: *const CF_CALLBACK_INFO) -> Option<Arc<C>> {
    // SAFETY: guaranteed by the caller: the context is the leaked
    // `Context<C>` given to `CfConnectSyncRoot`.
    let context = unsafe { &*(*info).CallbackContext.cast::<Context<C>>() };
    context.callbacks.lock().ok()?.clone()
}

/// `cfApiSendTransferInfo`: `CfExecute(TRANSFER_DATA)`, then the provider
/// progress unless the transfer is complete.
fn send_transfer_info(
    connection_key: CF_CONNECTION_KEY,
    transfer_key: i64,
    status: NTSTATUS,
    buffer: Option<&[u8]>,
    offset: i64,
    current_block_length: i64,
    total_length: i64,
) {
    // SAFETY: plain data, all zeroes is valid (null pointers).
    let mut op_info: CF_OPERATION_INFO = unsafe { std::mem::zeroed() };
    op_info.StructSize = std::mem::size_of::<CF_OPERATION_INFO>() as u32;
    op_info.Type = CF_OPERATION_TYPE_TRANSFER_DATA;
    op_info.ConnectionKey = connection_key;
    op_info.TransferKey = transfer_key;
    // SAFETY: plain data, all zeroes is valid (null pointers).
    let mut op_params: CF_OPERATION_PARAMETERS = unsafe { std::mem::zeroed() };
    // CF_SIZE_OF_OP_PARAM(TransferData)
    op_params.ParamSize = (std::mem::offset_of!(CF_OPERATION_PARAMETERS, Anonymous)
        + std::mem::size_of::<CF_OPERATION_PARAMETERS_0_0>()) as u32;
    op_params.Anonymous.TransferData = CF_OPERATION_PARAMETERS_0_0 {
        Flags: CF_OPERATION_TRANSFER_DATA_FLAG_NONE,
        CompletionStatus: status,
        Buffer: buffer.map_or(std::ptr::null(), |b| b.as_ptr().cast()),
        Offset: offset,
        Length: current_block_length,
    };
    // SAFETY: both structures are initialized; the buffer (if any) holds
    // `current_block_length` bytes and outlives the call.
    let result = unsafe { CfExecute(&op_info, &mut op_params) };
    if result != 0 {
        log::error!(target: LOG, "Couldn't send transfer info {} : {result} {}", request_id_of(transfer_key), hresult_message(result));
    }
    let is_download_finished = offset + current_block_length == total_length;
    if is_download_finished {
        return;
    }
    // refresh Windows Copy Dialog progress
    // SAFETY: plain call with the keys of the running callback.
    let result =
        unsafe { CfReportProviderProgress(connection_key, transfer_key, total_length, offset) };
    if result != 0 {
        log::error!(target: LOG, "Couldn't report provider progress {} : {result} {}", request_id_of(transfer_key), hresult_message(result));
    }
}

/// The 4096-byte alignment of `cfApiFetchDataCallback`: CFAPI expects
/// blocks of a multiple of the block size, only the last one may be
/// shorter. Feed it the received chunks; it returns what to send now.
#[derive(Debug, Default)]
pub struct BlockAligner {
    protruding: Vec<u8>,
    offset: i64,
}

/// `cfapiBlockSize`.
pub const CFAPI_BLOCK_SIZE: usize = 4096;

impl BlockAligner {
    /// `alignAndSendData`: the aligned block to send at
    /// [`BlockAligner::offset`] (before the call), if any.
    pub fn push(&mut self, received: &[u8]) -> Option<(i64, Vec<u8>)> {
        let mut data = std::mem::take(&mut self.protruding);
        data.extend_from_slice(received);
        if data.len() < CFAPI_BLOCK_SIZE {
            self.protruding = data;
            return None;
        }
        let protruding_size = data.len() % CFAPI_BLOCK_SIZE;
        self.protruding = data.split_off(data.len() - protruding_size);
        let offset = self.offset;
        self.offset += data.len() as i64;
        Some((offset, data))
    }

    /// The remaining bytes after the last chunk, and their offset.
    pub fn finish(&mut self) -> Option<(i64, Vec<u8>)> {
        if self.protruding.is_empty() {
            return None;
        }
        let data = std::mem::take(&mut self.protruding);
        let offset = self.offset;
        self.offset += data.len() as i64;
        Some((offset, data))
    }

    /// Drops the protruding bytes (after an error).
    pub fn clear(&mut self) {
        self.protruding.clear();
    }
}

/// `cfApiFetchDataCallback`.
unsafe extern "system" fn fetch_data_callback<C: CfCallbacks>(
    info_ptr: *const CF_CALLBACK_INFO,
    params: *const CF_CALLBACK_PARAMETERS,
) {
    // SAFETY: Windows passes a valid callback info.
    let info = unsafe { read_callback_info(info_ptr) };
    // SAFETY: Windows passes valid parameters; for FETCH_DATA the
    // `FetchData` member is the active one.
    let fetch = unsafe { (*params).Anonymous.FetchData };
    log::debug!(target: LOG, "Fetch data callback called. File size: {}", info.file_size);
    log::info!(target: LOG, "Desktop client process id: {}", std::process::id());
    let send_transfer_error = || {
        send_transfer_info(
            info.connection_key,
            info.transfer_key,
            STATUS_UNSUCCESSFUL,
            None,
            fetch.RequiredFileOffset,
            fetch.RequiredLength,
            info.file_size,
        );
    };
    let send_data = |data: &[u8], offset: i64| {
        send_transfer_info(
            info.connection_key,
            info.transfer_key,
            STATUS_SUCCESS,
            Some(data),
            offset,
            data.len() as i64,
            info.file_size,
        );
    };
    let (path, request_id) = (&info.path, &info.request_id);
    let Some(process_id) = info.process_id else {
        log::error!(target: LOG, "Callback parameters did not contain required process info required for the implicit hydration check, aborting {path} {request_id}");
        send_transfer_error();
        return;
    };
    log::info!(target: LOG, "Fetch data requested by process id: {process_id}");
    log::info!(target: LOG, "Fetch data requested by application id: {}", info.application_id);
    if process_id == std::process::id() {
        log::error!(target: LOG, "implicit hydration triggered by the client itself. Will lead to a deadlock. Cancel {path} {request_id}");
        send_transfer_error();
        return;
    }
    // SAFETY: the callback info of a connection made for `C`.
    let Some(callbacks) = (unsafe { callbacks_of::<C>(info_ptr) }) else {
        log::error!(target: LOG, "Failed to trigger hydration for {path} {request_id}");
        send_transfer_error();
        return;
    };
    log::debug!(target: LOG, "Request hydration for {path} {request_id}");
    let Some(events) = callbacks.request_hydration(request_id, path) else {
        log::warn!(target: LOG, "Hydration request failed for {path} {request_id}");
        log::error!(target: LOG, "Failed to trigger hydration for {path} {request_id}");
        send_transfer_error();
        return;
    };
    log::info!(target: LOG, "VFS replied for hydration of {path} {request_id} status was: true");

    let mut cancelled = false;
    let mut aligner = BlockAligner::default();
    while let Ok(event) = events.recv() {
        match event {
            HydrationEvent::Cancelled => {
                cancelled = true;
                log::error!(target: LOG, "Hydration canceled for  {path} {request_id}");
            }
            HydrationEvent::Data(_) if cancelled => {
                log::debug!(target: LOG, "Don't transfer data because request {request_id} was cancelled");
            }
            HydrationEvent::Data(data) if data.is_empty() => {
                log::warn!(target: LOG, "Unexpected empty data received {request_id}");
                send_transfer_error();
                aligner.clear();
                break;
            }
            HydrationEvent::Data(data) => {
                if let Some((offset, block)) = aligner.push(&data) {
                    send_data(&block, offset);
                }
            }
            HydrationEvent::Finished => {
                log::debug!(target: LOG, "Hydration finished for request {request_id}");
                break;
            }
        }
    }
    if !cancelled && let Some((offset, rest)) = aligner.finish() {
        log::debug!(target: LOG, "Send remaining protruding data. Size: {}", rest.len());
        send_data(&rest, offset);
    }
    if !callbacks.finalize_hydration(request_id) {
        send_transfer_error();
    }
}

/// `cfApiCancelFetchData`.
unsafe extern "system" fn cancel_fetch_data_callback<C: CfCallbacks>(
    info_ptr: *const CF_CALLBACK_INFO,
    _params: *const CF_CALLBACK_PARAMETERS,
) {
    // SAFETY: Windows passes a valid callback info.
    let info = unsafe { read_callback_info(info_ptr) };
    log::info!(target: LOG, "Cancel fetch data of {}", info.path);
    log::info!(target: LOG, "Desktop client process id: {}", std::process::id());
    if let Some(pid) = info.process_id {
        log::info!(target: LOG, "Cancel fetch data requested by process id: {pid}");
        log::info!(target: LOG, "Cancel fetch data requested by application id: {}", info.application_id);
    }
    // SAFETY: the callback info of a connection made for `C`.
    match unsafe { callbacks_of::<C>(info_ptr) } {
        Some(callbacks) => callbacks.cancel_hydration(&info.request_id, &info.path),
        None => {
            log::error!(target: LOG, "Failed to cancel hydration for {} {}", info.path, info.request_id)
        }
    }
}

/// `cfApiNotifyFileOpenCompletion`, `cfApiNotifyFileCloseCompletion`,
/// `cfApiValidateData` and `cfApiCancelFetchPlaceHolders`: they only log.
unsafe extern "system" fn log_only_callback<const KIND: u8>(
    info_ptr: *const CF_CALLBACK_INFO,
    _params: *const CF_CALLBACK_PARAMETERS,
) {
    // SAFETY: Windows passes a valid callback info.
    let info = unsafe { read_callback_info(info_ptr) };
    let (what, by) = match KIND {
        0 => ("Open file completion:", "Open file completed by"),
        1 => ("Close file completion:", "Close file completion by"),
        2 => ("Validate data:", "Validate data requested by"),
        _ => (
            "Cancel fetch placeholder:",
            "Cancel fetch placeholder requested by",
        ),
    };
    log::debug!(target: LOG, "{what} {} {}", info.path, info.request_id);
    log::info!(target: LOG, "Desktop client process id: {}", std::process::id());
    if let Some(pid) = info.process_id {
        log::info!(target: LOG, "{by} process id: {pid}");
        log::info!(target: LOG, "{by} application id: {}", info.application_id);
    }
}

/// `cfApiSendPlaceholdersTransferInfo`: `CfExecute(TRANSFER_PLACEHOLDERS)`
/// with `DISABLE_ON_DEMAND_POPULATION`, every entry in sync, then each
/// entry's creation status.
fn send_placeholders_transfer_info<T>(
    connection_key: CF_CONNECTION_KEY,
    transfer_key: i64,
    status: NTSTATUS,
    new_entries: &mut [NewPlaceholder<T>],
) {
    let names: Vec<Vec<u16>> = new_entries.iter().map(|e| wide(&e.name)).collect();
    let identities: Vec<Vec<u8>> = new_entries
        .iter()
        .map(|e| {
            // Upstream passes the raw bytes of the file id with the length
            // of its UTF-16 form, `(length + 1) * sizeof(wchar_t)`, so it
            // reads past the id; here the id is padded with zeroes.
            let mut identity = e.file_id.clone();
            identity.resize((e.file_id.len() + 1) * 2, 0);
            identity
        })
        .collect();
    let mut placeholders: Vec<CF_PLACEHOLDER_CREATE_INFO> = new_entries
        .iter()
        .zip(names.iter().zip(&identities))
        .map(|(e, (name, identity))| {
            log::info!(target: LOG, "{} fileId: {} fileSize: {} fileMtime: {} fileResourceType: {}",
                e.name, String::from_utf8_lossy(&e.file_id), e.size, e.modtime,
                if e.is_directory { "folder" } else { "file" });
            let mut metadata = fs_metadata(e.modtime, e.size, FILE_ATTRIBUTE_NORMAL);
            if e.is_directory {
                metadata.BasicInfo.FileAttributes = FILE_ATTRIBUTE_DIRECTORY;
                metadata.FileSize = 0;
            }
            CF_PLACEHOLDER_CREATE_INFO {
                RelativeFileName: name.as_ptr(),
                FsMetadata: metadata,
                FileIdentity: identity.as_ptr().cast(),
                FileIdentityLength: identity.len() as u32,
                Flags: CF_PLACEHOLDER_CREATE_FLAG_MARK_IN_SYNC,
                Result: 0,
                CreateUsn: 0,
            }
        })
        .collect();
    // SAFETY: plain data, all zeroes is valid (null pointers).
    let mut op_info: CF_OPERATION_INFO = unsafe { std::mem::zeroed() };
    op_info.StructSize = std::mem::size_of::<CF_OPERATION_INFO>() as u32;
    op_info.Type = CF_OPERATION_TYPE_TRANSFER_PLACEHOLDERS;
    op_info.ConnectionKey = connection_key;
    op_info.TransferKey = transfer_key;
    // SAFETY: plain data, all zeroes is valid (null pointers).
    let mut op_params: CF_OPERATION_PARAMETERS = unsafe { std::mem::zeroed() };
    // CF_SIZE_OF_OP_PARAM(TransferPlaceholders)
    op_params.ParamSize = (std::mem::offset_of!(CF_OPERATION_PARAMETERS, Anonymous)
        + std::mem::size_of::<CF_OPERATION_PARAMETERS_0_4>()) as u32;
    let count = placeholders.len();
    op_params.Anonymous.TransferPlaceholders = CF_OPERATION_PARAMETERS_0_4 {
        Flags: CF_OPERATION_TRANSFER_PLACEHOLDERS_FLAG_DISABLE_ON_DEMAND_POPULATION,
        CompletionStatus: status,
        PlaceholderTotalCount: count as i64,
        PlaceholderArray: if count == 0 {
            std::ptr::null_mut()
        } else {
            placeholders.as_mut_ptr()
        },
        PlaceholderCount: count as u32,
        EntriesProcessed: count as u32,
    };
    // SAFETY: both structures are initialized; the placeholder array, the
    // names and the identities outlive the call, which writes back each
    // entry's `Result`.
    let result = unsafe { CfExecute(&op_info, &mut op_params) };
    if result != 0 {
        log::error!(target: LOG, "Couldn't send transfer info, consider placeholders to be invalid transferKey={} cfExecuteresult={result} errorMessage={}",
            request_id_of(transfer_key), hresult_message(result));
        for entry in new_entries.iter_mut() {
            entry.creation_status = VirtualItemCreationStatus::Error;
        }
        return;
    }
    for (entry, placeholder) in new_entries.iter_mut().zip(&placeholders) {
        entry.creation_status = if placeholder.Result == 0 {
            VirtualItemCreationStatus::Success
        } else {
            VirtualItemCreationStatus::Error
        };
    }
    // SAFETY: the union member written above.
    let processed = unsafe { op_params.Anonymous.TransferPlaceholders.EntriesProcessed };
    log::info!(target: LOG, "number of processes entries: {processed}");
}

/// `QFileInfo::canonicalFilePath` in the `/` form; empty when the path
/// does not exist.
fn canonical_path(path: &str) -> String {
    std::fs::canonicalize(long_win_path(path))
        .map(|p| from_long_win_path(&p.to_string_lossy()))
        .unwrap_or_default()
}

/// `cfApiFetchPlaceHolders`: folders on demand.
unsafe extern "system" fn fetch_placeholders_callback<C: CfCallbacks>(
    info_ptr: *const CF_CALLBACK_INFO,
    _params: *const CF_CALLBACK_PARAMETERS,
) {
    // SAFETY: Windows passes a valid callback info.
    let info = unsafe { read_callback_info(info_ptr) };
    let (path, request_id) = (&info.path, &info.request_id);
    log::debug!(target: LOG, "Fetch placeholders callback called. File size: {}", info.file_size);
    log::debug!(target: LOG, "Desktop client proccess id: {}", std::process::id());
    log::debug!(target: LOG, "Fetch placeholders requested for path {path}");
    let send_transfer_error = || {
        send_placeholders_transfer_info::<()>(
            info.connection_key,
            info.transfer_key,
            STATUS_UNSUCCESSFUL,
            &mut [],
        );
    };
    // Upstream reads the process id without a null check; the connection
    // requires the process info, so a missing one is treated like our own.
    let process_id = info.process_id.unwrap_or_else(std::process::id);
    log::debug!(target: LOG, "Fetch placeholders requested by proccess id: {process_id}");
    log::debug!(target: LOG, "Fetch placeholders requested by application id: {}", info.application_id);
    if process_id == std::process::id() {
        log::error!(target: LOG, "implicit hydration triggered by the client itself. Will lead to a deadlock. Cancel {path} {request_id}");
        send_transfer_error();
        return;
    }
    // SAFETY: the callback info of a connection made for `C`.
    let Some(callbacks) = (unsafe { callbacks_of::<C>(info_ptr) }) else {
        send_transfer_error();
        return;
    };
    let (filesystem_path, remote_sync_root_path) = callbacks.root_paths();
    let path_string = canonical_path(path);
    let root_path = canonical_path(&filesystem_path);
    if !path_string.starts_with(&root_path) {
        log::error!(target: LOG, "wrong path {path_string} {root_path}");
        send_transfer_error();
        return;
    }
    // with leading slash
    let relative_local_path = path_string
        .get(root_path.len() + 1..)
        .unwrap_or_default()
        .to_owned();
    let server_path: String = format!("{remote_sync_root_path}{relative_local_path}")
        .chars()
        .skip(1)
        .collect();
    log::debug!(target: LOG, "fetch placeholder: {path} {server_path} {relative_local_path} {request_id}");
    let mut new_entries = callbacks.list_remote_folder(&remote_sync_root_path, &server_path);
    log::info!(target: LOG, "ls prop finished {path} {server_path} discovered new entries: {}", new_entries.len());
    send_placeholders_transfer_info(
        info.connection_key,
        info.transfer_key,
        STATUS_SUCCESS,
        &mut new_entries,
    );
    let ok = callbacks.finalize_new_placeholders(&new_entries, &relative_local_path);
    log::info!(target: LOG, "call for finalizeNewPlaceholders was done");
    if !ok {
        send_transfer_error();
    }
}

#[cfg(test)]
mod tests;
