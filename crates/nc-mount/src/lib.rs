// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! `ncsync mount`: a remote Nextcloud folder shown as a local filesystem,
//! without syncing it (not part of the upstream client; see
//! `docs/mount-plan.md`).
//!
//! [`fs::MountFs`] is the platform-neutral filesystem; each platform has a
//! thin backend that turns its requests into calls of it: FUSE on Linux
//! and macOS (NFS there, [`fuse`]), WinFsp on Windows (`win`).

pub mod cache;
pub mod chunked;
#[cfg(target_os = "macos")]
mod finder;
pub mod fs;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod fuse;
pub mod inode;
pub mod pending;
pub mod remote;
#[cfg(windows)]
pub mod win;
pub mod winname;

use std::path::Path;
use std::sync::Arc;

use nc_dav::{Account, AccountPushEvent, HttpClientOptions, PushNotificationsEvent};

pub use fs::{FsError, MountFs, MountOptions};
pub use remote::{DavRemote, Remote};

const LOG: &str = "nc_mount";

/// The runtime a mount runs on (the backends answer requests as its tasks).
pub fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("nc-mount")
        .build()
}

/// Invalidates the folder listings of `fs` whenever the server's
/// `notify_push` says files changed. Must run inside the runtime.
pub fn follow_push_notifications(
    account: &Arc<Account>,
    http: HttpClientOptions,
    fs: &Arc<MountFs>,
) {
    let mut rx = account.subscribe_push_notifications_events();
    account.enable_push_notifications(http);
    let fs = Arc::downgrade(fs);
    tokio::spawn(async move {
        loop {
            let event = rx.recv().await;
            let Some(fs) = fs.upgrade() else {
                return;
            };
            match event {
                Ok(AccountPushEvent::PushNotification(
                    PushNotificationsEvent::FilesChanged { .. }
                    | PushNotificationsEvent::FileIdsChanged { .. },
                )) => {
                    log::debug!(target: LOG, "Files changed on the server");
                    fs.server_changed();
                }
                Ok(AccountPushEvent::PushNotificationsReady { .. }) => {
                    log::info!(target: LOG, "Push notifications ready: changes on the server show at once");
                    fs.server_changed();
                }
                Ok(AccountPushEvent::PushNotificationsDisabled { .. }) => {
                    log::info!(
                        target: LOG,
                        "No push notifications: changes on the server show after {:?}",
                        fs.options().dir_cache_ttl
                    );
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => fs.invalidate_all(),
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    });
}

/// Mounts the account's files on `mountpoint` and serves them until the
/// mount point is unmounted, or until Ctrl-C / SIGTERM.
pub fn run(
    rt: &tokio::runtime::Runtime,
    account: Arc<Account>,
    http: HttpClientOptions,
    mountpoint: &Path,
    opts: MountOptions,
    allow_other: bool,
) -> Result<(), String> {
    let remote: Arc<dyn Remote> = Arc::new(DavRemote::new(account.clone()));
    let fs = rt.block_on(MountFs::new(remote, opts))?;
    rt.block_on(async { follow_push_notifications(&account, http, &fs) });
    // Edits an earlier mount could not upload: sent while this one serves.
    let resend = fs.clone();
    rt.spawn(async move {
        resend.resend_pending().await;
    });
    serve(rt, fs, mountpoint, allow_other)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn serve(
    rt: &tokio::runtime::Runtime,
    fs: Arc<MountFs>,
    mountpoint: &Path,
    allow_other: bool,
) -> Result<(), String> {
    fuse::serve(rt, fs, mountpoint, allow_other)
}

#[cfg(windows)]
fn serve(
    rt: &tokio::runtime::Runtime,
    fs: Arc<MountFs>,
    mountpoint: &Path,
    _allow_other: bool,
) -> Result<(), String> {
    win::serve(rt, fs, mountpoint)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn serve(
    _rt: &tokio::runtime::Runtime,
    _fs: Arc<MountFs>,
    _mountpoint: &Path,
    _allow_other: bool,
) -> Result<(), String> {
    Err("ncsync mount is not available on this platform yet".to_owned())
}
