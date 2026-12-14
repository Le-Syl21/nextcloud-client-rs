// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The cfapi shell extensions (`src/libsync/vfs/cfapi/shellext/`, v35.0.5):
//! `nc_shellext.dll`, a COM server Explorer runs in a surrogate process
//! for the sync roots that name its classes, with a custom state provider
//! (the locked and shared icons of the "Status" column) and a thumbnail
//! provider (the server's previews of files that are not on the disk). Both
//! ask the engine over [`protocol`].

pub mod context_menu;
pub mod protocol;

#[cfg(windows)]
mod com;

/// `CFAPI_SHELLEXT_CUSTOM_STATE_HANDLER_CLASS_ID`, ours (the official
/// client's classes stay its own).
pub const CUSTOM_STATE_HANDLER_CLSID: &str = "{A49F0300-F7B6-4334-B2A0-8E0D9B8E4775}";
/// `CFAPI_SHELLEXT_THUMBNAIL_HANDLER_CLASS_ID`, ours.
pub const THUMBNAIL_HANDLER_CLSID: &str = "{38032A4A-6E18-4D97-8FDF-93306A0A14FA}";
/// `CFAPI_SHELLEXT_APPID`: the surrogate (`DllSurrogate`) both classes run
/// in.
pub const APPID: &str = "{A795B619-0391-4856-9DC4-71033EF7B68C}";
/// The DLL's file name, next to the executables.
pub const DLL_NAME: &str = "nc_shellext.dll";
/// The application part of the server name.
pub const APPLICATION: &str = "nc-client";
