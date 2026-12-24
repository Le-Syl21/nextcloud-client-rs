// SPDX-FileCopyrightText: 2021 Nextcloud GmbH and Nextcloud contributors
// SPDX-FileCopyrightText: 2020 ownCloud, Inc.
// SPDX-License-Identifier: CC0-1.0
//
// This software is in the public domain, furnished "as is", without technical
// support, and with no warranty, express or implied, as to its usefulness for
// any purpose.
//
// Port of upstream test/testsynccfapi.cpp (nextcloud/desktop v34.0.5): the
// Windows Cloud Files virtual files, on the real API (Windows only).
//
// Upstream ends twelve of these tests at a `QEXPECT_FAIL(..., Abort)`
// ("folders on-demand breaks existing tests"): the check after it fails and
// the test stops there. The ports assert that the check fails, then stop.

#![cfg(windows)]

mod common;

use std::rc::Rc;

use nc_journal::csync::ItemType;
use nc_journal::journal::SyncJournalFileRecord;
use nc_platform::cfapi::{self, SetPinRecurseMode};
use nc_sync::Instruction;
use nc_sync::discovery::LocalDiscoveryStyle;
use nc_sync::vfs::{PinState, Vfs, VfsMode, create_vfs_from_plugin};
use nc_testutils::{FakeFolder, FileInfo, FileModifier, ItemCompletedSpy, from_secs};

fn to_cf(state: PinState) -> cfapi::PinState {
    match state {
        PinState::Inherited => cfapi::PinState::Inherited,
        PinState::AlwaysLocal => cfapi::PinState::AlwaysLocal,
        PinState::OnlineOnly => cfapi::PinState::OnlineOnly,
        PinState::Unspecified => cfapi::PinState::Unspecified,
        PinState::Excluded => cfapi::PinState::Excluded,
    }
}

/// `setPinState(path, state, mode)`.
fn set_pin_state(path: &str, state: PinState, mode: SetPinRecurseMode) {
    assert!(matches!(
        mode,
        SetPinRecurseMode::Recurse | SetPinRecurseMode::NoRecurse
    ));
    // Something else (a virus scanner) may hold a file just written.
    let opened = (0..30).any(|i| {
        if i > 0 {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        cfapi::handle_for_path(path).is_some()
    });
    assert!(opened, "{path} stays locked");
    assert!(cfapi::set_pin_state(path, to_cf(state), mode).is_ok());
    if mode == SetPinRecurseMode::NoRecurse {
        assert!(
            cfapi::set_pin_state(
                path,
                cfapi::PinState::Inherited,
                SetPinRecurseMode::ChildrenOnly
            )
            .is_ok()
        );
    }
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

fn local(folder: &FakeFolder, path: &str) -> String {
    format!("{}{path}", folder.local_path())
}

fn exists(folder: &FakeFolder, path: &str) -> bool {
    std::fs::symlink_metadata(local(folder, path)).is_ok()
}

fn size(folder: &FakeFolder, path: &str) -> u64 {
    std::fs::metadata(local(folder, path)).map_or(0, |m| m.len())
}

/// `CFVERIFY_VIRTUAL(folder, path)` as a boolean.
fn is_virtual(folder: &FakeFolder, path: &str) -> bool {
    exists(folder, path)
        && cfapi::is_sparse_file(&local(folder, path))
        && db_record(folder, path).is_valid()
        && db_record(folder, path).item_type == ItemType::VirtualFile
}

/// `CFVERIFY_NONVIRTUAL(folder, path)` as a boolean.
fn is_non_virtual(folder: &FakeFolder, path: &str) -> bool {
    exists(folder, path)
        && !cfapi::is_sparse_file(&local(folder, path))
        && db_record(folder, path).is_valid()
        && db_record(folder, path).item_type == ItemType::File
}

/// `setupVfs(folder)`.
fn setup_vfs(folder: &mut FakeFolder) -> Rc<dyn Vfs> {
    let cfapi_vfs = create_vfs_from_plugin(VfsMode::WindowsCfApi).expect("the cfapi plugin");
    folder.switch_to_vfs(cfapi_vfs.clone());
    set_pin_state(
        &folder.local_path(),
        PinState::Unspecified,
        SetPinRecurseMode::NoRecurse,
    );
    cfapi_vfs
}

/// `CopyFile(from, to, false)`.
fn copy_file(folder: &FakeFolder, from: &str, to: &str) {
    std::fs::copy(local(folder, from), local(folder, to)).unwrap();
}

#[test]
fn test_virtual_file_lifecycle() {
    for do_local_discovery in [true, false] {
        let mut fake_folder = FakeFolder::new(FileInfo::default());
        setup_vfs(&mut fake_folder);
        assert_eq!(
            fake_folder.current_local_state(),
            fake_folder.current_remote_state()
        );
        let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
        complete_spy.clear();
        if !do_local_discovery {
            fake_folder
                .sync_engine()
                .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
        }

        // Create a virtual file for a new remote file
        fake_folder.remote_modifier().mkdir("A");
        fake_folder.remote_modifier().insert("A/a1", 64, b'W');
        let some_date = from_secs(459_997_382);
        fake_folder
            .remote_modifier()
            .set_mod_time("A/a1", some_date);
        assert!(fake_folder.sync_once());
        // QEXPECT_FAIL("", "folders on-demand breaks existing tests", Abort)
        assert!(!is_virtual(&fake_folder, "A/a1"));
    }
}

#[test]
fn test_replace_file_by_identical_file() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    let vfs = setup_vfs(&mut fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    // Create a new local (non-placeholder) file
    fake_folder.local_modifier().insert("file0", 64, b'W');
    fake_folder.local_modifier().insert("file1", 64, b'W');
    copy_file(&fake_folder, "file1", "file2");
    assert!(vfs.pin_state("file0").is_none());
    assert!(vfs.pin_state("file1").is_none());
    assert!(vfs.pin_state("file2").is_none());

    // Sync the files: files should be converted to placeholder files
    assert!(fake_folder.sync_once());
    assert!(vfs.pin_state("file0").is_some());
    assert!(vfs.pin_state("file1").is_some());
    assert!(vfs.pin_state("file2").is_some());

    // Sync again to ensure items are fully synced, otherwise test may succeed due to those pending changes.
    assert!(fake_folder.sync_once());
    complete_spy.clear();
    assert!(fake_folder.sync_once());
    assert!(complete_spy.is_empty());

    // Replace file1 by identical file2: Windows will convert file1 to a regular (non-placeholder) file again.
    copy_file(&fake_folder, "file2", "file1");
    assert!(vfs.pin_state("file0").is_some());
    assert!(vfs.pin_state("file1").is_none());
    assert!(vfs.pin_state("file2").is_some());

    // Sync again: file should be correctly converted to placeholders
    assert!(fake_folder.sync_once());
    assert!(vfs.pin_state("file0").is_some());
    assert!(vfs.pin_state("file1").is_some());
    assert!(vfs.pin_state("file2").is_some());
}

#[test]
fn test_replace_online_only_file() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    let vfs = setup_vfs(&mut fake_folder);

    // Create a new local (non-placeholder) file
    fake_folder.local_modifier().insert("file", 64, b'W');
    assert!(vfs.pin_state("file").is_none());

    copy_file(&fake_folder, "file", "file1");

    // Sync the files: files should be converted to placeholder files
    assert!(fake_folder.sync_once());
    assert!(vfs.pin_state("file").is_some());

    // Convert to Online Only
    set_pin_state(
        &local(&fake_folder, "file"),
        PinState::OnlineOnly,
        SetPinRecurseMode::Recurse,
    );

    assert!(fake_folder.sync_once());
    assert_eq!(vfs.pin_state("file"), Some(PinState::OnlineOnly));
    assert!(is_virtual(&fake_folder, "file"));

    // Replace the file
    copy_file(&fake_folder, "file1", "file");

    // Sync again: file should be correctly dehydrated again without error.
    assert!(fake_folder.sync_once());
    assert!(vfs.pin_state("file").is_some());
    assert_eq!(vfs.pin_state("file"), Some(PinState::OnlineOnly));
    assert!(is_virtual(&fake_folder, "file"));
}

#[test]
fn test_with_normal_sync() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    setup_vfs(&mut fake_folder);
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    // No effect sync
    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
    complete_spy.clear();

    // Existing files are propagated just fine in both directions
    fake_folder.local_modifier().append_byte("A/a1");
    fake_folder.local_modifier().insert("A/a3", 64, b'W');
    fake_folder.remote_modifier().append_byte("A/a2");
    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
    complete_spy.clear();

    // New files on the remote create virtual files
    fake_folder.remote_modifier().insert("A/new", 42, b'W');
    assert!(fake_folder.sync_once());
    assert!(is_virtual(&fake_folder, "A/new"));
    assert_eq!(size(&fake_folder, "A/new"), 42);
    assert!(fake_folder.current_remote_state().find("A/new").is_some());
    assert!(item_instruction(&complete_spy, "A/new", Instruction::New));
    complete_spy.clear();
}

#[test]
fn test_opening_online_file_triggers_download() {
    // The data rows (no error, 400, 401, 403, 404, 500, 503, Timeout) only
    // matter after the expected failure.
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );

    fake_folder.remote_modifier().mkdir("online");
    fake_folder.remote_modifier().mkdir("online/sub");
    assert!(fake_folder.sync_once());
    // QEXPECT_FAIL("", "folders on-demand breaks existing tests", Abort)
    assert_ne!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}

/// Reads `path` from another process (the provider refuses the implicit
/// hydrations of its own process).
fn read_from_child(path: &str) -> Option<Vec<u8>> {
    let out = std::process::Command::new("cmd")
        .args(["/c", "type", &path.replace('/', "\\")])
        .output()
        .unwrap();
    (out.status.success() && !out.stdout.is_empty()).then_some(out.stdout)
}

/// Rust-only: a program opening a virtual file hydrates it through the
/// FETCH_DATA callback and the GET of the hydration thread; the journal
/// then has a plain file, and the next sync changes nothing.
#[test]
fn rust_only_hydration_on_open() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    setup_vfs(&mut fake_folder);
    fake_folder.remote_modifier().insert("A/new", 100_000, b'N');
    assert!(fake_folder.sync_once());
    assert!(is_virtual(&fake_folder, "A/new"));

    let data = read_from_child(&local(&fake_folder, "A/new")).expect("hydrated");
    assert_eq!(data.len(), 100_000);
    assert!(data.iter().all(|b| *b == b'N'));

    // finalizeHydrationJob runs once the transfer is complete
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !is_non_virtual(&fake_folder, "A/new") && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(is_non_virtual(&fake_folder, "A/new"));
    assert_eq!(db_record(&fake_folder, "A/new").file_size, 100_000);

    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    assert!(fake_folder.sync_once());
    assert!(complete_spy.is_empty());
}

/// The start of the tests that upstream ends at the first check after a
/// sync of new remote folders: `QEXPECT_FAIL(..., Abort)` then
/// `CFVERIFY_VIRTUAL(fakeFolder, "A/a1")`.
fn new_remote_folder_aborts(dirs: &[&str], files: &[(&str, i64)]) {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    complete_spy.clear();
    for d in dirs {
        fake_folder.remote_modifier().mkdir(d);
    }
    for (f, size) in files {
        fake_folder.remote_modifier().insert(f, *size, b'W');
    }
    assert!(fake_folder.sync_once());
    // QEXPECT_FAIL("", "folders on-demand breaks existing tests", Abort)
    assert!(!is_virtual(&fake_folder, "A/a1"));
}

#[test]
fn test_virtual_file_conflict() {
    new_remote_folder_aborts(&["A", "B"], &[("A/a1", 11), ("A/a2", 12), ("B/b1", 21)]);
}

#[test]
fn test_virtual_file_download() {
    let files = [
        "A/a1", "A/a2", "A/a3", "A/a4", "A/a5", "A/a6", "A/a7", "A/b1", "A/b2", "A/b3", "A/b4",
    ];
    let files: Vec<(&str, i64)> = files.iter().map(|f| (*f, 64)).collect();
    new_remote_folder_aborts(&["A"], &files);
}

#[test]
fn test_virtual_file_download_resume() {
    new_remote_folder_aborts(&["A"], &[("A/a1", 64)]);
}

#[test]
fn test_new_files_not_virtual() {
    new_remote_folder_aborts(&["A"], &[("A/a1", 64)]);
}

#[test]
fn test_download_recursive() {
    new_remote_folder_aborts(
        &["A", "A/Sub", "A/Sub/SubSub", "A/Sub2", "B", "B/Sub"],
        &[
            ("A/a1", 64),
            ("A/a2", 64),
            ("A/Sub/a3", 64),
            ("A/Sub/a4", 64),
            ("A/Sub/SubSub/a5", 64),
            ("A/Sub2/a6", 64),
            ("B/b1", 64),
            ("B/Sub/b2", 64),
        ],
    );
}

#[test]
fn test_availability() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
    for d in ["local", "local/sub", "online", "online/sub", "unspec"] {
        fake_folder.remote_modifier().mkdir(d);
    }
    assert!(fake_folder.sync_once());
    // QEXPECT_FAIL("", "folders on-demand breaks existing tests", Abort)
    assert_ne!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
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
        complete_spy.find_item("A/a1").locked,
        nc_sync::LockStatus::UnlockedItem
    );
    let file_record_before = db_record(&fake_folder, "A/a1");
    // QEXPECT_FAIL("", "folders on-demand breaks existing tests", Abort)
    assert!(!file_record_before.is_valid());
}

#[test]
fn create_folder_and_files() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    fake_folder.remote_modifier().mkdir("first folder");
    assert!(fake_folder.sync_once());
    for f in ["file1", "file2", "file3"] {
        fake_folder
            .remote_modifier()
            .insert(&format!("first folder/{f}"), 64, b'W');
    }
    fake_folder
        .remote_modifier()
        .mkdir("first folder/second folder");
    for f in ["second file1", "second file2", "second file3"] {
        fake_folder
            .remote_modifier()
            .insert(&format!("first folder/second folder/{f}"), 64, b'W');
    }
    assert!(fake_folder.sync_once());
    // QEXPECT_FAIL("", "windows VFS breaks comparison using currentLocalState()", Abort)
    assert_ne!(
        fake_folder.current_remote_state(),
        fake_folder.current_local_state()
    );
}

/// `CFVERIFY_GONE(folder, path)` as a boolean.
fn is_gone(folder: &FakeFolder, path: &str) -> bool {
    !exists(folder, path) && !db_record(folder, path).is_valid()
}

/// `triggerDownload(folder, path)`.
fn trigger_download(folder: &FakeFolder, path: &str) {
    let journal = folder.sync_journal();
    let Some(mut record) = journal
        .get_file_record(path.as_bytes())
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

fn pin(folder: &FakeFolder, path: &str, state: PinState, mode: SetPinRecurseMode) {
    set_pin_state(&local(folder, path), state, mode);
}

fn assert_local_eq_remote(folder: &FakeFolder) {
    assert_eq!(folder.current_local_state(), folder.current_remote_state());
}

const MB: i64 = 1024 * 1024;

#[test]
fn test_stale_virtual_directory_without_database_entry() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    fake_folder.remote_modifier().mkdir("stale");
    assert!(fake_folder.sync_once());

    assert_eq!(
        db_record(&fake_folder, "stale").item_type,
        ItemType::VirtualDirectory
    );
    assert!(cfapi::find_placeholder_info(&local(&fake_folder, "stale")).is_some());

    assert!(
        fake_folder
            .sync_journal()
            .delete_file_record("stale", false)
            .is_ok()
    );
    fake_folder.remote_modifier().remove("stale");
    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::FilesystemOnly, []);
    complete_spy.clear();

    assert!(fake_folder.sync_once());

    assert!(fake_folder.remote_modifier().find("stale").is_none());
    assert!(!exists(&fake_folder, "stale"));
    assert_eq!(
        complete_spy.find_item("stale").instruction,
        Instruction::Remove
    );
    assert!(!db_record(&fake_folder, "stale").is_valid());

    fake_folder.local_modifier().mkdir("new");
    assert!(fake_folder.sync_once());
    assert!(fake_folder.remote_modifier().find("new").is_some());
    assert_eq!(complete_spy.find_item("new").instruction, Instruction::New);
}

#[test]
fn test_online_only_virtual_directory_rename() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    let vfs = setup_vfs(&mut fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    fake_folder.remote_modifier().mkdir("source");
    assert!(fake_folder.sync_once());
    assert!(db_record(&fake_folder, "source").is_directory());

    pin(
        &fake_folder,
        "source",
        PinState::OnlineOnly,
        SetPinRecurseMode::NoRecurse,
    );
    fake_folder.local_modifier().rename("source", "destination");
    complete_spy.clear();

    assert!(fake_folder.sync_once());

    assert!(fake_folder.remote_modifier().find("source").is_none());
    assert!(fake_folder.remote_modifier().find("destination").is_some());
    assert_eq!(
        complete_spy.find_item("destination").instruction,
        Instruction::Rename
    );
    assert_eq!(vfs.pin_state("destination"), Some(PinState::OnlineOnly));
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

    assert!(is_virtual(&fake_folder, "file1"));
    assert!(is_virtual(&fake_folder, "file2"));
    assert!(is_virtual(&fake_folder, "file3"));
    complete_spy.clear();

    fake_folder.local_modifier().rename("file1", "renamed1");
    fake_folder.local_modifier().rename("file2", "renamed2");
    trigger_download(&fake_folder, "file2");
    trigger_download(&fake_folder, "file3");
    assert!(fake_folder.sync_once());

    assert!(is_gone(&fake_folder, "file1"));
    assert!(is_virtual(&fake_folder, "renamed1"));
    assert!(
        fake_folder
            .current_remote_state()
            .find("renamed1")
            .is_some()
    );
    assert!(item_instruction(
        &complete_spy,
        "renamed1",
        Instruction::Rename
    ));

    // file2 has a conflict between the download request and the rename:
    // the rename wins, the download is ignored
    assert!(is_gone(&fake_folder, "file2"));
    assert!(is_virtual(&fake_folder, "renamed2"));
    assert!(
        fake_folder
            .current_remote_state()
            .find("renamed2")
            .is_some()
    );
    assert!(item_instruction(
        &complete_spy,
        "renamed2",
        Instruction::Rename
    ));

    assert!(item_instruction(&complete_spy, "file3", Instruction::Sync));
    assert!(is_non_virtual(&fake_folder, "file3"));
}

#[test]
fn test_rename_virtual2() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    fake_folder.remote_modifier().insert("case3", 128, b'C');
    fake_folder.remote_modifier().insert("case4", 256, b'C');
    assert!(fake_folder.sync_once());

    trigger_download(&fake_folder, "case4");
    assert!(fake_folder.sync_once());

    assert!(is_virtual(&fake_folder, "case3"));
    assert!(is_non_virtual(&fake_folder, "case4"));
    complete_spy.clear();

    // Case 3: virtual, foo.oc -> bar.oc (db hydrate)
    fake_folder.local_modifier().rename("case3", "case3-rename");
    trigger_download(&fake_folder, "case3");

    // Case 4: non-virtual foo -> bar (db dehydrate)
    fake_folder.local_modifier().rename("case4", "case4-rename");
    mark_for_dehydration(&fake_folder, "case4");

    assert!(fake_folder.sync_once());

    // Case 3: the rename went though, hydration is forgotten
    assert!(is_gone(&fake_folder, "case3"));
    assert!(is_virtual(&fake_folder, "case3-rename"));
    assert!(fake_folder.current_remote_state().find("case3").is_none());
    assert!(
        fake_folder
            .current_remote_state()
            .find("case3-rename")
            .is_some()
    );
    assert!(item_instruction(
        &complete_spy,
        "case3-rename",
        Instruction::Rename
    ));

    // Case 4: the rename went though, dehydration is forgotten
    assert!(is_gone(&fake_folder, "case4"));
    assert!(is_non_virtual(&fake_folder, "case4-rename"));
    assert!(fake_folder.current_remote_state().find("case4").is_none());
    assert!(
        fake_folder
            .current_remote_state()
            .find("case4-rename")
            .is_some()
    );
    assert!(item_instruction(
        &complete_spy,
        "case4-rename",
        Instruction::Rename
    ));
}

/// Dehydration via sync works
#[test]
fn test_sync_dehydration() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    // empty files would not work, so, we're gonna remove and re-insert them with 1MB data
    fake_folder.remote_modifier().remove("A/a1");
    fake_folder.remote_modifier().remove("A/a2");
    fake_folder.remote_modifier().insert("A/a1", MB, b'W');
    fake_folder.remote_modifier().insert("A/a2", MB, b'W');
    setup_vfs(&mut fake_folder);

    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);

    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    complete_spy.clear();

    // Mark for dehydration and check
    assert!(fake_folder.current_local_state().find("A/a1").is_some());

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
        |f: &FakeFolder, path: &str| cfapi::is_sparse_file(&local(f, path)) && exists(f, path);
    let has_dehydrated_db_entries = |f: &FakeFolder, path: &str| {
        let rec = db_record(f, path);
        rec.is_valid() && rec.item_type == ItemType::VirtualFile
    };

    assert!(is_dehydrated(&fake_folder, "A/a1"));
    assert!(has_dehydrated_db_entries(&fake_folder, "A/a1"));
    assert!(item_instruction(&complete_spy, "A/a1", Instruction::Sync));
    assert_eq!(
        complete_spy.find_item("A/a1").item_type,
        ItemType::VirtualFileDehydration
    );
    assert_eq!(complete_spy.find_item("A/a1").file, "A/a1");
    assert!(is_dehydrated(&fake_folder, "A/a2"));
    assert!(has_dehydrated_db_entries(&fake_folder, "A/a2"));
    assert!(item_instruction(&complete_spy, "A/a2", Instruction::Sync));
    assert_eq!(
        complete_spy.find_item("A/a2").item_type,
        ItemType::VirtualFileDehydration
    );

    assert!(!exists(&fake_folder, "B/b1"));
    assert!(fake_folder.current_remote_state().find("B/b1").is_none());
    assert!(item_instruction(&complete_spy, "B/b1", Instruction::Remove));

    assert!(!exists(&fake_folder, "B/b2"));
    assert!(fake_folder.current_remote_state().find("B/b2").is_none());
    assert!(is_dehydrated(&fake_folder, "B/b3"));
    assert!(has_dehydrated_db_entries(&fake_folder, "B/b3"));
    assert!(item_instruction(&complete_spy, "B/b2", Instruction::Remove));
    assert!(item_instruction(&complete_spy, "B/b3", Instruction::New));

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

    let expected_remote_state = fake_folder.current_remote_state();
    assert!(fake_folder.sync_once());
    assert_eq!(fake_folder.current_remote_state(), expected_remote_state);

    assert!(is_dehydrated(&fake_folder, "A/a1"));
    assert!(has_dehydrated_db_entries(&fake_folder, "A/a1"));
    assert!(is_dehydrated(&fake_folder, "A/a2"));
    assert!(has_dehydrated_db_entries(&fake_folder, "A/a2"));

    assert!(!exists(&fake_folder, "B/b1"));
    assert!(!exists(&fake_folder, "B/b2"));
    assert!(is_dehydrated(&fake_folder, "B/b3"));
    assert!(has_dehydrated_db_entries(&fake_folder, "B/b3"));

    assert!(exists(&fake_folder, "C/c1"));
    assert!(db_record(&fake_folder, "C/c1").is_valid());
    assert!(!is_dehydrated(&fake_folder, "C/c1"));
    assert!(!has_dehydrated_db_entries(&fake_folder, "C/c1"));

    assert!(exists(&fake_folder, "C/c2"));
    assert!(db_record(&fake_folder, "C/c2").is_valid());
    assert!(!is_dehydrated(&fake_folder, "C/c2"));
    assert!(!has_dehydrated_db_entries(&fake_folder, "C/c2"));
}

/// The three pinned subfolders of `testNewVirtuals`, pinned again.
fn pin_local_online_unspec(f: &FakeFolder, mode: SetPinRecurseMode) {
    pin(f, "local", PinState::AlwaysLocal, mode);
    pin(f, "online", PinState::OnlineOnly, mode);
    pin(f, "unspec", PinState::Unspecified, mode);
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

    pin_local_online_unspec(&fake_folder, SetPinRecurseMode::Recurse);

    // Test 1: root is Unspecified
    for f in ["file1", "online/file1", "local/file1", "unspec/file1"] {
        fake_folder.remote_modifier().insert(f, MB, b'W');
    }
    assert!(fake_folder.sync_once());

    assert!(is_virtual(&fake_folder, "file1"));
    assert!(is_virtual(&fake_folder, "online/file1"));
    assert!(is_non_virtual(&fake_folder, "local/file1"));
    assert!(is_virtual(&fake_folder, "unspec/file1"));

    // Test 2: change root to AlwaysLocal
    pin(
        &fake_folder,
        "",
        PinState::AlwaysLocal,
        SetPinRecurseMode::Recurse,
    );
    // Need to force pin state for the subfolders again
    pin_local_online_unspec(&fake_folder, SetPinRecurseMode::Recurse);

    for f in ["file2", "online/file2", "local/file2", "unspec/file2"] {
        fake_folder.remote_modifier().insert(f, MB, b'W');
    }
    assert!(fake_folder.sync_once());

    assert!(is_non_virtual(&fake_folder, "file2"));
    assert!(is_virtual(&fake_folder, "online/file2"));
    assert!(is_non_virtual(&fake_folder, "local/file2"));
    assert!(is_virtual(&fake_folder, "unspec/file2"));

    // root file1 was hydrated due to its new pin state
    assert!(is_non_virtual(&fake_folder, "file1"));

    // file1 is unchanged in the explicitly pinned subfolders
    assert!(is_virtual(&fake_folder, "online/file1"));
    assert!(is_non_virtual(&fake_folder, "local/file1"));
    assert!(is_virtual(&fake_folder, "unspec/file1"));

    // Test 3: change root to OnlineOnly
    pin(
        &fake_folder,
        "",
        PinState::OnlineOnly,
        SetPinRecurseMode::Recurse,
    );
    // Need to force pin state for the subfolders again
    pin_local_online_unspec(&fake_folder, SetPinRecurseMode::Recurse);

    for f in ["file3", "online/file3", "local/file3", "unspec/file3"] {
        fake_folder.remote_modifier().insert(f, MB, b'W');
    }
    assert!(fake_folder.sync_once());

    assert!(is_virtual(&fake_folder, "file3"));
    assert!(is_virtual(&fake_folder, "online/file3"));
    assert!(is_non_virtual(&fake_folder, "local/file3"));
    assert!(is_virtual(&fake_folder, "unspec/file3"));

    // root file1 was dehydrated due to its new pin state
    assert!(is_virtual(&fake_folder, "file1"));

    // file1 is unchanged in the explicitly pinned subfolders
    assert!(is_virtual(&fake_folder, "online/file1"));
    assert!(is_non_virtual(&fake_folder, "local/file1"));
    assert!(is_virtual(&fake_folder, "unspec/file1"));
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

    pin_local_online_unspec(&fake_folder, SetPinRecurseMode::NoRecurse);

    for f in [
        "file1",
        "online/file1",
        "online/file2",
        "local/file1",
        "unspec/file1",
    ] {
        fake_folder.local_modifier().insert(f, MB, b'W');
    }
    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);

    // root is unspecified
    assert_eq!(vfs.pin_state("file1"), Some(PinState::Unspecified));
    assert_eq!(vfs.pin_state("local/file1"), Some(PinState::AlwaysLocal));
    assert_eq!(vfs.pin_state("online/file1"), Some(PinState::Unspecified));
    assert_eq!(vfs.pin_state("unspec/file1"), Some(PinState::Unspecified));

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
    assert_eq!(
        vfs.pin_state("online/file1rename"),
        Some(PinState::Unspecified)
    );
    assert_eq!(
        vfs.pin_state("online/file2rename"),
        Some(PinState::Unspecified)
    );

    // When a folder is renamed, the pin states inside should be retained
    fake_folder
        .local_modifier()
        .rename("online", "onlinerenamed1");
    assert!(fake_folder.sync_once());
    assert_eq!(vfs.pin_state("onlinerenamed1"), Some(PinState::OnlineOnly));
    assert_eq!(
        vfs.pin_state("onlinerenamed1/file1rename"),
        Some(PinState::Unspecified)
    );

    fake_folder
        .remote_modifier()
        .rename("onlinerenamed1", "onlinerenamed2");
    assert!(fake_folder.sync_once());
    assert_eq!(vfs.pin_state("onlinerenamed2"), Some(PinState::OnlineOnly));
    assert_eq!(
        vfs.pin_state("onlinerenamed2/file1rename"),
        Some(PinState::Unspecified)
    );

    assert_local_eq_remote(&fake_folder);

    // When a file is deleted and later a new file has the same name, the old pin
    // state isn't preserved.
    assert_eq!(
        vfs.pin_state("onlinerenamed2/file1rename"),
        Some(PinState::Unspecified)
    );
    fake_folder
        .remote_modifier()
        .remove("onlinerenamed2/file1rename");
    assert!(fake_folder.sync_once());
    assert!(vfs.pin_state("onlinerenamed2/file1rename").is_none());
    fake_folder
        .remote_modifier()
        .insert("onlinerenamed2/file1rename", MB, b'W');
    assert!(fake_folder.sync_once());
    assert_eq!(
        vfs.pin_state("onlinerenamed2/file1rename"),
        Some(PinState::OnlineOnly)
    );

    // When a file is hydrated or dehydrated due to pin state it retains its pin state
    assert!(vfs.set_pin_state("onlinerenamed2/file1rename", PinState::AlwaysLocal));
    assert!(fake_folder.sync_once());
    assert!(
        fake_folder
            .current_local_state()
            .find("onlinerenamed2/file1rename")
            .is_some()
    );
    assert_eq!(
        vfs.pin_state("onlinerenamed2/file1rename"),
        Some(PinState::AlwaysLocal)
    );

    assert!(vfs.set_pin_state("onlinerenamed2", PinState::Unspecified));
    assert!(vfs.set_pin_state("onlinerenamed2/file1rename", PinState::OnlineOnly));
    assert!(fake_folder.sync_once());

    assert!(is_virtual(&fake_folder, "onlinerenamed2/file1rename"));
    assert_eq!(
        vfs.pin_state("onlinerenamed2/file1rename"),
        Some(PinState::OnlineOnly)
    );
}

#[test]
fn test_empty_folder_in_online_only_root() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    assert_local_eq_remote(&fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    complete_spy.clear();

    // OnlineOnly forced on the root
    pin(
        &fake_folder,
        "",
        PinState::OnlineOnly,
        SetPinRecurseMode::NoRecurse,
    );

    // No effect sync
    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);
    complete_spy.clear();

    // Add an empty folder which should propagate
    fake_folder.local_modifier().mkdir("A");
    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);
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

    pin(
        &fake_folder,
        "local",
        PinState::AlwaysLocal,
        SetPinRecurseMode::NoRecurse,
    );
    pin(
        &fake_folder,
        "online",
        PinState::OnlineOnly,
        SetPinRecurseMode::NoRecurse,
    );

    fake_folder.local_modifier().insert("local/file1", MB, b'W');
    fake_folder
        .local_modifier()
        .insert("online/file1", MB, b'W');
    assert!(fake_folder.sync_once());

    pin(
        &fake_folder,
        "local/file1",
        PinState::Unspecified,
        SetPinRecurseMode::Recurse,
    );
    mark_for_dehydration(&fake_folder, "local/file1");
    trigger_download(&fake_folder, "online/file1");

    // the sync sets the changed files pin states to unspecified
    assert!(fake_folder.sync_once());

    assert!(is_non_virtual(&fake_folder, "online/file1"));
    assert!(is_virtual(&fake_folder, "local/file1"));

    assert_eq!(vfs.pin_state("online/file1"), Some(PinState::Unspecified));
    assert_eq!(vfs.pin_state("local/file1"), Some(PinState::OnlineOnly));

    // no change on another sync
    assert!(fake_folder.sync_once());

    assert!(is_non_virtual(&fake_folder, "online/file1"));
    assert!(is_virtual(&fake_folder, "local/file1"));
}

/// `OCC::showInFileManager(path)` + `QTest::qWait(5000)`: upstream opens
/// Explorer on the folder, which lists it and so populates it on demand.
/// Explorer cannot run in the test session; a listing from another process
/// makes the same `FETCH_PLACEHOLDERS` request, and it returns once the
/// placeholders are there.
fn show_in_file_manager(path: &str) {
    let out = std::process::Command::new("cmd")
        .args(["/c", "dir", "/b", &path.replace('/', "\\")])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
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

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    fake_folder.remote_modifier().remove("a/b/otherFile.txt");
    fake_folder.remote_modifier().remove("a/b/d");
    fake_folder.remote_modifier().extra_dav_properties =
        "<oc:data-fingerprint>initial_finger_print</oc:data-fingerprint>".to_owned();

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    assert_local_eq_remote(&fake_folder);
}

#[test]
fn test_link_file_download() {
    use base64::Engine as _;

    let mut fake_folder = FakeFolder::new(FileInfo::default());
    let vfs = setup_vfs(&mut fake_folder);

    // Create a Windows shortcut (.lnk) file
    fake_folder
        .remote_modifier()
        .insert("linkfile.lnk", 64, b'W');

    assert!(fake_folder.sync_once());
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    assert!(fake_folder.sync_once());
    assert!(vfs.pin_state("linkfile.lnk").is_some());
    assert!(item_instruction(
        &complete_spy,
        "linkfile.lnk",
        Instruction::None
    ));
    trigger_download(&fake_folder, "linkfile.lnk");
    assert!(fake_folder.sync_once());
    assert!(item_instruction(
        &complete_spy,
        "linkfile.lnk",
        Instruction::Sync
    ));

    // a real .lnk file contents stored as base64 for tests
    let base64_text: String = include_str!("data/fakeshortcut.base64")
        .split_whitespace()
        .collect();
    let fake_shortcut_binary = base64::engine::general_purpose::STANDARD
        .decode(base64_text)
        .unwrap();

    // fill the .lnk file with binary data from real shortcut and turn it into OnlineOnly file
    let shortcut_file_path_on_disk = local(&fake_folder, "linkfile.lnk");
    std::fs::write(&shortcut_file_path_on_disk, &fake_shortcut_binary).unwrap();

    // run tests on it
    set_pin_state(
        &shortcut_file_path_on_disk,
        PinState::OnlineOnly,
        SetPinRecurseMode::NoRecurse,
    );
    assert!(fake_folder.sync_once());
    assert!(vfs.pin_state("linkfile.lnk").is_some());
    assert!(item_instruction(
        &complete_spy,
        "linkfile.lnk",
        Instruction::Sync
    ));

    // trigget download of online only .lnk file
    trigger_download(&fake_folder, "linkfile.lnk");
    assert!(fake_folder.sync_once());
    assert!(vfs.pin_state("linkfile.lnk").is_some());
    assert!(item_instruction(
        &complete_spy,
        "linkfile.lnk",
        Instruction::Sync
    ));
}

#[test]
fn test_folder_does_not_update_placeholder_metadata() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);

    fake_folder.remote_modifier().mkdir("A");
    fake_folder.remote_modifier().insert("A/file", 64, b'W');

    assert!(fake_folder.sync_once());
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    assert!(fake_folder.sync_once());
    assert!(item_instruction(&complete_spy, "A", Instruction::None));
}

#[test]
fn test_remote_type_change_existing_local_must_get_removed() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);

    // test file change to directory on remote
    fake_folder.remote_modifier().mkdir("a");
    fake_folder.remote_modifier().insert("a/TESTFILE", 64, b'W');
    assert!(fake_folder.sync_once());

    fake_folder.remote_modifier().remove("a/TESTFILE");
    fake_folder.remote_modifier().mkdir("a/TESTFILE");
    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);

    // test directory change to file on remote
    fake_folder.remote_modifier().mkdir("a/TESTDIR");
    assert!(fake_folder.sync_once());

    fake_folder.remote_modifier().remove("a/TESTDIR");
    fake_folder.remote_modifier().insert("a/TESTDIR", 64, b'W');
    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);
}

#[test]
fn test_detect_spurious_notification() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    let vfs = setup_vfs(&mut fake_folder);

    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);

    let odp_file = "odp/presentation.odp";
    let odt_file = "odt/document.odt";
    fake_folder.local_modifier().mkdir("odp");
    fake_folder.local_modifier().insert(odp_file, 64, b'W');
    fake_folder.local_modifier().mkdir("odt");
    fake_folder.local_modifier().insert(odt_file, 64, b'W');

    assert!(fake_folder.sync_once());
    assert_local_eq_remote(&fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    {
        use std::io::Write as _;
        let mut odp = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(local(&fake_folder, odp_file))
            .unwrap();
        odp.write_all(odp_file.as_bytes()).unwrap();
    }
    assert!(fake_folder.sync_once());
    assert!(item_instruction(&complete_spy, odp_file, Instruction::Sync));
    assert_eq!(vfs.pin_state(odp_file), Some(PinState::Unspecified));

    drop(
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(local(&fake_folder, odt_file))
            .unwrap(),
    );
    assert!(fake_folder.sync_once());
    assert!(item_instruction(
        &complete_spy,
        odt_file,
        Instruction::UpdateMetadata
    ));
    assert_eq!(vfs.pin_state(odt_file), Some(PinState::Unspecified));
}

#[test]
fn rename_on_both_sides() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    setup_vfs(&mut fake_folder);

    // Test that renaming a file within a directory that was renamed on the other side actually do a rename.

    // 1) move the folder alphabetically before
    fake_folder.remote_modifier().rename("A/a1", "A/a1m");
    fake_folder.local_modifier().rename("A", "_A");
    fake_folder.local_modifier().rename("B/b1", "B/b1m");
    fake_folder.remote_modifier().rename("B", "_B");

    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_remote_state(),
        fake_folder.current_local_state()
    );
    assert!(fake_folder.current_remote_state().find("_A/a1m").is_some());
    assert!(fake_folder.current_remote_state().find("_B/b1m").is_some());

    // 2) move alphabetically after
    fake_folder.remote_modifier().rename("_A/a2", "_A/a2m");
    fake_folder.local_modifier().rename("_B/b2", "_B/b2m");
    fake_folder.local_modifier().rename("_A", "S/A");
    fake_folder.remote_modifier().rename("_B", "S/B");
    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_remote_state(),
        fake_folder.current_local_state()
    );
    assert!(fake_folder.current_remote_state().find("S/A/a2m").is_some());
    assert!(fake_folder.current_remote_state().find("S/B/b2m").is_some());
}

#[test]
fn sync_folders_on_demand() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    complete_spy.clear();

    fake_folder.remote_modifier().insert("rootfile1", 64, b'W');
    fake_folder.remote_modifier().mkdir("first folder");
    for f in ["file1", "file2", "file3"] {
        fake_folder
            .remote_modifier()
            .insert(&format!("first folder/{f}"), 64, b'W');
    }
    fake_folder
        .remote_modifier()
        .mkdir("first folder/second folder");
    for f in ["second file1", "second file2", "second file3"] {
        fake_folder
            .remote_modifier()
            .insert(&format!("first folder/second folder/{f}"), 64, b'W');
    }

    assert!(fake_folder.sync_once());
    assert_eq!(complete_spy.len(), 2);
    assert!(item_instruction(
        &complete_spy,
        "rootfile1",
        Instruction::New
    ));
    assert!(item_instruction(
        &complete_spy,
        "first folder",
        Instruction::New
    ));
    complete_spy.clear();

    show_in_file_manager(&local(&fake_folder, "first folder"));
    assert!(fake_folder.sync_once());
    show_in_file_manager(&local(&fake_folder, "first folder"));

    assert!(exists(&fake_folder, "first folder/file3"));
    assert!(exists(&fake_folder, "first folder/second folder"));
    assert!(!exists(&fake_folder, "first folder/first folder"));

    assert!(fake_folder.sync_once());

    show_in_file_manager(&local(&fake_folder, "first folder/second folder"));

    assert!(exists(
        &fake_folder,
        "first folder/second folder/second file3"
    ));
    assert!(!exists(
        &fake_folder,
        "first folder/second folder/second folder"
    ));

    assert!(fake_folder.sync_once());
}

#[test]
fn sync_folders_on_demand_from_sub_folder() {
    let local_root = FileInfo::named("first folder");
    let remote_root = FileInfo::dir("", [local_root.clone()]);
    let mut fake_folder =
        FakeFolder::with_options(remote_root, Some(&local_root), "/first folder", true);
    setup_vfs(&mut fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    complete_spy.clear();

    fake_folder.remote_modifier().insert("rootfile1", 64, b'W');
    for f in ["file1", "file2", "file3"] {
        fake_folder
            .remote_modifier()
            .insert(&format!("first folder/{f}"), 64, b'W');
    }
    fake_folder
        .remote_modifier()
        .mkdir("first folder/second folder");
    for f in ["second file1", "second file2", "second file3"] {
        fake_folder
            .remote_modifier()
            .insert(&format!("first folder/second folder/{f}"), 64, b'W');
    }
    fake_folder
        .remote_modifier()
        .mkdir("first folder/second folder/third folder");
    for f in ["third file1", "third file2", "third file3"] {
        fake_folder.remote_modifier().insert(
            &format!("first folder/second folder/third folder/{f}"),
            64,
            b'W',
        );
    }

    assert!(fake_folder.sync_once());
    assert_eq!(complete_spy.len(), 4);
    assert!(item_instruction(&complete_spy, "file1", Instruction::New));
    assert!(item_instruction(&complete_spy, "file2", Instruction::New));
    assert!(item_instruction(&complete_spy, "file3", Instruction::New));
    assert!(item_instruction(
        &complete_spy,
        "second folder",
        Instruction::New
    ));
    complete_spy.clear();

    show_in_file_manager(&local(&fake_folder, "second folder"));
    assert!(fake_folder.sync_once());
    show_in_file_manager(&local(&fake_folder, "second folder"));

    assert!(exists(&fake_folder, "second folder/second file3"));
    assert!(exists(&fake_folder, "second folder/third folder"));
    assert!(!exists(&fake_folder, "second folder/second folder"));

    assert!(fake_folder.sync_once());

    show_in_file_manager(&local(&fake_folder, "second folder/third folder"));

    assert!(exists(
        &fake_folder,
        "second folder/third folder/third file3"
    ));
    assert!(!exists(
        &fake_folder,
        "second folder/third folder/third folder"
    ));

    assert!(fake_folder.sync_once());
}

#[test]
fn switch_vfs_off_with_on_demand_folder() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    for f in ["firstFile1.txt", "firstFile2.txt", "firstFile3.txt"] {
        fake_folder.remote_modifier().insert(f, 64, b'W');
    }
    fake_folder.remote_modifier().mkdir("directory");
    fake_folder.remote_modifier().mkdir("directory/subdir");
    for f in [
        "directory/file1",
        "directory/file2",
        "directory/file3",
        "directory/subdir/fileTxt1.txt",
        "directory/subdir/fileTxt2.txt",
        "directory/subdir/fileTxt3.txt",
    ] {
        fake_folder.remote_modifier().insert(f, 64, b'W');
    }

    assert!(fake_folder.sync_once());

    assert_eq!(complete_spy.len(), 4);
    for f in [
        "directory",
        "firstFile1.txt",
        "firstFile2.txt",
        "firstFile3.txt",
    ] {
        assert!(item_instruction(&complete_spy, f, Instruction::New), "{f}");
    }
    complete_spy.clear();

    let vfs = fake_folder.sync_engine().sync_options().vfs.clone();
    nc_sync::SyncEngine::wipe_virtual_files(
        &fake_folder.local_path(),
        fake_folder.sync_journal(),
        &*vfs,
    );

    vfs.stop();
    vfs.unregister_folder();

    let no_vfs_plugin = create_vfs_from_plugin(VfsMode::Off).expect("the off plugin");
    fake_folder.switch_to_vfs(no_vfs_plugin);

    // Upstream's `::setPinState` asserts its results; the folder is no
    // sync root any more, so only the call is kept.
    let _ = cfapi::set_pin_state(
        &fake_folder.local_path(),
        cfapi::PinState::Unspecified,
        SetPinRecurseMode::NoRecurse,
    );

    fake_folder
        .sync_journal()
        .set_selective_sync_list(nc_journal::journal::SelectiveSyncListType::BlackList, &[]);

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::FilesystemOnly, []);
    assert!(fake_folder.sync_once());

    assert_eq!(complete_spy.len(), 11);
    for f in [
        "directory",
        "firstFile1.txt",
        "firstFile2.txt",
        "firstFile3.txt",
        "directory/subdir",
        "directory/file1",
        "directory/file2",
        "directory/file3",
        "directory/subdir/fileTxt1.txt",
        "directory/subdir/fileTxt2.txt",
        "directory/subdir/fileTxt3.txt",
    ] {
        assert!(item_instruction(&complete_spy, f, Instruction::New), "{f}");
    }
    complete_spy.clear();

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::FilesystemOnly, []);
    assert!(fake_folder.sync_once());
    assert_eq!(complete_spy.len(), 0);
}

#[test]
fn move_items_from_client_should_be_move_on_server() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

    fake_folder.remote_modifier().mkdir("zdirectory");
    fake_folder.remote_modifier().mkdir("zdirectory/zsubdir");
    fake_folder
        .remote_modifier()
        .insert("fileFromRoot.txt", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert("zdirectory/afileFromDirectory.txt", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert("zdirectory/zsubdir/afileFromSubdir.txt", 64, b'W');

    assert!(fake_folder.sync_once());

    assert_eq!(complete_spy.len(), 2);
    assert!(item_instruction(
        &complete_spy,
        "zdirectory",
        Instruction::New
    ));
    assert!(item_instruction(
        &complete_spy,
        "fileFromRoot.txt",
        Instruction::New
    ));
    complete_spy.clear();

    show_in_file_manager(&local(&fake_folder, "zdirectory"));
    show_in_file_manager(&local(&fake_folder, "zdirectory"));
    show_in_file_manager(&local(&fake_folder, "zdirectory/zsubdir"));

    assert!(exists(&fake_folder, "zdirectory/afileFromDirectory.txt"));
    assert!(exists(&fake_folder, "zdirectory/zsubdir"));
    assert!(exists(
        &fake_folder,
        "zdirectory/zsubdir/afileFromSubdir.txt"
    ));

    assert!(fake_folder.sync_once());
    assert_eq!(complete_spy.len(), 0);
    complete_spy.clear();

    fake_folder
        .local_modifier()
        .rename("fileFromRoot.txt", "zdirectory/zsubdir/fileFromRoot.txt");
    fake_folder.local_modifier().rename(
        "zdirectory/afileFromDirectory.txt",
        "afileFromDirectory.txt",
    );
    fake_folder.local_modifier().rename(
        "zdirectory/zsubdir/afileFromSubdir.txt",
        "afileFromSubdir.txt",
    );

    assert!(fake_folder.sync_once());

    assert_eq!(complete_spy.len(), 3);
    assert!(item_instruction(
        &complete_spy,
        "zdirectory/zsubdir/fileFromRoot.txt",
        Instruction::Rename
    ));
    assert!(item_instruction(
        &complete_spy,
        "afileFromDirectory.txt",
        Instruction::Rename
    ));
    assert!(item_instruction(
        &complete_spy,
        "afileFromSubdir.txt",
        Instruction::Rename
    ));
}

#[test]
fn test_server_case_clash_create_conflict() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    setup_vfs(&mut fake_folder);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    complete_spy.clear();

    fake_folder.remote_modifier().mkdir("perso");
    fake_folder.remote_modifier().mkdir("perso/hello");
    fake_folder.remote_modifier().mkdir("perso/Hello");

    assert!(fake_folder.sync_once());
    assert_eq!(complete_spy.len(), 1);
    assert!(item_instruction(&complete_spy, "perso", Instruction::New));
    complete_spy.clear();

    show_in_file_manager(&local(&fake_folder, "perso"));

    assert!(fake_folder.sync_once());
    assert_eq!(complete_spy.len(), 0);

    show_in_file_manager(&local(&fake_folder, "perso"));

    complete_spy.clear();
    fake_folder.sync_once();
    assert_eq!(complete_spy.len(), 0);

    complete_spy.clear();
    assert!(fake_folder.sync_once());
    assert_eq!(complete_spy.len(), 0);
}

// v35.0.5 symlink hardening: a placeholder is a reparse point, never a link
// (`testPlaceholdersAreNotTreatedAsSymlinks`), and a folder swapped for a
// junction mid-sync gets nothing (`testFolderReplacedByJunctionBeforePropagation`).

#[test]
fn test_placeholders_are_not_treated_as_symlinks() {
    for full_local_discovery in [false, true] {
        // A folder created after enabling VFS stays virtual and discovery
        // would not enter it.
        let mut fake_folder = FakeFolder::new(FileInfo::dir("", [FileInfo::dir("A", [])]));
        setup_vfs(&mut fake_folder);
        let complete_spy = ItemCompletedSpy::new(&mut fake_folder);

        let sync_once = |fake_folder: &mut FakeFolder| {
            complete_spy.clear();
            fake_folder.sync_engine().set_local_discovery_options(
                if full_local_discovery {
                    LocalDiscoveryStyle::FilesystemOnly
                } else {
                    LocalDiscoveryStyle::DatabaseAndFilesystem
                },
                Vec::new(),
            );
            fake_folder.sync_once()
        };
        let verify_not_ignored_as_symlink = |fake_folder: &FakeFolder, path: &str| {
            assert!(
                !nc_sync::filesystem::is_sym_link(&local(fake_folder, path)),
                "{path}"
            );
            assert!(
                !nc_sync::filesystem::path_contains_symlink(&fake_folder.local_path(), path),
                "{path}"
            );
            assert_ne!(
                complete_spy.find_item(path).error_string,
                nc_sync::propagator::SYMLINK_NOT_SUPPORTED,
                "{path}"
            );
        };

        fake_folder.remote_modifier().insert("file1", 64, b'W');
        fake_folder.remote_modifier().insert("A/a1", 64, b'W');
        assert!(sync_once(&mut fake_folder));

        // The placeholders are reparse points, which is what could be
        // mistaken for a link
        assert!(is_virtual(&fake_folder, "file1"));
        assert!(is_virtual(&fake_folder, "A/a1"));
        for path in ["file1", "A", "A/a1"] {
            assert!(
                cfapi::find_placeholder_info(&local(&fake_folder, path)).is_some(),
                "{path}"
            );
            verify_not_ignored_as_symlink(&fake_folder, path);
        }

        // Remote changes below a placeholder folder still reach it
        fake_folder.remote_modifier().append_byte("A/a1");
        fake_folder.remote_modifier().insert("A/a2", 64, b'W');
        assert!(sync_once(&mut fake_folder));
        assert!(is_virtual(&fake_folder, "A/a1"));
        assert!(is_virtual(&fake_folder, "A/a2"));
        assert_eq!(db_record(&fake_folder, "A/a1").file_size, 65);
        verify_not_ignored_as_symlink(&fake_folder, "A/a1");
        verify_not_ignored_as_symlink(&fake_folder, "A/a2");

        // Hydrating a placeholder writes into it
        trigger_download(&fake_folder, "A/a1");
        assert!(sync_once(&mut fake_folder));
        assert!(is_non_virtual(&fake_folder, "A/a1"));
        assert_eq!(size(&fake_folder, "A/a1"), 65);
        verify_not_ignored_as_symlink(&fake_folder, "A/a1");

        // Removing a placeholder folder on the server removes it locally
        fake_folder.remote_modifier().remove("A");
        assert!(sync_once(&mut fake_folder));
        assert!(is_gone(&fake_folder, "A/a1"));
        assert!(is_gone(&fake_folder, "A/a2"));
        assert!(is_gone(&fake_folder, "A"));
        assert!(is_virtual(&fake_folder, "file1"));
    }
}

#[test]
fn test_folder_replaced_by_junction_before_propagation() {
    let mut fake_folder = FakeFolder::new(FileInfo::dir("", [FileInfo::dir("A", [])]));
    setup_vfs(&mut fake_folder);

    // cmd inside the sync root waits on a population callback that needs
    // this blocked thread.
    let outside = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();
    let junction = staging.path().join("A");
    assert!(
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(outside.path())
            .output()
            .is_ok_and(|o| o.status.success())
    );

    let local_folder = local(&fake_folder, "A");
    fake_folder.sync_engine().callbacks().about_to_propagate = Some(Box::new(move |_| {
        std::fs::remove_dir_all(&local_folder).unwrap();
        std::fs::rename(&junction, &local_folder).unwrap();
    }));

    fake_folder.remote_modifier().insert("A/new", 64, b'W');
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    assert!(fake_folder.sync_once());

    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    assert_eq!(
        complete_spy.find_item("A/new").status,
        nc_sync::Status::FileIgnored
    );
}
