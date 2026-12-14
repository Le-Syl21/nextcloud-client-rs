// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! `LockWatcher` (`src/gui/lockwatcher.cpp`): the files the sync found
//! locked by another program (`SyncEngine::seenLockedFile`) are checked
//! every 20 seconds; once a file's lock is gone, its folder treats it like a
//! change reported by the file watcher (`FolderMan::slotWatchedFileUnlocked`)
//! and syncs it. Only Windows has mandatory locks.

use std::collections::BTreeSet;
use std::time::Duration;

const LOG: &str = "nextcloud.gui.lockwatcher";

/// `check_frequency`.
pub const CHECK_FREQUENCY: Duration = Duration::from_secs(20);

/// The watched paths; the folder manager's timer calls
/// [`LockWatcher::check_files`].
#[derive(Default)]
pub struct LockWatcher {
    watched_paths: BTreeSet<String>,
}

impl LockWatcher {
    /// `addFile(path)`.
    pub fn add_file(&mut self, path: &str) {
        log::info!(target: LOG, "Watching for lock of {path} being released");
        self.watched_paths.insert(path.to_owned());
    }

    /// `contains(path)`.
    pub fn contains(&self, path: &str) -> bool {
        self.watched_paths.contains(path)
    }

    /// `checkFiles()`: the paths whose lock was released (`fileUnlocked`),
    /// no longer watched.
    pub fn check_files(&mut self) -> Vec<String> {
        let unlocked: Vec<String> = self
            .watched_paths
            .iter()
            .filter(|path| !nc_sync::filesystem::is_file_locked(path))
            .cloned()
            .collect();
        for path in &unlocked {
            log::info!(target: LOG, "Lock of {path} was released");
            self.watched_paths.remove(path);
        }
        unlocked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `testlockedfiles.cpp` `testBasicLockFileWatcher`, adapted: the 50 ms
    /// timer and the event loop are direct `check_files` calls.
    #[test]
    fn test_basic_lock_file_watcher() {
        let tmp = tempfile::tempdir().unwrap();
        let mut watcher = LockWatcher::default();
        // use a long file path to ensure we handle that correctly
        let dir = tmp.path().join(
            "alonglonglonglong/blonglonglonglong/clonglonglonglong/dlonglonglonglong/\
             elonglonglonglong/flonglonglonglong/glonglonglonglong/hlonglonglonglong/ilonglonglonglong/\
             jlonglonglonglong/klonglonglonglong/llonglonglonglong/mlonglonglonglong/nlonglonglonglong/\
             olonglonglonglong",
        );
        std::fs::create_dir_all(&dir).unwrap();
        let tmp_file = dir.join("file🐷.txt");
        std::fs::write(&tmp_file, "ownCLoud").unwrap();
        let tmp_file = tmp_file.to_string_lossy().replace('\\', "/");
        assert!(std::path::Path::new(&tmp_file).exists());

        assert!(!nc_sync::filesystem::is_file_locked(&tmp_file));
        watcher.add_file(&tmp_file);
        assert!(watcher.contains(&tmp_file));

        assert_eq!(watcher.check_files(), std::slice::from_ref(&tmp_file));
        assert!(!watcher.contains(&tmp_file));

        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            // makeHandle(tmpFile, 0)
            let handle = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&tmp_file)
                .unwrap();
            assert!(nc_sync::filesystem::is_file_locked(&tmp_file));
            watcher.add_file(&tmp_file);

            assert!(watcher.check_files().is_empty());
            assert!(watcher.contains(&tmp_file));

            drop(handle);
            assert!(!nc_sync::filesystem::is_file_locked(&tmp_file));

            assert_eq!(watcher.check_files(), std::slice::from_ref(&tmp_file));
            assert!(!watcher.contains(&tmp_file));
        }
        std::fs::remove_file(&tmp_file).unwrap();
    }
}
