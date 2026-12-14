// SPDX-FileCopyrightText: 2023 Nextcloud GmbH and Nextcloud contributors
// SPDX-FileCopyrightText: 2018 ownCloud GmbH
// SPDX-License-Identifier: CC0-1.0
//
// This software is in the public domain, furnished "as is", without technical
// support, and with no warranty, express or implied, as to its usefulness for
// any purpose.
//
// Port of upstream test/testlockedfiles.cpp (nextcloud/desktop v34.0.5).
//
// `testBasicLockFileWatcher` tests the GUI `LockWatcher`: it is ported next
// to `nc_daemon::lock_watcher`. The other tests but one are Windows-only
// upstream (`#ifdef Q_OS_WIN`: file handles opened without sharing).

use nc_sync::discovery::{LocalListingResult, discovery_single_local_directory_job};

// Functional check for local directory discovery #10535: DiscoverySingleLocalDirectoryJob
// must return every regular file and subdirectory with its name and flags intact.
#[test]
fn test_local_directory_discovery_returns_all_entries() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let mut expected_files = Vec::new();
    for i in 0..50 {
        // Varied lengths and non ascii, matching the discovery concat path.
        let name = format!("entry_{i}_ααβγ_{}.txt", "x".repeat(i % 20));
        std::fs::write(tmp.path().join(&name), b"data").expect("write file");
        expected_files.push(name);
    }
    assert!(std::fs::create_dir(tmp.path().join("subdir")).is_ok());

    let mut undecodable = 0;
    let result =
        discovery_single_local_directory_job(tmp.path().to_str().unwrap(), None, false, |_| {
            undecodable += 1
        });
    assert_eq!(undecodable, 0);
    let LocalListingResult::Finished(results) = result else {
        panic!("the local listing failed: {result:?}");
    };
    assert_eq!(results.len(), expected_files.len() + 1);

    let mut seen_files = Vec::new();
    for info in &results {
        assert!(!info.name.is_empty());
        if info.is_directory {
            assert_eq!(info.name, "subdir");
            continue;
        }
        assert!(!info.is_locked);
        seen_files.push(info.name.clone());
    }
    seen_files.sort();
    expected_files.sort();
    assert_eq!(seen_files, expected_files);
}

#[cfg(windows)]
mod windows {
    use std::cell::RefCell;
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    use nc_sync::discovery::{
        LocalDiscoveryStyle, LocalListingResult, discovery_single_local_directory_job,
    };
    use nc_sync::filesystem::{LockMode, is_file_locked_mode};
    use nc_sync::{ErrorCategory, LocalDiscoveryTracker, SyncFileItemPtr};
    use nc_testutils::{FakeFolder, FileInfo, FileModifier};

    /// `makeHandle(file, shareMode)`: read and write access.
    fn make_handle(file: &str, share_mode: u32) -> std::fs::File {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(share_mode)
            .open(file)
            .unwrap()
    }

    /// `makeDirectoryHandle(directory, shareMode)`:
    /// `FILE_FLAG_BACKUP_SEMANTICS` opens a directory.
    fn make_directory_handle(directory: &str, share_mode: u32) -> std::io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(share_mode)
            .custom_flags(0x0200_0000)
            .open(directory)
    }

    #[test]
    fn test_lock_detection_uses_real_file_system_check() {
        // Regression guard for #10464: exercise the real FileSystem::isFileLocked path
        let tmp = tempfile::tempdir().unwrap();
        for name in ["locked.bin", "test.txt"] {
            std::fs::write(tmp.path().join(name), "x").unwrap();
        }
        std::fs::create_dir(tmp.path().join("subdir")).unwrap();

        let handle = make_handle(tmp.path().join("locked.bin").to_str().unwrap(), 0);
        let result =
            discovery_single_local_directory_job(tmp.path().to_str().unwrap(), None, false, |_| {});
        drop(handle);

        let LocalListingResult::Finished(results) = result else {
            panic!("the local listing failed: {result:?}");
        };
        assert_eq!(results.len(), 3);
        for info in &results {
            if info.name == "locked.bin" {
                assert!(info.is_locked);
                continue;
            }
            assert!(!info.is_locked);
            if info.name == "subdir" {
                assert!(info.is_directory);
            }
        }
    }

    /// Adapted: upstream also counts the `nextcloud.sync.filesystem`
    /// warnings through a Qt message handler; the log is not captured here.
    #[test]
    fn test_directory_lock_checks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_str().unwrap().to_owned();
        let sub_directory = format!("{root}/aDirectory");
        std::fs::create_dir_all(&sub_directory).unwrap();
        let file_in_directory = format!("{sub_directory}/aFile.txt");
        std::fs::write(&file_in_directory, "Nextcloud").unwrap();

        let file_handle = make_handle(&file_in_directory, 0);

        // Every mode has to stay silent, but only SharedRead is asserted on:
        // Exclusive requests deny-sharing, so any unrelated handle an indexer
        // or virus scanner holds would rightfully make it report the
        // directory as locked.
        let mut shared_read_results = Vec::new();
        for mode in [LockMode::Shared, LockMode::SharedRead, LockMode::Exclusive] {
            let sub_directory_locked = is_file_locked_mode(&sub_directory, mode);
            let root_directory_locked = is_file_locked_mode(&root, mode);
            if mode == LockMode::SharedRead {
                shared_read_results.push(sub_directory_locked);
                shared_read_results.push(root_directory_locked);
            }
        }

        // Skipping the lock on directories must not hide a locked file inside one.
        let locked_file_detected = is_file_locked_mode(&file_in_directory, LockMode::SharedRead);

        // A directory held with deny-sharing is still locked; CreateFileW reports that.
        let directory_handle = make_directory_handle(&sub_directory, 0);
        let shared_directory_detected =
            directory_handle.is_ok() && is_file_locked_mode(&sub_directory, LockMode::SharedRead);

        drop(directory_handle);
        drop(file_handle);

        for is_locked in shared_read_results {
            assert!(!is_locked);
        }
        assert!(locked_file_detected);
        assert!(shared_directory_detected);
        assert!(!is_file_locked_mode(
            &file_in_directory,
            LockMode::SharedRead
        ));
    }

    #[test]
    fn test_locked_file_propagation() {
        let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());

        let seen_locked_files = Rc::new(RefCell::new(Vec::<String>::new()));
        let s = seen_locked_files.clone();
        fake_folder.sync_engine().callbacks().seen_locked_file =
            Some(Box::new(move |file| s.borrow_mut().push(file.to_owned())));

        let tracker = Rc::new(RefCell::new(LocalDiscoveryTracker::new()));
        let t = tracker.clone();
        fake_folder.sync_engine().callbacks().item_completed =
            Some(Box::new(move |item: &SyncFileItemPtr, _: ErrorCategory| {
                t.borrow_mut().slot_item_completed(&item.borrow());
            }));
        let t = tracker.clone();
        fake_folder.sync_engine().callbacks().finished = Some(Box::new(move |success| {
            t.borrow_mut().slot_sync_finished(success);
        }));
        let has_local_discovery_path =
            |path: &str| tracker.borrow().local_discovery_paths().contains(path);
        let paths = |tracker: &Rc<RefCell<LocalDiscoveryTracker>>| {
            tracker
                .borrow()
                .local_discovery_paths()
                .iter()
                .cloned()
                .collect::<Vec<_>>()
        };
        let a1 = format!("{}A/a1", fake_folder.local_path());

        //
        // Local change, attempted upload, but file is locked!
        //
        fake_folder.local_modifier().append_byte("A/a1");
        tracker.borrow_mut().add_touched_path("A/a1");
        let h1 = make_handle(&a1, 0);

        fake_folder.sync_engine().set_local_discovery_options(
            LocalDiscoveryStyle::DatabaseAndFilesystem,
            paths(&tracker),
        );
        tracker.borrow_mut().start_sync_partial_discovery();
        assert!(fake_folder.sync_once());

        assert!(seen_locked_files.borrow().contains(&a1));
        assert_eq!(seen_locked_files.borrow().len(), 1);
        assert!(!has_local_discovery_path("A/a1"));

        drop(h1);

        fake_folder.sync_engine().set_local_discovery_options(
            LocalDiscoveryStyle::DatabaseAndFilesystem,
            ["A/a1".to_owned()],
        );
        tracker.borrow_mut().start_sync_partial_discovery();
        assert!(fake_folder.sync_once());
        assert_eq!(
            fake_folder.current_local_state(),
            fake_folder.current_remote_state()
        );

        seen_locked_files.borrow_mut().clear();
        assert!(tracker.borrow().local_discovery_paths().is_empty());

        //
        // Remote change, attempted download, but file is locked!
        //
        fake_folder.remote_modifier().append_byte("A/a1");
        let h2 = make_handle(&a1, 0);

        fake_folder.sync_engine().set_local_discovery_options(
            LocalDiscoveryStyle::DatabaseAndFilesystem,
            paths(&tracker),
        );
        tracker.borrow_mut().start_sync_partial_discovery();
        assert!(!fake_folder.sync_once());

        assert!(seen_locked_files.borrow().contains(&a1));
        assert_eq!(seen_locked_files.borrow().len(), 1);

        drop(h2);

        fake_folder.sync_engine().set_local_discovery_options(
            LocalDiscoveryStyle::DatabaseAndFilesystem,
            paths(&tracker),
        );
        tracker.borrow_mut().start_sync_partial_discovery();
        assert!(fake_folder.sync_once());
        assert_eq!(
            fake_folder.current_local_state(),
            fake_folder.current_remote_state()
        );
    }

    /// `scheduleSync(); execUntilBeforePropagation();`, then the lock on
    /// `A/a1`, then `execUntilFinished()`; the handle stays open until the
    /// sync finished.
    fn sync_locking_a1_before_propagation(fake_folder: &mut FakeFolder) -> bool {
        let a1 = format!("{}A/a1", fake_folder.local_path());
        let handle = Rc::new(RefCell::new(None));
        let h = handle.clone();
        fake_folder.sync_engine().callbacks().about_to_propagate = Some(Box::new(move |_| {
            // Lock the file after discovery so the folder removal fails
            // during recursive cleanup.
            *h.borrow_mut() = Some(make_handle(&a1, 0));
        }));
        let result = fake_folder.sync_once();
        fake_folder.sync_engine().callbacks().about_to_propagate = None;
        assert!(handle.borrow_mut().take().is_some());
        result
    }

    #[test]
    fn test_partial_recursive_remote_removal_normalises_journal_paths() {
        let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
        let journal_root = fake_folder.local_path();
        let deleted_callback_path = format!("{journal_root}A/a2").replace('/', "\\");
        assert!(!deleted_callback_path.starts_with(&journal_root));

        fake_folder.remote_modifier().remove("A");
        let sync_result = sync_locking_a1_before_propagation(&mut fake_folder);

        assert!(!sync_result);
        assert!(std::path::Path::new(&format!("{journal_root}A/a1")).exists());
        assert!(!std::path::Path::new(&format!("{journal_root}A/a2")).exists());

        let locked_record = fake_folder.sync_journal().get_file_record(b"A/a1").unwrap();
        assert!(locked_record.is_some_and(|r| r.is_valid()));
        let deleted_record = fake_folder.sync_journal().get_file_record(b"A/a2").unwrap();
        assert!(!deleted_record.is_some_and(|r| r.is_valid()));
    }

    #[test]
    fn test_partial_recursive_remote_removal_does_not_delete_remote_file_on_next_sync() {
        let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
        let journal_root = fake_folder.local_path();
        let deleted_callback_path = format!("{journal_root}A/a2").replace('/', "\\");
        assert!(!deleted_callback_path.starts_with(&journal_root));

        fake_folder.remote_modifier().remove("A");
        let sync_result = sync_locking_a1_before_propagation(&mut fake_folder);
        assert!(!sync_result);

        // Recreate the remote folder before the next sync. A stale journal
        // entry for a2 would interpret the remote file as a local removal and
        // delete it remotely.
        fake_folder.remote_modifier().mkdir("A");
        fake_folder.remote_modifier().insert("A/a1", 4, b'W');
        fake_folder.remote_modifier().insert("A/a2", 4, b'W');

        let remote_a2_deleted = Arc::new(Mutex::new(false));
        let d = remote_a2_deleted.clone();
        fake_folder.set_server_override(move |request, _| {
            if request.method().as_str() == "DELETE" && request.uri().path().ends_with("/A/a2") {
                *d.lock().unwrap() = true;
            }
            None
        });

        assert!(fake_folder.sync_once());
        assert!(!*remote_a2_deleted.lock().unwrap());
        assert!(fake_folder.current_remote_state().find("A/a2").is_some());
        assert!(std::path::Path::new(&format!("{journal_root}A/a2")).exists());
    }
}
