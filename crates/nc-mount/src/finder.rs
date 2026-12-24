// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Tells Finder which folders changed on the server.
//!
//! Finder lists a folder of a network volume when it opens it, then only
//! when it is told that something changed: a file added on the server stays
//! out of an open window (seen for 4 minutes on macOS 27.3). So, when the
//! server announces a change, the folders listed last are listed again, and
//! Finder is told of those that differ. Not of what is done through the mount:
//! Finder knows, and listing again would end the edition of a new folder's
//! name.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::fs::{FsError, MountFs};

const LOG: &str = "nc_mount::finder";
/// The folders listed again after a change on the server.
const MAX_FOLDERS: usize = 32;
/// Several files often change at once.
const SETTLE: Duration = Duration::from_millis(100);
/// Finder is told by another process, which takes a tenth of a second.
const TIMEOUT: Duration = Duration::from_secs(10);
/// After a permission request left without an answer.
const ASK_AGAIN: Duration = Duration::from_secs(300);

pub(crate) struct Finder {
    fs: Arc<MountFs>,
    /// The folders macOS listed last, the latest at the end, and what they
    /// showed then ([`MountFs::listing_marks`]).
    folders: Mutex<Vec<(u64, BTreeMap<String, u64>)>>,
}

impl Finder {
    pub(crate) fn new(fs: Arc<MountFs>) -> Arc<Self> {
        Arc::new(Self {
            fs,
            folders: Mutex::new(Vec::new()),
        })
    }

    /// macOS listed `dir`.
    pub(crate) fn listed(&self, dir: u64) {
        let shown = self.fs.listing_marks(dir).unwrap_or_default();
        let mut folders = self.folders.lock().expect("folders");
        folders.retain(|(d, _)| *d != dir);
        folders.push((dir, shown));
        if folders.len() > MAX_FOLDERS {
            folders.remove(0);
        }
    }

    /// `name` of `dir` was created, changed or removed through the mount.
    pub(crate) fn changed_here(&self, dir: u64, name: &str) {
        let name = &*self.fs.listed_name(dir, name);
        let mark = self.fs.mark_of(dir, name);
        let mut folders = self.folders.lock().expect("folders");
        if let Some((_, shown)) = folders.iter_mut().find(|(d, _)| *d == dir) {
            match mark {
                Some(m) => shown.insert(name.to_owned(), m),
                None => shown.remove(name),
            };
        }
    }

    /// The same for what `ino` is now.
    pub(crate) fn done_here(&self, ino: u64) {
        if let Some((dir, name)) = self.fs.place(ino) {
            self.changed_here(dir, &name);
        }
    }

    /// Runs as long as the mount.
    pub(crate) async fn run(self: Arc<Self>, mountpoint: PathBuf) {
        let mut not_before: Option<Instant> = None;
        loop {
            self.fs.next_server_change().await;
            tokio::time::sleep(SETTLE).await;
            let changed = self.changed_folders(&mountpoint).await;
            if changed.is_empty() || not_before.is_some_and(|t| Instant::now() < t) {
                continue;
            }
            match tell(&changed).await {
                Ok(()) => {
                    log::debug!(target: LOG, "Finder told of {} folder(s)", changed.len());
                    not_before = None;
                }
                Err(e) => {
                    if not_before.is_none() {
                        log::warn!(
                            target: LOG,
                            "Open Finder windows do not follow the server ({e}): allow ncsync, or the terminal it runs in, to use network volumes when macOS asks, or in System Settings > Privacy & Security > Files & Folders"
                        );
                    }
                    not_before = Some(Instant::now() + ASK_AGAIN);
                }
            }
        }
    }

    /// Lists the folders again; those that show something else than what
    /// macOS listed.
    async fn changed_folders(&self, mountpoint: &Path) -> Vec<PathBuf> {
        let listed: Vec<u64> = {
            let folders = self.folders.lock().expect("folders");
            folders.iter().rev().map(|(d, _)| *d).collect()
        };
        let mut changed = Vec::new();
        for dir in listed {
            let gone = matches!(self.fs.readdir(dir).await, Err(FsError::NotFound));
            let now = self.fs.listing_marks(dir).unwrap_or_default();
            let mut folders = self.folders.lock().expect("folders");
            if gone {
                folders.retain(|(d, _)| *d != dir);
            } else if let Some((_, shown)) = folders.iter_mut().find(|(d, _)| *d == dir)
                && *shown != now
            {
                *shown = now;
                if let Some(rel) = self.fs.rel_path(dir) {
                    changed.push(mountpoint.join(rel));
                }
            }
        }
        changed
    }
}

/// Tells Finder that the entries of `folders` changed.
///
/// From another process: macOS looks the folders up meanwhile, and the first
/// time it asks the user whether ncsync (or the terminal it runs in) may use
/// files on a network volume. The program is blocked until the answer, and
/// a thread blocked here would block the unmount too; a process can be
/// killed.
async fn tell(folders: &[PathBuf]) -> std::io::Result<()> {
    const SCRIPT: &str = r#"function run(argv) {
    ObjC.import("AppKit");
    argv.forEach(p => $.NSWorkspace.sharedWorkspace.noteFileSystemChanged(p));
}"#;
    let mut child = tokio::process::Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", SCRIPT])
        .args(folders)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    match tokio::time::timeout(TIMEOUT, child.wait()).await {
        Ok(status) if status.as_ref().is_ok_and(|s| s.success()) => Ok(()),
        Ok(status) => Err(std::io::Error::other(format!("osascript: {}", status?))),
        Err(_) => Err(std::io::ErrorKind::TimedOut.into()),
    }
}
