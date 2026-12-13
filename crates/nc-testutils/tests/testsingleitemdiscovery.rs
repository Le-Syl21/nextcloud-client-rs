// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: CC0-1.0
//
// `SyncEngine::SingleItemDiscoveryOptions` (`syncengine.cpp:721-765`),
// which upstream only exercises through the edit-locally job (no upstream
// test): a sync that discovers and propagates one file.

use std::cell::RefCell;
use std::rc::Rc;

use nc_sync::SyncFileItem;
use nc_sync::discovery::LocalDiscoveryStyle;
use nc_sync::engine::SingleItemDiscoveryOptions;
use nc_testutils::{FakeFolder, FileInfo, FileModifier};

/// The options `EditLocallyJob` sets for `file` in the folder `dir`.
fn options_for(fake_folder: &FakeFolder, dir: &str, file: &str) -> SingleItemDiscoveryOptions {
    let dir_item = (dir != "/").then(|| {
        let rec = fake_folder
            .sync_journal()
            .get_file_record(dir.as_bytes())
            .unwrap()
            .unwrap();
        Rc::new(RefCell::new(SyncFileItem::from_sync_journal_file_record(
            &rec,
        )))
    });
    SingleItemDiscoveryOptions {
        discovery_path: dir.to_owned(),
        file_path_relative: file.to_owned(),
        discovery_dir_item: dir_item,
    }
}

fn content_of(state: &FileInfo, path: &str) -> (i64, u8) {
    let f = state.find(path).unwrap();
    (f.size, f.content_char)
}

#[test]
fn test_single_file_in_a_subfolder() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    fake_folder.remote_modifier().set_contents("A/a1", b'X');
    fake_folder.remote_modifier().set_contents("A/a2", b'Y');
    fake_folder.remote_modifier().set_contents("B/b1", b'Z');
    let options = options_for(&fake_folder, "A", "A/a1");
    assert!(options.is_valid());
    let engine = fake_folder.sync_engine();
    engine.set_single_item_discovery_options(options);
    // Folder::startSync: the parent is the only local path to look at.
    engine
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, ["A".to_owned()]);
    assert!(fake_folder.sync_once());

    let local = fake_folder.current_local_state();
    let remote = fake_folder.current_remote_state();
    assert_eq!(content_of(&local, "A/a1"), content_of(&remote, "A/a1"));
    assert_ne!(content_of(&local, "A/a2"), content_of(&remote, "A/a2"));
    assert_ne!(content_of(&local, "B/b1"), content_of(&remote, "B/b1"));

    // finalize() forgot the options: the next sync takes everything.
    assert!(
        !fake_folder
            .sync_engine()
            .single_item_discovery_options()
            .is_valid()
    );
    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}

#[test]
fn test_single_file_at_the_root() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    fake_folder.remote_modifier().insert("top.txt", 16, b'T');
    fake_folder.remote_modifier().insert("other.txt", 16, b'O');
    fake_folder.remote_modifier().set_contents("A/a1", b'X');
    let options = options_for(&fake_folder, "/", "top.txt");
    assert!(options.is_valid());
    fake_folder
        .sync_engine()
        .set_single_item_discovery_options(options);
    assert!(fake_folder.sync_once());

    let local = fake_folder.current_local_state();
    assert!(local.find("top.txt").is_some());
    assert!(local.find("other.txt").is_none());
    let remote = fake_folder.current_remote_state();
    assert_ne!(content_of(&local, "A/a1"), content_of(&remote, "A/a1"));
}

#[test]
fn test_new_parent_folder_is_created() {
    // The parent is not in the journal yet: discovery starts at it with
    // ParentDontExist and the folder comes down with the file.
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    fake_folder.remote_modifier().mkdir("N");
    fake_folder.remote_modifier().insert("N/n1", 16, b'N');
    fake_folder.remote_modifier().insert("N/n2", 16, b'M');
    // What EditLocallyJob reads with its LsColJob of the parent.
    let mut dir = SyncFileItem {
        file: "N".to_owned(),
        item_type: nc_journal::csync::ItemType::Directory,
        modtime: 1_700_000_000,
        etag: b"n-etag".to_vec(),
        ..Default::default()
    };
    dir.direction = nc_sync::Direction::Down;
    dir.instruction = nc_sync::Instruction::New;
    let options = SingleItemDiscoveryOptions {
        discovery_path: "N".to_owned(),
        file_path_relative: "N/n1".to_owned(),
        discovery_dir_item: Some(Rc::new(RefCell::new(dir))),
    };
    let engine = fake_folder.sync_engine();
    engine.set_single_item_discovery_options(options);
    engine
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, ["N".to_owned()]);
    assert!(fake_folder.sync_once());
    let local = fake_folder.current_local_state();
    assert!(local.find("N/n1").is_some());
    assert!(local.find("N/n2").is_none());
}

#[test]
fn test_options_validity() {
    assert!(!SingleItemDiscoveryOptions::default().is_valid());
    let root = SingleItemDiscoveryOptions {
        discovery_path: "/".to_owned(),
        file_path_relative: "a".to_owned(),
        discovery_dir_item: None,
    };
    assert!(root.is_valid());
    let no_item = SingleItemDiscoveryOptions {
        discovery_path: "A".to_owned(),
        file_path_relative: "A/a".to_owned(),
        discovery_dir_item: None,
    };
    assert!(!no_item.is_valid());
}
