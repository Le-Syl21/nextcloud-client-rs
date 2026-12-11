// SPDX-FileCopyrightText: 2021 Nextcloud GmbH and Nextcloud contributors
// SPDX-FileCopyrightText: 2020 ownCloud, Inc.
// SPDX-License-Identifier: CC0-1.0
//
// This software is in the public domain, furnished "as is", without technical
// support, and with no warranty, express or implied, as to its usefulness for
// any purpose.
//
// Port of upstream test/testsyncvirtualfiles.cpp (nextcloud/desktop v34.0.5):
// the suffix virtual files mode, on top of `FakeFolder::switch_to_vfs`.

mod common;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::SystemTime;

use common::{expect_conflict, find_case_clash_conflicts};
use nc_journal::csync::ItemType;
use nc_journal::journal::SyncJournalFileRecord;
use nc_sync::discovery::LocalDiscoveryStyle;
use nc_sync::sync_file_status::{SyncFileStatus, SyncFileStatusTag};
use nc_sync::vfs::{
    APPLICATION_DOTVIRTUALFILE_SUFFIX as DVSUFFIX, AvailabilityError, AvailabilityRecursivity,
    PinState, Vfs, VfsItemAvailability, VfsMode, VfsOff, create_vfs_from_plugin,
};
use nc_sync::{Instruction, LockStatus, Status, SyncEngine};
use nc_testutils::{
    FakeFolder, FileInfo, FileModifier, ItemCompletedSpy, LockChange, LockState, from_secs,
};

/// `"path" DVSUFFIX`.
fn v(path: &str) -> String {
    format!("{path}{DVSUFFIX}")
}

/// `"path" DVSUFFIX DVSUFFIX`.
fn vv(path: &str) -> String {
    format!("{path}{DVSUFFIX}{DVSUFFIX}")
}

/// `itemInstruction(spy, path, instr)`.
fn item_instruction(spy: &ItemCompletedSpy, path: &str, instr: Instruction) -> bool {
    spy.find_item(path).instruction == instr
}

/// `dbRecord(folder, path)`.
fn db_record(folder: &FakeFolder, path: &str) -> SyncJournalFileRecord {
    folder
        .sync_journal()
        .get_file_record(path.as_bytes())
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// `triggerDownload(folder, path)`.
fn trigger_download(folder: &FakeFolder, path: &str) {
    let journal = folder.sync_journal();
    let Some(mut record) = journal
        .get_file_record(v(path).as_bytes())
        .ok()
        .flatten()
        .filter(|r| r.is_valid())
    else {
        return;
    };
    record.item_type = ItemType::VirtualFileDownload;
    assert!(journal.set_file_record(&record).is_ok());
    journal.schedule_path_for_remote_discovery(&record.path);
}

/// `markForDehydration(folder, path)`.
fn mark_for_dehydration(folder: &FakeFolder, path: &str) {
    let journal = folder.sync_journal();
    let Some(mut record) = journal
        .get_file_record(path.as_bytes())
        .ok()
        .flatten()
        .filter(|r| r.is_valid())
    else {
        return;
    };
    record.item_type = ItemType::VirtualFileDehydration;
    assert!(journal.set_file_record(&record).is_ok());
    journal.schedule_path_for_remote_discovery(&record.path);
}

/// `setupVfs(folder)`.
fn setup_vfs(folder: &mut FakeFolder) -> Rc<dyn Vfs> {
    let suffix_vfs = create_vfs_from_plugin(VfsMode::WithSuffix).expect("the suffix plugin");
    folder.switch_to_vfs(suffix_vfs.clone());

    // Using this directly doesn't recursively unpin everything and instead leaves
    // the files in the hydration that that they start with
    folder
        .sync_journal()
        .internal_pin_states()
        .set_for_path(b"", PinState::Unspecified);

    suffix_vfs
}

fn set_pin(folder: &FakeFolder, path: &str, state: PinState) {
    folder
        .sync_journal()
        .internal_pin_states()
        .set_for_path(path.as_bytes(), state);
}

fn local_has(folder: &FakeFolder, path: &str) -> bool {
    folder.current_local_state().find(path).is_some()
}

fn remote_has(folder: &FakeFolder, path: &str) -> bool {
    folder.current_remote_state().find(path).is_some()
}

fn assert_local_eq_remote(folder: &FakeFolder) {
    assert_eq!(folder.current_local_state(), folder.current_remote_state());
}

/// `QFileInfo(localPath() + path).lastModified()`, in seconds.
fn local_mtime(folder: &FakeFolder, path: &str) -> i64 {
    nc_sync::filesystem::get_mod_time(&format!("{}{path}", folder.local_path()))
}

fn mtime_secs(t: SystemTime) -> i64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// initTestCase: logger and QStandardPaths test mode, n/a.

fn virtual_file_lifecycle(do_local_discovery: bool) {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    let cleanup = |ff: &mut FakeFolder| {
        complete_spy.clear();
        if !do_local_discovery {
            ff.sync_engine()
                .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
        }
    };
    cleanup(&mut fake_folder);

    // Create a virtual file for a new remote file
    fake_folder.remote_modifier().mkdir("A");
    fake_folder.remote_modifier().insert("A/a1", 64, b'W');
    // QDateTime(QDate(1984, 07, 30), QTime(1,3,2)), taken as UTC here
    let some_date = 459_997_382;
    fake_folder
        .remote_modifier()
        .set_mod_time("A/a1", from_secs(some_date));
    assert!(fake_folder.sync_once());
    assert!(!local_has(&fake_folder, "A/a1"));
    assert!(local_has(&fake_folder, &v("A/a1")));
    assert_eq!(local_mtime(&fake_folder, &v("A/a1")), some_date);
    assert!(remote_has(&fake_folder, "A/a1"));
    assert!(item_instruction(
        &complete_spy,
        &v("A/a1"),
        Instruction::New
    ));
    assert_eq!(
        db_record(&fake_folder, &v("A/a1")).item_type,
        ItemType::VirtualFile
    );
    cleanup(&mut fake_folder);

    // Another sync doesn't actually lead to changes
    assert!(fake_folder.sync_once());
    assert!(!local_has(&fake_folder, "A/a1"));
    assert!(local_has(&fake_folder, &v("A/a1")));
    assert_eq!(local_mtime(&fake_folder, &v("A/a1")), some_date);
    assert!(remote_has(&fake_folder, "A/a1"));
    assert_eq!(
        db_record(&fake_folder, &v("A/a1")).item_type,
        ItemType::VirtualFile
    );
    assert!(complete_spy.is_empty());
    cleanup(&mut fake_folder);

    // Not even when the remote is rediscovered
    fake_folder
        .sync_journal()
        .force_remote_discovery_next_sync();
    assert!(fake_folder.sync_once());
    assert!(!local_has(&fake_folder, "A/a1"));
    assert!(local_has(&fake_folder, &v("A/a1")));
    assert_eq!(local_mtime(&fake_folder, &v("A/a1")), some_date);
    assert!(remote_has(&fake_folder, "A/a1"));
    assert_eq!(
        db_record(&fake_folder, &v("A/a1")).item_type,
        ItemType::VirtualFile
    );
    assert!(complete_spy.is_empty());
    cleanup(&mut fake_folder);

    // Neither does a remote change
    fake_folder.remote_modifier().append_byte("A/a1");
    assert!(fake_folder.sync_once());
    assert!(!local_has(&fake_folder, "A/a1"));
    assert!(local_has(&fake_folder, &v("A/a1")));
    assert!(remote_has(&fake_folder, "A/a1"));
    assert!(item_instruction(
        &complete_spy,
        &v("A/a1"),
        Instruction::UpdateMetadata
    ));
    assert_eq!(
        db_record(&fake_folder, &v("A/a1")).item_type,
        ItemType::VirtualFile
    );
    assert_eq!(db_record(&fake_folder, &v("A/a1")).file_size, 65);
    cleanup(&mut fake_folder);

    // If the local virtual file is removed, it should be gone remotely too
    if !do_local_discovery {
        fake_folder.sync_engine().set_local_discovery_options(
            LocalDiscoveryStyle::DatabaseAndFilesystem,
            ["A".to_owned()],
        );
    }
    fake_folder.local_modifier().remove(&v("A/a1"));
    assert!(fake_folder.sync_once());
    assert!(!local_has(&fake_folder, "A/a1"));
    assert!(!local_has(&fake_folder, &v("A/a1")));
    assert!(fake_folder.remote_modifier().find("A/a1").is_none());
    cleanup(&mut fake_folder);

    // Restore the state prior to next test
    // Essentially repeating creation of virtual file
    fake_folder.remote_modifier().insert("A/a1", 64, b'W');
    fake_folder
        .remote_modifier()
        .set_mod_time("A/a1", from_secs(some_date));
    assert!(fake_folder.sync_once());
    assert!(!local_has(&fake_folder, "A/a1"));
    assert!(local_has(&fake_folder, &v("A/a1")));
    assert_eq!(local_mtime(&fake_folder, &v("A/a1")), some_date);
    assert!(remote_has(&fake_folder, "A/a1"));
    assert!(item_instruction(
        &complete_spy,
        &v("A/a1"),
        Instruction::New
    ));
    assert_eq!(
        db_record(&fake_folder, &v("A/a1")).item_type,
        ItemType::VirtualFile
    );
    cleanup(&mut fake_folder);

    // Remote rename is propagated
    fake_folder.remote_modifier().rename("A/a1", "A/a1m");
    assert!(fake_folder.sync_once());
    assert!(!local_has(&fake_folder, "A/a1"));
    assert!(!local_has(&fake_folder, "A/a1m"));
    assert!(!local_has(&fake_folder, &v("A/a1")));
    assert!(local_has(&fake_folder, &v("A/a1m")));
    assert!(!remote_has(&fake_folder, "A/a1"));
    assert!(remote_has(&fake_folder, "A/a1m"));
    assert!(
        item_instruction(&complete_spy, &v("A/a1m"), Instruction::Rename)
            || (item_instruction(&complete_spy, &v("A/a1m"), Instruction::New)
                && item_instruction(&complete_spy, &v("A/a1"), Instruction::Remove))
    );
    assert_eq!(
        db_record(&fake_folder, &v("A/a1m")).item_type,
        ItemType::VirtualFile
    );
    cleanup(&mut fake_folder);

    // Remote remove is propagated
    fake_folder.remote_modifier().remove("A/a1m");
    assert!(fake_folder.sync_once());
    assert!(!local_has(&fake_folder, &v("A/a1m")));
    assert!(!remote_has(&fake_folder, "A/a1m"));
    assert!(item_instruction(
        &complete_spy,
        &v("A/a1m"),
        Instruction::Remove
    ));
    assert!(!db_record(&fake_folder, &v("A/a1")).is_valid());
    assert!(!db_record(&fake_folder, &v("A/a1m")).is_valid());
    cleanup(&mut fake_folder);

    // Edge case: Local virtual file but no db entry for some reason
    fake_folder.remote_modifier().insert("A/a2", 64, b'W');
    fake_folder.remote_modifier().insert("A/a3", 64, b'W');
    assert!(fake_folder.sync_once());
    assert!(local_has(&fake_folder, &v("A/a2")));
    assert!(local_has(&fake_folder, &v("A/a3")));
    cleanup(&mut fake_folder);

    assert!(
        fake_folder
            .sync_journal()
            .delete_file_record(&v("A/a2"), false)
            .is_ok()
    );
    assert!(
        fake_folder
            .sync_journal()
            .delete_file_record(&v("A/a3"), false)
            .is_ok()
    );
    fake_folder.remote_modifier().remove("A/a3");
    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::FilesystemOnly, []);
    assert!(fake_folder.sync_once());
    assert!(local_has(&fake_folder, &v("A/a2")));
    assert!(item_instruction(
        &complete_spy,
        &v("A/a2"),
        Instruction::UpdateMetadata
    ));
    assert!(db_record(&fake_folder, &v("A/a2")).is_valid());
    assert!(!local_has(&fake_folder, &v("A/a3")));
    assert!(item_instruction(
        &complete_spy,
        &v("A/a3"),
        Instruction::Remove
    ));
    assert!(!db_record(&fake_folder, &v("A/a3")).is_valid());
    cleanup(&mut fake_folder);
}

#[test]
fn test_virtual_file_lifecycle() {
    // _data rows: "full local discovery", "skip local discovery"
    virtual_file_lifecycle(true);
    virtual_file_lifecycle(false);
}

#[test]
fn test_virtual_file_conflict() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    // Create a virtual file for a new remote file
    {
        let mut r = fake_folder.remote_modifier();
        r.mkdir("A");
        r.insert("A/a1", 64, b'W');
        r.insert("A/a2", 64, b'W');
        r.mkdir("B");
        r.insert("B/b1", 64, b'W');
        r.insert("B/b2", 64, b'W');
        r.mkdir("C");
        r.insert("C/c1", 64, b'W');
    }
    assert!(fake_folder.sync_once());
    assert!(local_has(&fake_folder, &v("A/a1")));
    assert!(local_has(&fake_folder, &v("B/b2")));
    complete_spy.clear();

    // A: the correct file and a conflicting file are added, virtual files stay
    // B: same setup, but the virtual files are deleted by the user
    // C: user adds a *directory* locally
    {
        let l = fake_folder.local_modifier();
        l.insert("A/a1", 64, b'W');
        l.insert("A/a2", 30, b'W');
        l.insert("B/b1", 64, b'W');
        l.insert("B/b2", 30, b'W');
        l.remove(&v("B/b1"));
        l.remove(&v("B/b2"));
        l.mkdir("C/c1");
        l.insert("C/c1/foo", 64, b'W');
    }
    assert!(fake_folder.sync_once());

    // Everything is CONFLICT since mtimes are different even for a1/b1
    for p in ["A/a1", "A/a2", "B/b1", "B/b2", "C/c1"] {
        assert!(
            item_instruction(&complete_spy, p, Instruction::Conflict),
            "{p}"
        );
    }

    // no virtual file files should remain
    for p in ["A/a1", "A/a2", "B/b1", "B/b2", "C/c1"] {
        assert!(!local_has(&fake_folder, &v(p)), "{p}");
    }

    // conflict files should exist
    assert_eq!(fake_folder.sync_journal().conflict_record_paths().len(), 3);

    // nothing should have the virtual file tag
    for p in ["A/a1", "A/a2", "B/b1", "B/b2", "C/c1"] {
        assert_eq!(db_record(&fake_folder, p).item_type, ItemType::File, "{p}");
        assert!(!db_record(&fake_folder, &v(p)).is_valid(), "{p}");
    }

    complete_spy.clear();
}

#[test]
fn test_with_normal_sync() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    // No effect sync
    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);
    complete_spy.clear();

    // Existing files are propagated just fine in both directions
    fake_folder.local_modifier().append_byte("A/a1");
    fake_folder.local_modifier().insert("A/a3", 64, b'W');
    fake_folder.remote_modifier().append_byte("A/a2");
    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);
    complete_spy.clear();

    // New files on the remote create virtual files
    fake_folder.remote_modifier().insert("A/new", 64, b'W');
    assert!(fake_folder.sync_once());
    assert!(!local_has(&fake_folder, "A/new"));
    assert!(local_has(&fake_folder, &v("A/new")));
    assert!(remote_has(&fake_folder, "A/new"));
    assert!(item_instruction(
        &complete_spy,
        &v("A/new"),
        Instruction::New
    ));
    assert_eq!(
        db_record(&fake_folder, &v("A/new")).item_type,
        ItemType::VirtualFile
    );
    complete_spy.clear();
}

#[test]
fn test_virtual_file_download() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    let all = [
        "A/a1", "A/a2", "A/a3", "A/a4", "A/a5", "A/a6", "A/a7", "A/b1", "A/b2", "A/b3", "A/b4",
    ];
    // Create a virtual file for remote files
    fake_folder.remote_modifier().mkdir("A");
    for p in all {
        fake_folder.remote_modifier().insert(p, 64, b'W');
    }
    assert!(fake_folder.sync_once());
    for p in all {
        assert!(local_has(&fake_folder, &v(p)), "{p}");
    }
    complete_spy.clear();

    // Download by changing the db entry
    for p in ["A/a1", "A/a2", "A/a3", "A/a4", "A/a5", "A/a6", "A/a7"] {
        trigger_download(&fake_folder, p);
    }
    // Download by renaming locally
    for p in ["A/b1", "A/b2", "A/b3", "A/b4"] {
        fake_folder.local_modifier().rename(&v(p), p);
    }
    // Remote complications
    {
        let mut r = fake_folder.remote_modifier();
        r.append_byte("A/a2");
        r.remove("A/a3");
        r.rename("A/a4", "A/a4m");
        r.append_byte("A/b2");
        r.remove("A/b3");
        r.rename("A/b4", "A/b4m");
    }
    // Local complications
    {
        let l = fake_folder.local_modifier();
        l.insert("A/a5", 64, b'W');
        l.insert("A/a6", 64, b'W');
        l.remove(&v("A/a6"));
        l.rename(&v("A/a7"), "A/a7");
    }

    assert!(fake_folder.sync_once());
    assert!(item_instruction(&complete_spy, "A/a1", Instruction::Sync));
    assert_eq!(
        complete_spy.find_item("A/a1").item_type,
        ItemType::VirtualFileDownload
    );
    assert!(item_instruction(
        &complete_spy,
        &v("A/a1"),
        Instruction::None
    ));
    assert!(item_instruction(&complete_spy, "A/a2", Instruction::Sync));
    assert_eq!(
        complete_spy.find_item("A/a2").item_type,
        ItemType::VirtualFileDownload
    );
    assert!(item_instruction(
        &complete_spy,
        &v("A/a2"),
        Instruction::None
    ));
    assert!(item_instruction(
        &complete_spy,
        &v("A/a3"),
        Instruction::Remove
    ));
    assert!(item_instruction(&complete_spy, "A/a4m", Instruction::New));
    assert!(item_instruction(
        &complete_spy,
        &v("A/a4"),
        Instruction::Remove
    ));
    assert!(item_instruction(
        &complete_spy,
        "A/a5",
        Instruction::Conflict
    ));
    assert!(item_instruction(
        &complete_spy,
        &v("A/a5"),
        Instruction::Remove
    ));
    assert!(item_instruction(
        &complete_spy,
        "A/a6",
        Instruction::Conflict
    ));
    assert!(item_instruction(&complete_spy, "A/a7", Instruction::Sync));
    assert!(item_instruction(&complete_spy, "A/b1", Instruction::Sync));
    assert!(item_instruction(&complete_spy, "A/b2", Instruction::Sync));
    assert!(item_instruction(&complete_spy, "A/b3", Instruction::Remove));
    assert!(item_instruction(
        &complete_spy,
        &v("A/b4m"),
        Instruction::New
    ));
    assert!(item_instruction(&complete_spy, "A/b4", Instruction::Remove));
    assert_eq!(db_record(&fake_folder, "A/a1").item_type, ItemType::File);
    assert!(!db_record(&fake_folder, &v("A/a1")).is_valid());
    assert_eq!(db_record(&fake_folder, "A/a2").item_type, ItemType::File);
    assert!(!db_record(&fake_folder, "A/a3").is_valid());
    assert_eq!(db_record(&fake_folder, "A/a4m").item_type, ItemType::File);
    assert_eq!(db_record(&fake_folder, "A/a5").item_type, ItemType::File);
    assert_eq!(db_record(&fake_folder, "A/a6").item_type, ItemType::File);
    assert_eq!(db_record(&fake_folder, "A/a7").item_type, ItemType::File);
    assert_eq!(db_record(&fake_folder, "A/b1").item_type, ItemType::File);
    assert!(!db_record(&fake_folder, &v("A/b1")).is_valid());
    assert_eq!(db_record(&fake_folder, "A/b2").item_type, ItemType::File);
    assert!(!db_record(&fake_folder, "A/b3").is_valid());
    assert_eq!(
        db_record(&fake_folder, &v("A/b4m")).item_type,
        ItemType::VirtualFile
    );
    for p in all {
        assert!(!db_record(&fake_folder, &v(p)).is_valid(), "{p}");
    }

    trigger_download(&fake_folder, "A/b4m");
    assert!(fake_folder.sync_once());

    assert_local_eq_remote(&fake_folder);
}

#[test]
fn test_virtual_file_download_resume() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    let cleanup = |ff: &FakeFolder| {
        complete_spy.clear();
        assert!(ff.sync_journal().wipe_error_blacklist() != -1);
    };
    cleanup(&fake_folder);

    // Create a virtual file for remote files
    fake_folder.remote_modifier().mkdir("A");
    fake_folder.remote_modifier().insert("A/a1", 64, b'W');
    assert!(fake_folder.sync_once());
    assert!(local_has(&fake_folder, &v("A/a1")));
    cleanup(&fake_folder);

    // Download by changing the db entry
    trigger_download(&fake_folder, "A/a1");
    fake_folder.server_error_paths().append("A/a1", 500);
    assert!(!fake_folder.sync_once());
    assert!(item_instruction(&complete_spy, "A/a1", Instruction::Sync));
    assert!(item_instruction(
        &complete_spy,
        &v("A/a1"),
        Instruction::None
    ));
    assert!(local_has(&fake_folder, &v("A/a1")));
    assert!(!local_has(&fake_folder, "A/a1"));
    assert_eq!(
        db_record(&fake_folder, &v("A/a1")).item_type,
        ItemType::VirtualFileDownload
    );
    assert!(!db_record(&fake_folder, "A/a1").is_valid());
    cleanup(&fake_folder);

    fake_folder.server_error_paths().clear();
    assert!(fake_folder.sync_once());
    assert!(item_instruction(&complete_spy, "A/a1", Instruction::Sync));
    assert!(item_instruction(
        &complete_spy,
        &v("A/a1"),
        Instruction::None
    ));
    assert_local_eq_remote(&fake_folder);
    assert_eq!(db_record(&fake_folder, "A/a1").item_type, ItemType::File);
    assert!(!db_record(&fake_folder, &v("A/a1")).is_valid());
}

#[test]
fn test_new_files_not_virtual() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);

    fake_folder.remote_modifier().mkdir("A");
    fake_folder.remote_modifier().insert("A/a1", 64, b'W');
    assert!(fake_folder.sync_once());
    assert!(local_has(&fake_folder, &v("A/a1")));

    set_pin(&fake_folder, "", PinState::AlwaysLocal);

    // Create a new remote file, it'll not be virtual
    fake_folder.remote_modifier().insert("A/a2", 64, b'W');
    assert!(fake_folder.sync_once());
    assert!(local_has(&fake_folder, "A/a2"));
    assert!(!local_has(&fake_folder, &v("A/a2")));
}

#[test]
fn test_download_recursive() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);

    // Create a virtual file for remote files
    {
        let mut r = fake_folder.remote_modifier();
        r.mkdir("A");
        r.mkdir("A/Sub");
        r.mkdir("A/Sub/SubSub");
        r.mkdir("A/Sub2");
        r.mkdir("B");
        r.mkdir("B/Sub");
        for p in [
            "A/a1",
            "A/a2",
            "A/Sub/a3",
            "A/Sub/a4",
            "A/Sub/SubSub/a5",
            "A/Sub2/a6",
            "B/b1",
            "B/Sub/b2",
        ] {
            r.insert(p, 64, b'W');
        }
    }
    assert!(fake_folder.sync_once());
    let check = |ff: &FakeFolder, hydrated: &[&str], dehydrated: &[&str]| {
        for p in hydrated {
            assert!(local_has(ff, p), "{p} hydrated");
            assert!(!local_has(ff, &v(p)), "{p} hydrated");
        }
        for p in dehydrated {
            assert!(local_has(ff, &v(p)), "{p} dehydrated");
            assert!(!local_has(ff, p), "{p} dehydrated");
        }
    };
    check(
        &fake_folder,
        &[],
        &[
            "A/a1",
            "A/a2",
            "A/Sub/a3",
            "A/Sub/a4",
            "A/Sub/SubSub/a5",
            "A/Sub2/a6",
            "B/b1",
            "B/Sub/b2",
        ],
    );

    // Download All file in the directory A/Sub
    // (as in Folder::downloadVirtualFile)
    fake_folder
        .sync_journal()
        .mark_virtual_file_for_download_recursively(b"A/Sub");

    assert!(fake_folder.sync_once());
    check(
        &fake_folder,
        &["A/Sub/a3", "A/Sub/a4", "A/Sub/SubSub/a5"],
        &["A/a1", "A/a2", "A/Sub2/a6", "B/b1", "B/Sub/b2"],
    );

    // Add a file in a subfolder that was downloaded
    // Currently, this continue to add it as a virtual file.
    fake_folder
        .remote_modifier()
        .insert("A/Sub/SubSub/a7", 64, b'W');
    assert!(fake_folder.sync_once());
    assert!(local_has(&fake_folder, &v("A/Sub/SubSub/a7")));
    assert!(!local_has(&fake_folder, "A/Sub/SubSub/a7"));

    // Now download all files in "A"
    fake_folder
        .sync_journal()
        .mark_virtual_file_for_download_recursively(b"A");
    assert!(fake_folder.sync_once());
    check(
        &fake_folder,
        &[
            "A/a1",
            "A/a2",
            "A/Sub/a3",
            "A/Sub/a4",
            "A/Sub/SubSub/a5",
            "A/Sub2/a6",
            "A/Sub/SubSub/a7",
        ],
        &["B/b1", "B/Sub/b2"],
    );

    // Now download remaining files in "B"
    fake_folder
        .sync_journal()
        .mark_virtual_file_for_download_recursively(b"B");
    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);
}

#[test]
fn test_rename_to_virtual() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    // If a file is renamed to <name>.owncloud, it becomes virtual
    fake_folder.local_modifier().rename("A/a1", &v("A/a1"));
    // If a file is renamed to <random>.owncloud, the rename propagates but the
    // file isn't made virtual the first sync run.
    fake_folder.local_modifier().rename("A/a2", &v("A/rand"));
    // dangling virtual files are removed
    fake_folder
        .local_modifier()
        .insert(&v("A/dangling"), 1, b' ');
    assert!(fake_folder.sync_once());

    assert!(!local_has(&fake_folder, "A/a1"));
    assert!(local_has(&fake_folder, &v("A/a1")));
    assert!(
        fake_folder
            .current_local_state()
            .find(v("A/a1").as_str())
            .unwrap()
            .size
            <= 1
    );
    assert!(remote_has(&fake_folder, "A/a1"));
    assert!(item_instruction(
        &complete_spy,
        &v("A/a1"),
        Instruction::Sync
    ));
    assert_eq!(
        db_record(&fake_folder, &v("A/a1")).item_type,
        ItemType::VirtualFile
    );
    assert!(!db_record(&fake_folder, "A/a1").is_valid());

    assert!(!local_has(&fake_folder, "A/a2"));
    assert!(!local_has(&fake_folder, &v("A/a2")));
    assert!(local_has(&fake_folder, "A/rand"));
    assert!(!remote_has(&fake_folder, "A/a2"));
    assert!(remote_has(&fake_folder, "A/rand"));
    assert!(item_instruction(
        &complete_spy,
        "A/rand",
        Instruction::Rename
    ));
    assert_eq!(db_record(&fake_folder, "A/rand").item_type, ItemType::File);

    assert!(!local_has(&fake_folder, &v("A/dangling")));
    complete_spy.clear();
}

#[test]
fn test_rename_virtual() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    fake_folder.remote_modifier().insert("file1", 128, b'C');
    fake_folder.remote_modifier().insert("file2", 256, b'C');
    fake_folder.remote_modifier().insert("file3", 256, b'C');
    assert!(fake_folder.sync_once());

    assert!(local_has(&fake_folder, &v("file1")));
    assert!(local_has(&fake_folder, &v("file2")));
    assert!(local_has(&fake_folder, &v("file3")));
    complete_spy.clear();

    fake_folder
        .local_modifier()
        .rename(&v("file1"), &v("renamed1"));
    fake_folder
        .local_modifier()
        .rename(&v("file2"), &v("renamed2"));
    trigger_download(&fake_folder, "file2");
    trigger_download(&fake_folder, "file3");
    assert!(fake_folder.sync_once());

    assert!(!local_has(&fake_folder, &v("file1")));
    assert!(local_has(&fake_folder, &v("renamed1")));
    assert!(!remote_has(&fake_folder, "file1"));
    assert!(remote_has(&fake_folder, "renamed1"));
    assert!(item_instruction(
        &complete_spy,
        &v("renamed1"),
        Instruction::Rename
    ));
    assert!(db_record(&fake_folder, &v("renamed1")).is_valid());

    // file2 has a conflict between the download request and the rename:
    // the rename wins, the download is ignored
    assert!(!local_has(&fake_folder, "file2"));
    assert!(!local_has(&fake_folder, &v("file2")));
    assert!(local_has(&fake_folder, &v("renamed2")));
    assert!(remote_has(&fake_folder, "renamed2"));
    assert!(item_instruction(
        &complete_spy,
        &v("renamed2"),
        Instruction::Rename
    ));
    assert_eq!(
        db_record(&fake_folder, &v("renamed2")).item_type,
        ItemType::VirtualFile
    );

    assert!(item_instruction(&complete_spy, "file3", Instruction::Sync));
    assert_eq!(db_record(&fake_folder, "file3").item_type, ItemType::File);
    complete_spy.clear();

    // Test rename while adding/removing vfs suffix
    fake_folder.local_modifier().rename(&v("renamed1"), "R1");
    // Contents of file2 could also change at the same time...
    fake_folder.local_modifier().rename("file3", &v("R3"));
    assert!(fake_folder.sync_once());
    complete_spy.clear();
}

#[test]
fn test_rename_virtual2() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    fake_folder.remote_modifier().insert("case3", 128, b'C');
    fake_folder.remote_modifier().insert("case4", 256, b'C');
    fake_folder.remote_modifier().insert("case5", 256, b'C');
    fake_folder.remote_modifier().insert("case6", 256, b'C');
    assert!(fake_folder.sync_once());

    trigger_download(&fake_folder, "case4");
    trigger_download(&fake_folder, "case6");
    assert!(fake_folder.sync_once());

    assert!(local_has(&fake_folder, &v("case3")));
    assert!(local_has(&fake_folder, "case4"));
    assert!(local_has(&fake_folder, &v("case5")));
    assert!(local_has(&fake_folder, "case6"));
    complete_spy.clear();

    // Case 1: foo -> bar (tested elsewhere)
    // Case 2: foo.oc -> bar.oc (tested elsewhere)

    // Case 3: foo.oc -> bar (db unchanged)
    fake_folder
        .local_modifier()
        .rename(&v("case3"), "case3-rename");

    // Case 4: foo -> bar.oc (db unchanged)
    fake_folder
        .local_modifier()
        .rename("case4", &v("case4-rename"));

    // Case 5: foo.oc -> bar.oc (db hydrate)
    fake_folder
        .local_modifier()
        .rename(&v("case5"), &v("case5-rename"));
    trigger_download(&fake_folder, "case5");

    // Case 6: foo -> bar (db dehydrate)
    fake_folder.local_modifier().rename("case6", "case6-rename");
    mark_for_dehydration(&fake_folder, "case6");

    assert!(fake_folder.sync_once());

    // Case 3: the rename went though, hydration is forgotten
    assert!(!local_has(&fake_folder, "case3"));
    assert!(!local_has(&fake_folder, &v("case3")));
    assert!(!local_has(&fake_folder, "case3-rename"));
    assert!(local_has(&fake_folder, &v("case3-rename")));
    assert!(!remote_has(&fake_folder, "case3"));
    assert!(remote_has(&fake_folder, "case3-rename"));
    assert!(item_instruction(
        &complete_spy,
        &v("case3-rename"),
        Instruction::Rename
    ));
    assert_eq!(
        db_record(&fake_folder, &v("case3-rename")).item_type,
        ItemType::VirtualFile
    );

    // Case 4: the rename went though, dehydration is forgotten
    assert!(!local_has(&fake_folder, "case4"));
    assert!(!local_has(&fake_folder, &v("case4")));
    assert!(local_has(&fake_folder, "case4-rename"));
    assert!(!local_has(&fake_folder, &v("case4-rename")));
    assert!(!remote_has(&fake_folder, "case4"));
    assert!(remote_has(&fake_folder, "case4-rename"));
    assert!(item_instruction(
        &complete_spy,
        "case4-rename",
        Instruction::Rename
    ));
    assert_eq!(
        db_record(&fake_folder, "case4-rename").item_type,
        ItemType::File
    );

    // Case 5: the rename went though, hydration is forgotten
    assert!(!local_has(&fake_folder, "case5"));
    assert!(!local_has(&fake_folder, &v("case5")));
    assert!(!local_has(&fake_folder, "case5-rename"));
    assert!(local_has(&fake_folder, &v("case5-rename")));
    assert!(!remote_has(&fake_folder, "case5"));
    assert!(remote_has(&fake_folder, "case5-rename"));
    assert!(item_instruction(
        &complete_spy,
        &v("case5-rename"),
        Instruction::Rename
    ));
    assert_eq!(
        db_record(&fake_folder, &v("case5-rename")).item_type,
        ItemType::VirtualFile
    );

    // Case 6: the rename went though, dehydration is forgotten
    assert!(!local_has(&fake_folder, "case6"));
    assert!(!local_has(&fake_folder, &v("case6")));
    assert!(local_has(&fake_folder, "case6-rename"));
    assert!(!local_has(&fake_folder, &v("case6-rename")));
    assert!(!remote_has(&fake_folder, "case6"));
    assert!(remote_has(&fake_folder, "case6-rename"));
    assert!(item_instruction(
        &complete_spy,
        "case6-rename",
        Instruction::Rename
    ));
    assert_eq!(
        db_record(&fake_folder, "case6-rename").item_type,
        ItemType::File
    );
}

const FILES_WITH_SPACES: [&str; 6] = [" foo", " bar ", "bla ", "A/ foo", "A/ bar ", "A/bla "];

fn insert_files_with_spaces(fake_folder: &mut FakeFolder) {
    let l = fake_folder.local_modifier();
    l.insert(FILES_WITH_SPACES[0], 64, b'W');
    l.insert(FILES_WITH_SPACES[1], 64, b'W');
    l.insert(FILES_WITH_SPACES[2], 64, b'W');
    l.mkdir("A");
    l.insert(FILES_WITH_SPACES[3], 64, b'W');
    l.insert(FILES_WITH_SPACES[4], 64, b'W');
    l.insert(FILES_WITH_SPACES[5], 64, b'W');
}

fn accept_files_with_spaces(fake_folder: &mut FakeFolder) {
    let local_path = fake_folder.local_path();
    for f in FILES_WITH_SPACES {
        fake_folder
            .sync_engine()
            .add_accepted_invalid_file_name(&format!("{local_path}{f}"));
    }
}

#[test]
fn test_create_file_with_trailing_spaces_accept_and_reject_invalid_file_name() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);

    insert_files_with_spaces(&mut fake_folder);

    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    complete_spy.clear();

    assert!(fake_folder.sync_once());

    let expected = if cfg!(windows) {
        [
            Status::Success,
            Status::FileNameInvalid,
            Status::FileNameInvalid,
            Status::Success,
            Status::FileNameInvalid,
            Status::FileNameInvalid,
        ]
    } else {
        [Status::Success; 6]
    };
    for (f, status) in FILES_WITH_SPACES.iter().zip(expected) {
        assert_eq!(complete_spy.find_item(f).status, status, "{f:?}");
    }

    accept_files_with_spaces(&mut fake_folder);

    complete_spy.clear();

    assert!(fake_folder.sync_once());

    if cfg!(windows) {
        assert_eq!(complete_spy.find_item(" foo").status, Status::NoStatus);
        assert_eq!(complete_spy.find_item(" bar").status, Status::Success);
        assert_eq!(complete_spy.find_item("bla").status, Status::Success);
        assert_eq!(complete_spy.find_item("A/ foo").status, Status::NoStatus);
        assert_eq!(complete_spy.find_item("A/ bar").status, Status::Success);
        assert_eq!(complete_spy.find_item("A/bla").status, Status::Success);
    }
}

#[test]
fn test_create_file_with_trailing_spaces_accept_and_reject_invalid_file_name_enforce_windows_naming_rules()
 {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    fake_folder.enable_enforce_windows_file_name_compatibility();
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);

    insert_files_with_spaces(&mut fake_folder);

    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    complete_spy.clear();

    assert!(fake_folder.sync_once());

    let expected = [
        Status::Success,
        Status::FileNameInvalid,
        Status::FileNameInvalid,
        Status::Success,
        Status::FileNameInvalid,
        Status::FileNameInvalid,
    ];
    for (f, status) in FILES_WITH_SPACES.iter().zip(expected) {
        assert_eq!(complete_spy.find_item(f).status, status, "{f:?}");
    }

    accept_files_with_spaces(&mut fake_folder);

    complete_spy.clear();

    assert!(fake_folder.sync_once());

    assert_eq!(complete_spy.find_item(" foo").status, Status::NoStatus);
    assert_eq!(complete_spy.find_item(" bar").status, Status::Success);
    assert_eq!(complete_spy.find_item("bla").status, Status::Success);
    assert_eq!(complete_spy.find_item("A/ foo").status, Status::NoStatus);
    assert_eq!(complete_spy.find_item("A/ bar").status, Status::Success);
    assert_eq!(complete_spy.find_item("A/bla").status, Status::Success);
}

const REMOTE_FILES_WITH_SPACES: [&str; 3] = ["A/ foo", "A/ bar ", "A/bla "];

fn check_remote_files_with_spaces(complete_spy: &ItemCompletedSpy) {
    if cfg!(windows) {
        assert_eq!(
            complete_spy.find_item(REMOTE_FILES_WITH_SPACES[0]).status,
            Status::NoStatus
        );
        assert_eq!(
            complete_spy.find_item(REMOTE_FILES_WITH_SPACES[1]).status,
            Status::FileNameInvalid
        );
        assert_eq!(
            complete_spy.find_item(REMOTE_FILES_WITH_SPACES[2]).status,
            Status::FileNameInvalid
        );
    } else {
        for f in REMOTE_FILES_WITH_SPACES {
            assert_eq!(
                complete_spy.find_item(&v(f)).status,
                Status::Success,
                "{f:?}"
            );
        }
    }
}

#[test]
fn test_create_file_with_trailing_spaces_remote_dont_get_renamed_automatically() {
    // On Windows we can't create files/folders with leading/trailing spaces locally. So, we have to fail those items. On other OSs - we just sync them down normally.
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);

    fake_folder.remote_modifier().mkdir("A");
    for f in REMOTE_FILES_WITH_SPACES {
        fake_folder.remote_modifier().insert(f, 64, b'W');
    }

    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    complete_spy.clear();

    assert!(fake_folder.sync_once());

    check_remote_files_with_spaces(&complete_spy);
}

#[test]
fn test_create_file_with_trailing_spaces_remote_get_renamed_manually() {
    // On Windows we can't create files/folders with leading/trailing spaces locally. So, we have to fail those items. On other OSs - we just sync them down normally.
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);

    let files_without_spaces = ["A/foo", "A/bar", "A/bla"];

    fake_folder.remote_modifier().mkdir("A");
    for f in REMOTE_FILES_WITH_SPACES {
        fake_folder.remote_modifier().insert(f, 64, b'W');
    }

    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    complete_spy.clear();

    assert!(fake_folder.sync_once());

    check_remote_files_with_spaces(&complete_spy);

    for (from, to) in REMOTE_FILES_WITH_SPACES.iter().zip(files_without_spaces) {
        fake_folder.remote_modifier().rename(from, to);
    }

    complete_spy.clear();

    assert!(fake_folder.sync_once());

    for f in files_without_spaces {
        assert_eq!(complete_spy.find_item(&v(f)).status, Status::Success, "{f}");
    }
}

// Dehydration via sync works
#[test]
fn test_sync_dehydration() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    setup_vfs(&mut fake_folder);

    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);

    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    //
    // Mark for dehydration and check
    //

    mark_for_dehydration(&fake_folder, "A/a1");

    mark_for_dehydration(&fake_folder, "A/a2");
    fake_folder.remote_modifier().append_byte("A/a2");
    // expect: normal dehydration

    mark_for_dehydration(&fake_folder, "B/b1");
    fake_folder.remote_modifier().remove("B/b1");
    // expect: local removal

    mark_for_dehydration(&fake_folder, "B/b2");
    fake_folder.remote_modifier().rename("B/b2", "B/b3");
    // expect: B/b2 is gone, B/b3 is NEW placeholder

    mark_for_dehydration(&fake_folder, "C/c1");
    fake_folder.local_modifier().append_byte("C/c1");
    // expect: no dehydration, upload of c1

    mark_for_dehydration(&fake_folder, "C/c2");
    fake_folder.local_modifier().append_byte("C/c2");
    fake_folder.remote_modifier().append_byte("C/c2");
    fake_folder.remote_modifier().append_byte("C/c2");
    // expect: no dehydration, conflict

    assert!(fake_folder.sync_once());

    let is_dehydrated =
        |ff: &FakeFolder, path: &str| -> bool { !local_has(ff, path) && local_has(ff, &v(path)) };
    let has_dehydrated_db_entries = |ff: &FakeFolder, path: &str| -> bool {
        let normal = db_record(ff, path);
        let suffix = db_record(ff, &v(path));
        !normal.is_valid() && suffix.is_valid() && suffix.item_type == ItemType::VirtualFile
    };

    assert!(is_dehydrated(&fake_folder, "A/a1"));
    assert!(has_dehydrated_db_entries(&fake_folder, "A/a1"));
    assert!(item_instruction(
        &complete_spy,
        &v("A/a1"),
        Instruction::Sync
    ));
    let a1 = complete_spy.find_item(&v("A/a1"));
    assert_eq!(a1.item_type, ItemType::VirtualFileDehydration);
    assert_eq!(a1.file, "A/a1");
    assert_eq!(a1.rename_target, v("A/a1"));
    assert!(is_dehydrated(&fake_folder, "A/a2"));
    assert!(has_dehydrated_db_entries(&fake_folder, "A/a2"));
    assert!(item_instruction(
        &complete_spy,
        &v("A/a2"),
        Instruction::Sync
    ));
    assert_eq!(
        complete_spy.find_item(&v("A/a2")).item_type,
        ItemType::VirtualFileDehydration
    );

    assert!(!local_has(&fake_folder, "B/b1"));
    assert!(!remote_has(&fake_folder, "B/b1"));
    assert!(item_instruction(&complete_spy, "B/b1", Instruction::Remove));

    assert!(!local_has(&fake_folder, "B/b2"));
    assert!(!remote_has(&fake_folder, "B/b2"));
    assert!(is_dehydrated(&fake_folder, "B/b3"));
    assert!(has_dehydrated_db_entries(&fake_folder, "B/b3"));
    assert!(item_instruction(&complete_spy, "B/b2", Instruction::Remove));
    assert!(item_instruction(
        &complete_spy,
        &v("B/b3"),
        Instruction::New
    ));

    assert_eq!(
        fake_folder
            .current_remote_state()
            .find("C/c1")
            .unwrap()
            .size,
        25
    );
    assert!(item_instruction(&complete_spy, "C/c1", Instruction::Sync));

    assert_eq!(
        fake_folder
            .current_remote_state()
            .find("C/c2")
            .unwrap()
            .size,
        26
    );
    assert!(item_instruction(
        &complete_spy,
        "C/c2",
        Instruction::Conflict
    ));
    complete_spy.clear();

    let expected_local_state = fake_folder.current_local_state();
    let expected_remote_state = fake_folder.current_remote_state();
    assert!(fake_folder.sync_once());
    assert_eq!(fake_folder.current_local_state(), expected_local_state);
    assert_eq!(fake_folder.current_remote_state(), expected_remote_state);
}

#[test]
fn test_wipe_virtual_suffix_files() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);

    // Create a suffix-vfs baseline

    {
        let mut r = fake_folder.remote_modifier();
        r.mkdir("A");
        r.mkdir("A/B");
        r.insert("f1", 64, b'W');
        r.insert("A/a1", 64, b'W');
        r.insert("A/a3", 64, b'W');
        r.insert("A/B/b1", 64, b'W');
    }
    {
        let l = fake_folder.local_modifier();
        l.mkdir("A");
        l.mkdir("A/B");
        l.insert("f2", 64, b'W');
        l.insert("A/a2", 64, b'W');
        l.insert("A/B/b2", 64, b'W');
    }

    assert!(fake_folder.sync_once());

    assert!(local_has(&fake_folder, &v("f1")));
    assert!(local_has(&fake_folder, &v("A/a1")));
    assert!(local_has(&fake_folder, &v("A/a3")));
    assert!(local_has(&fake_folder, &v("A/B/b1")));

    // Make local changes to a3
    fake_folder.local_modifier().remove(&v("A/a3"));
    fake_folder.local_modifier().insert(&v("A/a3"), 100, b'W');

    // Now wipe the virtuals

    let vfs = fake_folder.sync_engine().sync_options().vfs.clone();
    SyncEngine::wipe_virtual_files(&fake_folder.local_path(), fake_folder.sync_journal(), &*vfs);

    assert!(!local_has(&fake_folder, &v("f1")));
    assert!(!local_has(&fake_folder, &v("A/a1")));
    assert!(local_has(&fake_folder, &v("A/a3")));
    assert!(!local_has(&fake_folder, &v("A/B/b1")));

    fake_folder.switch_to_vfs(Rc::new(VfsOff::new()));
    assert!(fake_folder.sync_once());
    assert!(remote_has(&fake_folder, &v("A/a3"))); // regular upload
    assert_local_eq_remote(&fake_folder);
}

#[test]
fn test_new_virtuals() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);

    fake_folder.remote_modifier().mkdir("local");
    fake_folder.remote_modifier().mkdir("online");
    fake_folder.remote_modifier().mkdir("unspec");
    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);

    set_pin(&fake_folder, "local", PinState::AlwaysLocal);
    set_pin(&fake_folder, "online", PinState::OnlineOnly);
    set_pin(&fake_folder, "unspec", PinState::Unspecified);

    let insert_all = |ff: &FakeFolder, name: &str| {
        let mut r = ff.remote_modifier();
        for dir in ["", "online/", "local/", "unspec/"] {
            r.insert(&format!("{dir}{name}"), 64, b'W');
        }
    };

    // Test 1: root is Unspecified
    insert_all(&fake_folder, "file1");
    assert!(fake_folder.sync_once());

    assert!(local_has(&fake_folder, &v("file1")));
    assert!(local_has(&fake_folder, &v("online/file1")));
    assert!(local_has(&fake_folder, "local/file1"));
    assert!(local_has(&fake_folder, &v("unspec/file1")));

    // Test 2: change root to AlwaysLocal
    set_pin(&fake_folder, "", PinState::AlwaysLocal);

    insert_all(&fake_folder, "file2");
    assert!(fake_folder.sync_once());

    assert!(local_has(&fake_folder, "file2"));
    assert!(local_has(&fake_folder, &v("online/file2")));
    assert!(local_has(&fake_folder, "local/file2"));
    assert!(local_has(&fake_folder, &v("unspec/file2")));

    // root file1 was hydrated due to its new pin state
    assert!(local_has(&fake_folder, "file1"));

    // file1 is unchanged in the explicitly pinned subfolders
    assert!(local_has(&fake_folder, &v("online/file1")));
    assert!(local_has(&fake_folder, "local/file1"));
    assert!(local_has(&fake_folder, &v("unspec/file1")));

    // Test 3: change root to OnlineOnly
    set_pin(&fake_folder, "", PinState::OnlineOnly);

    insert_all(&fake_folder, "file3");
    assert!(fake_folder.sync_once());

    assert!(local_has(&fake_folder, &v("file3")));
    assert!(local_has(&fake_folder, &v("online/file3")));
    assert!(local_has(&fake_folder, "local/file3"));
    assert!(local_has(&fake_folder, &v("unspec/file3")));

    // root file1 was dehydrated due to its new pin state
    assert!(local_has(&fake_folder, &v("file1")));

    // file1 is unchanged in the explicitly pinned subfolders
    assert!(local_has(&fake_folder, &v("online/file1")));
    assert!(local_has(&fake_folder, "local/file1"));
    assert!(local_has(&fake_folder, &v("unspec/file1")));
}

// Check what happens if vfs-suffixed files exist on the server or locally
// while the file is hydrated
#[test]
fn test_suffix_files_while_local_hydrated() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());

    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    // suffixed files are happily synced with Vfs::Off
    {
        let mut r = fake_folder.remote_modifier();
        r.mkdir("A");
        r.insert(&v("A/test1"), 10, b'A');
        r.insert(&v("A/test2"), 20, b'A');
        r.insert(&v("A/file1"), 30, b'A');
        r.insert("A/file2", 40, b'A');
        r.insert(&v("A/file2"), 50, b'A');
        r.insert("A/file3", 60, b'A');
        r.insert(&v("A/file3"), 70, b'A');
        r.insert(&vv("A/file3"), 80, b'A');
        r.insert(&v("A/remote1"), 30, b'A');
        r.insert("A/remote2", 40, b'A');
        r.insert(&v("A/remote2"), 50, b'A');
        r.insert("A/remote3", 60, b'A');
        r.insert(&v("A/remote3"), 70, b'A');
        r.insert(&vv("A/remote3"), 80, b'A');
    }
    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);
    complete_spy.clear();

    // Enable suffix vfs
    setup_vfs(&mut fake_folder);

    let all_ignored = |spy: &ItemCompletedSpy, names: [&str; 4]| {
        for p in names {
            assert!(item_instruction(spy, p, Instruction::Ignore), "{p}");
        }
    };
    let files = [v("A/file1"), v("A/file2"), v("A/file3"), vv("A/file3")];
    let files = [
        files[0].as_str(),
        files[1].as_str(),
        files[2].as_str(),
        files[3].as_str(),
    ];

    // A simple sync removes the files that are now ignored (?)
    assert!(fake_folder.sync_once());
    all_ignored(&complete_spy, files);
    complete_spy.clear();

    // Add a real file where the suffixed file exists
    fake_folder.local_modifier().insert("A/test1", 11, b'A');
    fake_folder.remote_modifier().insert("A/test2", 21, b'A');
    assert!(fake_folder.sync_once());
    assert!(item_instruction(&complete_spy, "A/test1", Instruction::New));
    // this isn't fully good since some code requires size == 1 for placeholders
    // (when renaming placeholder to real file). But the alternative would mean
    // special casing this to allow CONFLICT at virtual file creation level. Ew.
    assert!(item_instruction(
        &complete_spy,
        &v("A/test2"),
        Instruction::UpdateMetadata
    ));
    complete_spy.clear();

    // Local changes of suffixed file do nothing
    for p in files {
        fake_folder.local_modifier().set_contents(p, b'B');
    }
    assert!(fake_folder.sync_once());
    all_ignored(&complete_spy, files);
    complete_spy.clear();

    // Remote changes don't do anything either
    for p in files {
        fake_folder.remote_modifier().set_contents(p, b'C');
    }
    assert!(fake_folder.sync_once());
    all_ignored(&complete_spy, files);
    complete_spy.clear();

    // Local removal: when not querying server
    for p in files {
        fake_folder.local_modifier().remove(p);
    }
    assert!(fake_folder.sync_once());
    for p in files {
        assert!(complete_spy.find_item(p).is_empty(), "{p}");
    }
    complete_spy.clear();

    // Local removal: when querying server
    fake_folder
        .remote_modifier()
        .set_contents(&v("A/file1"), b'D');
    assert!(fake_folder.sync_once());
    all_ignored(&complete_spy, files);
    complete_spy.clear();

    // Remote removal
    let remotes = [
        v("A/remote1"),
        v("A/remote2"),
        v("A/remote3"),
        vv("A/remote3"),
    ];
    let remotes = [
        remotes[0].as_str(),
        remotes[1].as_str(),
        remotes[2].as_str(),
        remotes[3].as_str(),
    ];
    for p in remotes {
        fake_folder.remote_modifier().remove(p);
    }
    assert!(fake_folder.sync_once());
    all_ignored(&complete_spy, remotes);
    complete_spy.clear();

    // New files with a suffix aren't propagated downwards in the first place
    fake_folder.remote_modifier().insert(&v("A/new1"), 64, b'W');
    assert!(fake_folder.sync_once());
    assert!(item_instruction(
        &complete_spy,
        &v("A/new1"),
        Instruction::Ignore
    ));
    assert!(remote_has(&fake_folder, &v("A/new1")));
    assert!(!local_has(&fake_folder, "A/new1"));
    assert!(!local_has(&fake_folder, &v("A/new1")));
    assert!(!local_has(&fake_folder, &vv("A/new1")));
    complete_spy.clear();
}

// Check what happens if vfs-suffixed files exist on the server or in the db
#[test]
fn test_extra_files_local_dehydrated() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);

    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    // create a bunch of local virtual files, in some instances
    // ignore remote files
    {
        let mut r = fake_folder.remote_modifier();
        r.mkdir("A");
        r.insert("A/file1", 30, b'A');
        r.insert("A/file2", 40, b'A');
        r.insert("A/file3", 60, b'A');
        r.insert(&v("A/file3"), 70, b'A');
        r.insert("A/file4", 80, b'A');
        r.insert(&v("A/file4"), 90, b'A');
        r.insert(&vv("A/file4"), 100, b'A');
        r.insert("A/file5", 110, b'A');
        r.insert("A/file6", 120, b'A');
    }
    assert!(fake_folder.sync_once());
    assert!(!local_has(&fake_folder, "A/file1"));
    assert!(local_has(&fake_folder, &v("A/file1")));
    assert!(!local_has(&fake_folder, "A/file2"));
    assert!(local_has(&fake_folder, &v("A/file2")));
    assert!(!local_has(&fake_folder, "A/file3"));
    assert!(local_has(&fake_folder, &v("A/file3")));
    assert!(!local_has(&fake_folder, "A/file4"));
    assert!(local_has(&fake_folder, &v("A/file4")));
    assert!(!local_has(&fake_folder, &vv("A/file4")));
    assert!(item_instruction(
        &complete_spy,
        &v("A/file1"),
        Instruction::New
    ));
    assert!(item_instruction(
        &complete_spy,
        &v("A/file2"),
        Instruction::New
    ));
    assert!(item_instruction(
        &complete_spy,
        &v("A/file3"),
        Instruction::Ignore
    ));
    assert!(item_instruction(
        &complete_spy,
        &v("A/file4"),
        Instruction::Ignore
    ));
    assert!(item_instruction(
        &complete_spy,
        &vv("A/file4"),
        Instruction::Ignore
    ));
    complete_spy.clear();

    // Create odd extra files locally and remotely
    fake_folder.local_modifier().insert("A/file1", 10, b'A');
    fake_folder
        .local_modifier()
        .insert(&vv("A/file2"), 10, b'A');
    fake_folder
        .remote_modifier()
        .insert(&v("A/file5"), 10, b'A');
    fake_folder.local_modifier().insert("A/file6", 10, b'A');
    fake_folder
        .remote_modifier()
        .insert(&v("A/file6"), 10, b'A');
    assert!(fake_folder.sync_once());
    assert!(item_instruction(
        &complete_spy,
        "A/file1",
        Instruction::Conflict
    ));
    assert!(item_instruction(
        &complete_spy,
        &v("A/file1"),
        Instruction::Remove
    )); // it's now a pointless real virtual file
    assert!(item_instruction(
        &complete_spy,
        &vv("A/file2"),
        Instruction::Ignore
    ));
    assert!(item_instruction(
        &complete_spy,
        &v("A/file5"),
        Instruction::Ignore
    ));
    assert!(item_instruction(
        &complete_spy,
        "A/file6",
        Instruction::Conflict
    ));
    assert!(item_instruction(
        &complete_spy,
        &v("A/file6"),
        Instruction::Ignore
    ));
    complete_spy.clear();
}

#[test]
fn test_availability() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    let vfs = setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);

    {
        let mut r = fake_folder.remote_modifier();
        r.mkdir("local");
        r.mkdir("local/sub");
        r.mkdir("online");
        r.mkdir("online/sub");
        r.mkdir("unspec");
    }
    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);

    set_pin(&fake_folder, "local", PinState::AlwaysLocal);
    set_pin(&fake_folder, "online", PinState::OnlineOnly);
    set_pin(&fake_folder, "unspec", PinState::Unspecified);

    {
        let mut r = fake_folder.remote_modifier();
        for p in [
            "file1",
            "online/file1",
            "online/file2",
            "local/file1",
            "local/file2",
            "unspec/file1",
        ] {
            r.insert(p, 64, b'W');
        }
    }
    assert!(fake_folder.sync_once());

    let availability =
        |path: &str| vfs.availability(path, AvailabilityRecursivity::RecursiveAvailability);
    use VfsItemAvailability as A;

    // root is unspecified
    assert_eq!(availability(&v("file1")), Ok(A::AllDehydrated));
    assert_eq!(availability("local"), Ok(A::AlwaysLocal));
    assert_eq!(availability("local/file1"), Ok(A::AlwaysLocal));
    assert_eq!(availability("online"), Ok(A::OnlineOnly));
    assert_eq!(availability(&v("online/file1")), Ok(A::OnlineOnly));
    assert_eq!(availability("unspec"), Ok(A::AllDehydrated));
    assert_eq!(availability(&v("unspec/file1")), Ok(A::AllDehydrated));

    // Subitem pin states can ruin "pure" availabilities
    set_pin(&fake_folder, "local/sub", PinState::OnlineOnly);
    assert_eq!(availability("local"), Ok(A::AllHydrated));
    set_pin(&fake_folder, "online/sub", PinState::Unspecified);
    assert_eq!(availability("online"), Ok(A::AllDehydrated));

    trigger_download(&fake_folder, "unspec/file1");
    set_pin(&fake_folder, "local/file2", PinState::OnlineOnly);
    set_pin(&fake_folder, &v("online/file2"), PinState::AlwaysLocal);
    assert!(fake_folder.sync_once());

    assert_eq!(availability("unspec"), Ok(A::AllHydrated));
    assert_eq!(availability("local"), Ok(A::Mixed));
    assert_eq!(availability("online"), Ok(A::Mixed));

    assert!(vfs.set_pin_state("local", PinState::AlwaysLocal));
    assert!(vfs.set_pin_state("online", PinState::OnlineOnly));
    assert!(fake_folder.sync_once());

    assert_eq!(availability("online"), Ok(A::OnlineOnly));
    assert_eq!(availability("local"), Ok(A::AlwaysLocal));

    let r = availability("nonexistent");
    assert_eq!(r, Err(AvailabilityError::NoSuchItem));
}

#[test]
fn test_pin_state_locals() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    let vfs = setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);

    fake_folder.remote_modifier().mkdir("local");
    fake_folder.remote_modifier().mkdir("online");
    fake_folder.remote_modifier().mkdir("unspec");
    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);

    set_pin(&fake_folder, "local", PinState::AlwaysLocal);
    set_pin(&fake_folder, "online", PinState::OnlineOnly);
    set_pin(&fake_folder, "unspec", PinState::Unspecified);

    for p in [
        "file1",
        "online/file1",
        "online/file2",
        "local/file1",
        "unspec/file1",
    ] {
        fake_folder.local_modifier().insert(p, 64, b'W');
    }
    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);

    let pin = |path: &str| vfs.pin_state(path).expect("pin state");

    // root is unspecified
    assert_eq!(pin(&v("file1")), PinState::Unspecified);
    assert_eq!(pin("local/file1"), PinState::AlwaysLocal);
    assert_eq!(pin("online/file1"), PinState::Unspecified);
    assert_eq!(pin("unspec/file1"), PinState::Unspecified);

    // Sync again: bad pin states of new local files usually take effect on second sync
    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);

    // When a file in an online-only folder is renamed, it retains its pin
    fake_folder
        .local_modifier()
        .rename("online/file1", "online/file1rename");
    fake_folder
        .remote_modifier()
        .rename("online/file2", "online/file2rename");
    assert!(fake_folder.sync_once());
    assert_eq!(pin("online/file1rename"), PinState::Unspecified);
    assert_eq!(pin("online/file2rename"), PinState::Unspecified);

    // When a folder is renamed, the pin states inside should be retained
    fake_folder
        .local_modifier()
        .rename("online", "onlinerenamed1");
    assert!(fake_folder.sync_once());
    assert_eq!(pin("onlinerenamed1"), PinState::OnlineOnly);
    assert_eq!(pin("onlinerenamed1/file1rename"), PinState::Unspecified);

    fake_folder
        .remote_modifier()
        .rename("onlinerenamed1", "onlinerenamed2");
    assert!(fake_folder.sync_once());
    assert_eq!(pin("onlinerenamed2"), PinState::OnlineOnly);
    assert_eq!(pin("onlinerenamed2/file1rename"), PinState::Unspecified);

    assert_local_eq_remote(&fake_folder);

    // When a file is deleted and later a new file has the same name, the old pin
    // state isn't preserved.
    assert_eq!(pin("onlinerenamed2/file1rename"), PinState::Unspecified);
    fake_folder
        .remote_modifier()
        .remove("onlinerenamed2/file1rename");
    assert!(fake_folder.sync_once());
    assert_eq!(pin("onlinerenamed2/file1rename"), PinState::OnlineOnly);
    fake_folder
        .remote_modifier()
        .insert("onlinerenamed2/file1rename", 64, b'W');
    assert!(fake_folder.sync_once());
    assert_eq!(pin("onlinerenamed2/file1rename"), PinState::OnlineOnly);
    assert_eq!(pin(&v("onlinerenamed2/file1rename")), PinState::OnlineOnly);

    // When a file is hydrated or dehydrated due to pin state it retains its pin state
    assert!(vfs.set_pin_state(&v("onlinerenamed2/file1rename"), PinState::AlwaysLocal));
    assert!(fake_folder.sync_once());
    assert!(local_has(&fake_folder, "onlinerenamed2/file1rename"));
    assert_eq!(pin("onlinerenamed2/file1rename"), PinState::AlwaysLocal);

    assert!(vfs.set_pin_state("onlinerenamed2", PinState::Unspecified));
    assert!(vfs.set_pin_state("onlinerenamed2/file1rename", PinState::OnlineOnly));
    assert!(fake_folder.sync_once());
    assert!(local_has(&fake_folder, &v("onlinerenamed2/file1rename")));
    assert_eq!(pin(&v("onlinerenamed2/file1rename")), PinState::OnlineOnly);
}

#[test]
fn test_incompatible_pins() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    let vfs = setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);

    fake_folder.remote_modifier().mkdir("local");
    fake_folder.remote_modifier().mkdir("online");
    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);

    set_pin(&fake_folder, "local", PinState::AlwaysLocal);
    set_pin(&fake_folder, "online", PinState::OnlineOnly);

    fake_folder.local_modifier().insert("local/file1", 64, b'W');
    fake_folder
        .local_modifier()
        .insert("online/file1", 64, b'W');
    assert!(fake_folder.sync_once());

    mark_for_dehydration(&fake_folder, "local/file1");
    trigger_download(&fake_folder, "online/file1");

    // the sync sets the changed files pin states to unspecified
    assert!(fake_folder.sync_once());

    assert!(local_has(&fake_folder, "online/file1"));
    assert!(local_has(&fake_folder, &v("local/file1")));
    assert_eq!(vfs.pin_state("online/file1"), Some(PinState::Unspecified));
    assert_eq!(
        vfs.pin_state(&v("local/file1")),
        Some(PinState::Unspecified)
    );

    // no change on another sync
    assert!(fake_folder.sync_once());
    assert!(local_has(&fake_folder, "online/file1"));
    assert!(local_has(&fake_folder, &v("local/file1")));
}

#[test]
fn test_place_holder_exist() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    fake_folder.remote_modifier().insert(&v("A/a1"), 111, b'W');
    fake_folder
        .remote_modifier()
        .insert(&v("A/hello"), 222, b'W');
    assert!(fake_folder.sync_once());
    let vfs = setup_vfs(&mut fake_folder);

    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);
    assert!(item_instruction(
        &complete_spy,
        &v("A/a1"),
        Instruction::Ignore
    ));
    assert!(item_instruction(
        &complete_spy,
        &v("A/hello"),
        Instruction::Ignore
    ));

    fake_folder.remote_modifier().insert(&v("A/a2"), 64, b'W');
    fake_folder.remote_modifier().insert("A/hello", 12, b'W');
    fake_folder.local_modifier().insert(&v("A/igno"), 123, b'W');
    complete_spy.clear();
    assert!(fake_folder.sync_once());
    assert!(item_instruction(
        &complete_spy,
        &v("A/a1"),
        Instruction::Ignore
    ));
    assert!(item_instruction(
        &complete_spy,
        &v("A/igno"),
        Instruction::Ignore
    ));

    let local_size = |ff: &FakeFolder, p: &str| ff.current_local_state().find(p).unwrap().size;
    let same_both_sides = |ff: &FakeFolder, p: &str| {
        assert_eq!(
            ff.current_local_state().find(p).cloned(),
            ff.current_remote_state().find(p).cloned(),
            "{p}"
        );
    };

    // verify that the files are still present
    assert_eq!(local_size(&fake_folder, &v("A/hello")), 222);
    same_both_sides(&fake_folder, &v("A/hello"));
    assert_eq!(local_size(&fake_folder, &v("A/igno")), 123);

    complete_spy.clear();
    // Dehydrate
    assert!(vfs.set_pin_state("", PinState::OnlineOnly));
    assert!(!fake_folder.sync_once());

    assert!(item_instruction(
        &complete_spy,
        &v("A/igno"),
        Instruction::Ignore
    ));
    // verify that the files are still present
    assert_eq!(local_size(&fake_folder, &v("A/a1")), 111);
    assert_eq!(local_size(&fake_folder, &v("A/hello")), 222);
    same_both_sides(&fake_folder, &v("A/hello"));
    same_both_sides(&fake_folder, "A/a1");
    assert_eq!(local_size(&fake_folder, &v("A/igno")), 123);

    // Now disable vfs and check that all files are still there
    complete_spy.clear();
    SyncEngine::wipe_virtual_files(&fake_folder.local_path(), fake_folder.sync_journal(), &*vfs);
    fake_folder.switch_to_vfs(Rc::new(VfsOff::new()));
    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);
    assert_eq!(local_size(&fake_folder, &v("A/a1")), 111);
    assert_eq!(local_size(&fake_folder, "A/hello"), 12);
    assert_eq!(local_size(&fake_folder, &v("A/hello")), 222);
    assert_eq!(local_size(&fake_folder, &v("A/igno")), 123);
}

#[test]
fn test_update_metadata_error_management() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);

    // Existing files are propagated just fine in both directions
    fake_folder.remote_modifier().mkdir("aaa");
    fake_folder.remote_modifier().mkdir("aaa/subfolder");
    fake_folder
        .remote_modifier()
        .insert("aaa/subfolder/bar", 64, b'W');
    assert!(fake_folder.sync_once());

    // New files on the remote create virtual files
    fake_folder
        .remote_modifier()
        .set_mod_time("aaa/subfolder/bar", from_secs(0));
    assert!(!fake_folder.sync_once());

    assert!(!fake_folder.sync_once());
}

#[test]
fn test_invalid_future_mtime_recovery() {
    const FUTURE_MTIME: i64 = 0xFFFF_FFFF;
    const CURRENT_MTIME: i64 = 1_646_057_277;

    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);

    let files = [
        "foo",
        "bar",
        "subfolder/foo",
        "subfolder/bar",
        "aaa/subfolder/foo",
        "aaa/subfolder/bar",
    ];

    {
        let mut r = fake_folder.remote_modifier();
        r.insert(files[0], 64, b'W');
        r.insert(files[1], 64, b'W');
        r.mkdir("subfolder");
        r.insert(files[2], 64, b'W');
        r.insert(files[3], 64, b'W');
        r.mkdir("aaa");
        r.mkdir("aaa/subfolder");
        r.insert(files[4], 64, b'W');
        r.insert(files[5], 64, b'W');
    }

    assert!(fake_folder.sync_once());

    for f in files {
        fake_folder
            .remote_modifier()
            .set_mod_time_keep_etag(f, from_secs(CURRENT_MTIME));
    }
    for f in files {
        fake_folder
            .local_modifier()
            .set_mod_time(&v(f), from_secs(FUTURE_MTIME));
    }

    assert!(fake_folder.sync_once());

    assert!(fake_folder.sync_once());
}

#[test]
fn test_invalid_mtime_local_discovery() {
    const INVALID_MTIME1: i64 = 0;
    const INVALID_MTIME2: i64 = 0xFFFF_FFFF;
    const CURRENT_MTIME: i64 = 1_646_057_277;

    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);
    // QSignalSpy statusSpy(&syncFileStatusTracker(), &SyncFileStatusTracker::fileStatusChanged)
    let status_spy: Rc<RefCell<Vec<(String, SyncFileStatus)>>> = Rc::default();
    {
        let s = status_spy.clone();
        fake_folder
            .sync_engine()
            .sync_file_status_tracker()
            .borrow_mut()
            .connect_file_status_changed(Box::new(move |path, status| {
                s.borrow_mut().push((path.to_owned(), status));
            }));
    }

    let foo_file_root_folder = "foo";
    let bar_file_root_folder = "bar";
    let foo_file_sub_folder = "subfolder/foo";
    let bar_file_sub_folder = "subfolder/bar";
    let foo_file_aaa_sub_folder = "aaa/subfolder/foo";
    let bar_file_aaa_sub_folder = "aaa/subfolder/bar";

    let file = format!("{}{bar_file_aaa_sub_folder}", fake_folder.local_path());
    let check_status = {
        let status_spy = status_spy.clone();
        move || -> SyncFileStatusTag {
            // Start from the end to get the latest status
            status_spy
                .borrow()
                .iter()
                .rev()
                .find(|(p, _)| *p == file)
                .map(|(_, st)| st.tag())
                .unwrap_or_default()
        }
    };

    let last_modified = |ff: &FakeFolder, path: &str| -> i64 {
        mtime_secs(ff.current_local_state().find(path).unwrap().last_modified)
    };

    // `scheduleSync(); execUntilBeforePropagation(); <check>; execUntilFinished();`:
    // the check runs in the aboutToPropagate callback (see
    // testsyncfilestatustracker.rs).
    let sync_checking_status_before_propagation = |ff: &mut FakeFolder| {
        let seen = Rc::new(RefCell::new(None));
        let s = seen.clone();
        let check = check_status.clone();
        ff.sync_engine().callbacks().about_to_propagate = Some(Box::new(move |_| {
            *s.borrow_mut() = Some(check());
        }));
        ff.sync_once();
        ff.sync_engine().callbacks().about_to_propagate = None;
        let seen = *seen.borrow();
        seen
    };

    {
        let l = fake_folder.local_modifier();
        l.insert(foo_file_root_folder, 64, b'W');
        l.insert(bar_file_root_folder, 64, b'W');
        l.mkdir("subfolder");
        l.insert(foo_file_sub_folder, 64, b'W');
        l.insert(bar_file_sub_folder, 64, b'W');
        l.mkdir("aaa");
        l.mkdir("aaa/subfolder");
        l.insert(foo_file_aaa_sub_folder, 64, b'W');
        l.insert(bar_file_aaa_sub_folder, 64, b'W');
        l.set_mod_time(bar_file_aaa_sub_folder, from_secs(INVALID_MTIME1));
    }

    assert_eq!(
        sync_checking_status_before_propagation(&mut fake_folder),
        Some(SyncFileStatusTag::StatusSync)
    );

    // ensure mtime has changed after the sync
    assert!(last_modified(&fake_folder, bar_file_aaa_sub_folder) > CURRENT_MTIME);

    fake_folder
        .local_modifier()
        .set_mod_time(bar_file_aaa_sub_folder, from_secs(CURRENT_MTIME));

    assert!(fake_folder.sync_once());

    // ensure mtime is now CURRENT_MTIME
    assert_eq!(
        last_modified(&fake_folder, bar_file_aaa_sub_folder),
        CURRENT_MTIME
    );

    fake_folder
        .local_modifier()
        .append_byte(bar_file_aaa_sub_folder);
    fake_folder
        .local_modifier()
        .set_mod_time(bar_file_aaa_sub_folder, from_secs(INVALID_MTIME1));

    assert_eq!(
        sync_checking_status_before_propagation(&mut fake_folder),
        Some(SyncFileStatusTag::StatusSync)
    );

    // ensure mtime has changed after the sync
    assert!(last_modified(&fake_folder, bar_file_aaa_sub_folder) > CURRENT_MTIME);

    fake_folder
        .local_modifier()
        .set_mod_time(bar_file_aaa_sub_folder, from_secs(CURRENT_MTIME));

    assert!(fake_folder.sync_once());

    fake_folder
        .local_modifier()
        .append_byte(bar_file_aaa_sub_folder);
    fake_folder
        .local_modifier()
        .set_mod_time(bar_file_aaa_sub_folder, from_secs(INVALID_MTIME2));

    // the server only considers an mtime of 0-86400 (1d) as invalid, so this is fine
    // see also: apps/dav/lib/Connector/Sabre/MtimeSanitizer.php
    // (Upstream checks the mtime between execUntilBeforePropagation and
    // execUntilFinished; nothing touches the file before the propagation.)
    assert_eq!(
        last_modified(&fake_folder, bar_file_aaa_sub_folder),
        INVALID_MTIME2
    );
    assert_eq!(
        sync_checking_status_before_propagation(&mut fake_folder),
        Some(SyncFileStatusTag::StatusSync)
    );
}

const SHOULD_HAVE_CASE_CLASH_CONFLICT: bool = !cfg!(target_os = "linux");

fn expected_conflicts() -> usize {
    usize::from(SHOULD_HAVE_CASE_CLASH_CONFLICT)
}

fn sync_with_db_and_filesystem(fake_folder: &mut FakeFolder) {
    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());
}

#[test]
fn test_server_case_clash_create_conflict() {
    let test_lower_case_file = "test";
    let test_upper_case_file = "TEST";

    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);

    fake_folder
        .remote_modifier()
        .insert("otherFile.txt", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert(test_lower_case_file, 64, b'W');
    fake_folder
        .remote_modifier()
        .insert(test_upper_case_file, 64, b'W');

    sync_with_db_and_filesystem(&mut fake_folder);

    let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
    assert_eq!(conflicts.len(), expected_conflicts());
    let has_conflict = expect_conflict(&fake_folder.current_local_state(), test_lower_case_file);
    assert_eq!(has_conflict, SHOULD_HAVE_CASE_CLASH_CONFLICT);

    sync_with_db_and_filesystem(&mut fake_folder);

    let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
    assert_eq!(conflicts.len(), expected_conflicts());
}

#[test]
fn test_server_sub_folder_case_clash_create_conflict() {
    let test_lower_case_file = "a/b/test";
    let test_upper_case_file = "a/b/TEST";

    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);

    fake_folder.remote_modifier().mkdir("a");
    fake_folder.remote_modifier().mkdir("a/b");
    fake_folder
        .remote_modifier()
        .insert("a/b/otherFile.txt", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert(test_lower_case_file, 64, b'W');
    fake_folder
        .remote_modifier()
        .insert(test_upper_case_file, 64, b'W');

    sync_with_db_and_filesystem(&mut fake_folder);

    let folder = fake_folder
        .current_local_state()
        .find("a/b")
        .unwrap()
        .clone();
    let conflicts = find_case_clash_conflicts(&folder);
    assert_eq!(conflicts.len(), expected_conflicts());
    let has_conflict = expect_conflict(&fake_folder.current_local_state(), test_lower_case_file);
    assert_eq!(has_conflict, SHOULD_HAVE_CASE_CLASH_CONFLICT);

    sync_with_db_and_filesystem(&mut fake_folder);

    let conflicts =
        find_case_clash_conflicts(fake_folder.current_local_state().find("a/b").unwrap());
    assert_eq!(conflicts.len(), expected_conflicts());
}

#[test]
fn test_server_case_clash_create_conflict_on_move() {
    let test_lower_case_file = "test";
    let test_upper_case_file = "TEST2";
    let test_upper_case_file_after_move = "TEST";

    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);

    fake_folder
        .remote_modifier()
        .insert("otherFile.txt", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert(test_lower_case_file, 64, b'W');
    fake_folder
        .remote_modifier()
        .insert(test_upper_case_file, 64, b'W');

    sync_with_db_and_filesystem(&mut fake_folder);

    let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
    assert_eq!(conflicts.len(), 0);
    let has_conflict = expect_conflict(&fake_folder.current_local_state(), test_lower_case_file);
    assert!(!has_conflict);

    fake_folder
        .remote_modifier()
        .rename(test_upper_case_file, test_upper_case_file_after_move);

    sync_with_db_and_filesystem(&mut fake_folder);

    let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
    assert_eq!(conflicts.len(), expected_conflicts());
    let has_conflict_after_move = expect_conflict(
        &fake_folder.current_local_state(),
        test_upper_case_file_after_move,
    );
    assert_eq!(has_conflict_after_move, SHOULD_HAVE_CASE_CLASH_CONFLICT);

    sync_with_db_and_filesystem(&mut fake_folder);

    let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
    assert_eq!(conflicts.len(), expected_conflicts());
}

#[test]
fn test_server_sub_folder_case_clash_create_conflict_on_move() {
    let test_lower_case_file = "a/b/test";
    let test_upper_case_file = "a/b/TEST2";
    let test_upper_case_file_after_move = "a/b/TEST";

    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);

    fake_folder.remote_modifier().mkdir("a");
    fake_folder.remote_modifier().mkdir("a/b");
    fake_folder
        .remote_modifier()
        .insert("a/b/otherFile.txt", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert(test_lower_case_file, 64, b'W');
    fake_folder
        .remote_modifier()
        .insert(test_upper_case_file, 64, b'W');

    sync_with_db_and_filesystem(&mut fake_folder);

    let conflicts =
        find_case_clash_conflicts(fake_folder.current_local_state().find("a/b").unwrap());
    assert_eq!(conflicts.len(), 0);
    let has_conflict = expect_conflict(&fake_folder.current_local_state(), test_lower_case_file);
    assert!(!has_conflict);

    fake_folder
        .remote_modifier()
        .rename(test_upper_case_file, test_upper_case_file_after_move);

    sync_with_db_and_filesystem(&mut fake_folder);

    let conflicts =
        find_case_clash_conflicts(fake_folder.current_local_state().find("a/b").unwrap());
    assert_eq!(conflicts.len(), expected_conflicts());
    let has_conflict_after_move = expect_conflict(
        &fake_folder.current_local_state(),
        test_upper_case_file_after_move,
    );
    assert_eq!(has_conflict_after_move, SHOULD_HAVE_CASE_CLASH_CONFLICT);

    sync_with_db_and_filesystem(&mut fake_folder);

    let conflicts =
        find_case_clash_conflicts(fake_folder.current_local_state().find("a/b").unwrap());
    assert_eq!(conflicts.len(), expected_conflicts());
}

#[test]
fn test_data_finger_print() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);

    fake_folder.remote_modifier().mkdir("a");
    fake_folder.remote_modifier().mkdir("a/b");
    fake_folder.remote_modifier().mkdir("a/b/d");
    fake_folder
        .remote_modifier()
        .insert("a/b/otherFile.txt", 64, b'W');

    //Server support finger print, but none is set.
    fake_folder.remote_modifier().extra_dav_properties =
        "<oc:data-fingerprint></oc:data-fingerprint>".to_owned();

    sync_with_db_and_filesystem(&mut fake_folder);

    fake_folder.remote_modifier().remove("a/b/otherFile.txt");
    fake_folder.remote_modifier().remove("a/b/d");
    fake_folder.remote_modifier().extra_dav_properties =
        "<oc:data-fingerprint>initial_finger_print</oc:data-fingerprint>".to_owned();

    sync_with_db_and_filesystem(&mut fake_folder);

    assert_local_eq_remote(&fake_folder);
}

#[test]
fn test_lock_file_locked_file_read_only_after_sync() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);

    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    fake_folder.remote_modifier().mkdir("A");
    fake_folder.remote_modifier().insert("A/a1", 64, b'W');

    complete_spy.clear();
    assert!(fake_folder.sync_once());

    assert_eq!(
        complete_spy.find_item(&v("A/a1")).locked,
        LockStatus::UnlockedItem
    );
    let file_record_before = db_record(&fake_folder, &v("A/a1"));
    assert!(file_record_before.is_valid());
    assert!(!file_record_before.lockstate.locked);

    let local_file = format!("{}{}", fake_folder.local_path(), v("A/a1"));
    let is_writable = |p: &str| !std::fs::metadata(p).unwrap().permissions().readonly();
    assert!(is_writable(&local_file));

    let now = mtime_secs(SystemTime::now());
    fake_folder.remote_modifier().modify_lock_state(
        "A/a1",
        LockChange {
            lock_state: LockState::FileLocked,
            lock_type: 1,
            lock_owner: "Nextcloud Office".to_owned(),
            lock_owner_id: String::new(),
            lock_editor_id: "richdocuments".to_owned(),
            lock_time: now as u64,
            lock_timeout: 1226,
        },
    );
    fake_folder
        .remote_modifier()
        .set_mod_time_keep_etag("A/a1", SystemTime::now());
    fake_folder.remote_modifier().append_byte("A/a1");

    complete_spy.clear();
    assert!(fake_folder.sync_once());

    assert_eq!(
        complete_spy.find_item(&v("A/a1")).locked,
        LockStatus::LockedItem
    );
    let file_record_locked = db_record(&fake_folder, &v("A/a1"));
    assert!(file_record_locked.is_valid());
    assert!(file_record_locked.lockstate.locked);

    assert!(!is_writable(&local_file));
}
