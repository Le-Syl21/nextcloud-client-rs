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
    assert!(cfapi::handle_for_path(path).is_some());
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
