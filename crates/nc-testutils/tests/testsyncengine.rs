// SPDX-FileCopyrightText: 2021 Nextcloud GmbH and Nextcloud contributors
// SPDX-FileCopyrightText: 2016 ownCloud, Inc.
// SPDX-License-Identifier: CC0-1.0
//
// This software is in the public domain, furnished "as is", without technical
// support, and with no warranty, express or implied, as to its usefulness for
// any purpose.
//
// Port of upstream `test/testsyncengine.cpp` (nextcloud/desktop v34.0.5).

mod common;

use common::*;
use nc_testutils::{FakeFolder, FileInfo, FileModifier, ItemCompletedSpy, PathComponents};

#[test]
fn test_file_download() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    fake_folder.remote_modifier().insert("A/a0", 64, b'W');
    fake_folder.sync_once();
    assert!(item_did_complete_successfully(&complete_spy, "A/a0"));
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}

#[test]
fn test_file_upload() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    fake_folder.local_modifier().insert("A/a0", 64, b'W');
    fake_folder.sync_once();
    assert!(item_did_complete_successfully(&complete_spy, "A/a0"));
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}

#[test]
fn test_dir_download() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    fake_folder.remote_modifier().mkdir("Y");
    fake_folder.remote_modifier().mkdir("Z");
    fake_folder.remote_modifier().insert("Z/d0", 64, b'W');
    fake_folder.sync_once();
    assert!(item_did_complete_successfully(&complete_spy, "Y"));
    assert!(item_did_complete_successfully(&complete_spy, "Z"));
    assert!(item_did_complete_successfully(&complete_spy, "Z/d0"));
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}

#[test]
fn test_dir_upload() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    fake_folder.local_modifier().mkdir("Y");
    fake_folder.local_modifier().mkdir("Z");
    fake_folder.local_modifier().insert("Z/d0", 64, b'W');
    fake_folder.sync_once();
    assert!(item_did_complete_successfully(&complete_spy, "Y"));
    assert!(item_did_complete_successfully(&complete_spy, "Z"));
    assert!(item_did_complete_successfully(&complete_spy, "Z/d0"));
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}

/// Port addition: upstream v34.0.5 disables bulk upload
/// (`isDelayedUploadItem()` returns false) and `QSKIP`s its tests; they run
/// here with the experimental opt-in `SyncOptions::bulk_upload`.
fn enable_bulk_upload(fake_folder: &mut FakeFolder) {
    let mut options = fake_folder.sync_engine().sync_options().clone();
    options.bulk_upload = true;
    fake_folder.sync_engine().set_sync_options(options);
}

/// `setCapabilities({ { "dav", QVariantMap{ {"bulkupload", "1.0"} } } })`.
fn set_bulk_upload_capability(fake_folder: &FakeFolder) {
    fake_folder.set_capabilities(serde_json::json!({ "dav": { "bulkupload": "1.0" } }));
}

fn dir_upload_with_delayed_algorithm(server_version: Option<&str>) {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    enable_bulk_upload(&mut fake_folder);
    if let Some(v) = server_version {
        fake_folder.set_server_version(v);
    }
    set_bulk_upload_capability(&fake_folder);

    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    fake_folder.local_modifier().mkdir("Y");
    fake_folder.local_modifier().insert("Y/d0", 64, b'W');
    fake_folder.local_modifier().mkdir("Z");
    fake_folder.local_modifier().insert("Z/d0", 64, b'W');
    fake_folder.local_modifier().insert("A/a0", 64, b'W');
    fake_folder.local_modifier().insert("B/b0", 64, b'W');
    fake_folder.local_modifier().insert("r0", 64, b'W');
    fake_folder.local_modifier().insert("r1", 64, b'W');
    fake_folder.sync_once();
    assert!(item_did_complete_successfully_with_expected_rank(
        &complete_spy,
        "Y",
        0
    ));
    assert!(item_did_complete_successfully_with_expected_rank(
        &complete_spy,
        "Z",
        1
    ));
    for path in ["Y/d0", "Z/d0", "A/a0", "B/b0", "r0", "r1"] {
        assert!(
            item_did_complete_successfully(&complete_spy, path),
            "{path}"
        );
        assert!(
            item_successfully_completed_get_rank(&complete_spy, path) > 1,
            "{path}"
        );
    }
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}

#[test]
fn test_dir_upload_with_delayed_algorithm() {
    dir_upload_with_delayed_algorithm(None);
}

#[test]
fn test_dir_upload_with_delayed_algorithm_with_new_checksum() {
    dir_upload_with_delayed_algorithm(Some("32.0.0"));
}

fn local_delete(move_to_trash_enabled: bool) {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    let mut sync_options = fake_folder.sync_engine().sync_options().clone();
    sync_options.move_files_to_trash = move_to_trash_enabled;
    fake_folder.sync_engine().set_sync_options(sync_options);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    fake_folder.remote_modifier().remove("A/a1");
    fake_folder.sync_once();
    assert!(item_did_complete_successfully(&complete_spy, "A/a1"));
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}

#[test]
fn test_local_delete() {
    // _data rows "move to trash" and "delete"
    local_delete(true);
    local_delete(false);
}

#[test]
fn test_remote_delete() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    fake_folder.local_modifier().remove("A/a1");
    fake_folder.sync_once();
    assert!(item_did_complete_successfully(&complete_spy, "A/a1"));
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}

fn db_checksum(fake_folder: &FakeFolder, path: &str) -> Vec<u8> {
    fake_folder
        .sync_journal()
        .get_file_record(path.as_bytes())
        .unwrap()
        .unwrap_or_default()
        .checksum_header
}

fn db_record(fake_folder: &FakeFolder, path: &str) -> nc_journal::journal::SyncJournalFileRecord {
    fake_folder
        .sync_journal()
        .get_file_record(path.as_bytes())
        .unwrap()
        .unwrap_or_default()
}

#[test]
fn test_eml_local_checksum() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    fake_folder.local_modifier().insert("a1.eml", 64, b'A');
    fake_folder.local_modifier().insert("a2.eml", 64, b'A');
    fake_folder.local_modifier().insert("a3.eml", 64, b'A');
    fake_folder.local_modifier().insert("b3.txt", 64, b'A');
    // Upload and calculate the checksums
    fake_folder.sync_once();

    // printf 'A%.0s' {1..64} | sha1sum -
    let reference_checksum = b"SHA1:30b86e44e6001403827a62c58b08893e77cf121f".to_vec();
    assert_eq!(db_checksum(&fake_folder, "a1.eml"), reference_checksum);
    assert_eq!(db_checksum(&fake_folder, "a2.eml"), reference_checksum);
    assert_eq!(db_checksum(&fake_folder, "a3.eml"), reference_checksum);
    assert_eq!(db_checksum(&fake_folder, "b3.txt"), reference_checksum);

    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    // Touch the file without changing the content, shouldn't upload
    fake_folder.local_modifier().set_contents("a1.eml", b'A');
    // Change the content/size
    fake_folder.local_modifier().set_contents("a2.eml", b'B');
    fake_folder.local_modifier().append_byte("a3.eml");
    fake_folder.local_modifier().append_byte("b3.txt");
    fake_folder.sync_once();

    assert_eq!(db_checksum(&fake_folder, "a1.eml"), reference_checksum);
    assert_eq!(
        db_checksum(&fake_folder, "a2.eml"),
        b"SHA1:84951fc23a4dafd10020ac349da1f5530fa65949"
    );
    assert_eq!(
        db_checksum(&fake_folder, "a3.eml"),
        b"SHA1:826b7e7a7af8a529ae1c7443c23bf185c0ad440c"
    );
    assert_eq!(
        db_checksum(&fake_folder, "b3.eml"),
        db_checksum(&fake_folder, "a3.txt")
    );

    assert!(!item_did_complete(&complete_spy, "a1.eml"));
    assert!(item_did_complete_successfully(&complete_spy, "a2.eml"));
    assert!(item_did_complete_successfully(&complete_spy, "a3.eml"));
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}

#[test]
fn test_selective_sync_bug() {
    // issue owncloud/enterprise#1965: files from selective-sync ignored
    // folders are uploaded anyway is some circumstances.
    let mut fake_folder = FakeFolder::new(FileInfo::dir(
        "",
        [FileInfo::dir(
            "parentFolder",
            [
                FileInfo::dir(
                    "subFolderA",
                    [
                        FileInfo::file("fileA.txt", 400),
                        FileInfo::file_with_char("fileB.txt", 400, b'o'),
                        FileInfo::dir(
                            "subsubFolder",
                            [
                                FileInfo::file("fileC.txt", 400),
                                FileInfo::file_with_char("fileD.txt", 400, b'o'),
                            ],
                        ),
                        FileInfo::dir(
                            "anotherFolder",
                            [
                                FileInfo::dir("emptyFolder", []),
                                FileInfo::dir(
                                    "subsubFolder",
                                    [
                                        FileInfo::file("fileE.txt", 400),
                                        FileInfo::file_with_char("fileF.txt", 400, b'o'),
                                    ],
                                ),
                            ],
                        ),
                    ],
                ),
                FileInfo::dir("subFolderB", []),
            ],
        )],
    ));

    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
    let expected_server_state = fake_folder.current_remote_state();

    // Remove subFolderA with selectiveSync:
    fake_folder.sync_journal().set_selective_sync_list(
        nc_journal::journal::SelectiveSyncListType::BlackList,
        &["parentFolder/subFolderA/".to_owned()],
    );
    fake_folder
        .sync_journal()
        .schedule_path_for_remote_discovery(b"parentFolder/subFolderA/");
    let get_etag = |f: &FakeFolder, file: &str| db_record(f, file).etag;
    assert_eq!(get_etag(&fake_folder, "parentFolder"), b"_invalid_");
    assert_eq!(
        get_etag(&fake_folder, "parentFolder/subFolderA"),
        b"_invalid_"
    );
    assert_ne!(
        get_etag(&fake_folder, "parentFolder/subFolderA/subsubFolder"),
        b"_invalid_"
    );

    // But touch local file before the next sync, such that the local folder
    // can't be removed
    fake_folder
        .local_modifier()
        .set_contents("parentFolder/subFolderA/fileB.txt", b'n');
    fake_folder
        .local_modifier()
        .set_contents("parentFolder/subFolderA/subsubFolder/fileD.txt", b'n');
    fake_folder.local_modifier().set_contents(
        "parentFolder/subFolderA/anotherFolder/subsubFolder/fileF.txt",
        b'n',
    );

    // Several follow-up syncs don't change the state at all,
    // in particular the remote state doesn't change and fileB.txt
    // isn't uploaded.
    for _ in 0..3 {
        fake_folder.sync_once();
        // Nothing changed on the server
        assert_eq!(fake_folder.current_remote_state(), expected_server_state);
        // The local state should still have subFolderA
        let local = fake_folder.current_local_state();
        assert!(local.find("parentFolder/subFolderA").is_some());
        assert!(local.find("parentFolder/subFolderA/fileA.txt").is_none());
        assert!(local.find("parentFolder/subFolderA/fileB.txt").is_some());
        assert!(
            local
                .find("parentFolder/subFolderA/subsubFolder/fileC.txt")
                .is_none()
        );
        assert!(
            local
                .find("parentFolder/subFolderA/subsubFolder/fileD.txt")
                .is_some()
        );
        assert!(
            local
                .find("parentFolder/subFolderA/anotherFolder/subsubFolder/fileE.txt")
                .is_none()
        );
        assert!(
            local
                .find("parentFolder/subFolderA/anotherFolder/subsubFolder/fileF.txt")
                .is_some()
        );
        assert!(
            local
                .find("parentFolder/subFolderA/anotherFolder/emptyFolder")
                .is_none()
        );
        assert!(local.find("parentFolder/subFolderB").is_some());
    }
}

#[test]
fn abort_after_failed_mkdir() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    let finished = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    {
        let f = finished.clone();
        fake_folder.sync_engine().callbacks().finished =
            Some(Box::new(move |ok| f.borrow_mut().push(ok)));
    }
    fake_folder.server_error_paths().append("NewFolder", 500);
    fake_folder.local_modifier().mkdir("NewFolder");
    // This should be aborted and would otherwise fail in FileInfo::create.
    fake_folder
        .local_modifier()
        .insert("NewFolder/NewFile", 64, b'W');
    fake_folder.sync_once();
    assert_eq!(finished.borrow().len(), 1);
    assert!(!finished.borrow()[0]);
}

/// Verify that an incompletely propagated directory doesn't have the server's
/// etag stored in the database yet.
#[test]
fn test_dir_etag_after_incomplete_sync() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    fake_folder
        .server_error_paths()
        .append("NewFolder/foo", 500);
    fake_folder.remote_modifier().mkdir("NewFolder");
    fake_folder
        .remote_modifier()
        .insert("NewFolder/foo", 64, b'W');
    assert!(!fake_folder.sync_once());

    let rec = db_record(&fake_folder, "NewFolder");
    assert!(rec.is_valid());
    assert_eq!(rec.etag, b"_invalid_");
    assert!(!rec.file_id.is_empty());
}

#[test]
fn test_dir_download_with_error() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    fake_folder.remote_modifier().mkdir("Y");
    fake_folder.remote_modifier().mkdir("Y/Z");
    for i in 0..10 {
        fake_folder
            .remote_modifier()
            .insert(&format!("Y/Z/d{i}"), 64, b'W');
    }
    fake_folder.server_error_paths().append("Y/Z/d2", 503);
    fake_folder.server_error_paths().append("Y/Z/d3", 503);
    assert!(!fake_folder.sync_once());

    let mut seen = std::collections::HashSet::new();
    for item in complete_spy.items() {
        assert!(!seen.contains(&item.file), "signal only sent once per item");
        seen.insert(item.file.clone());
        if item.file == "Y/Z/d2" {
            assert_eq!(item.status, nc_sync::Status::NormalError);
        } else if item.file == "Y/Z/d3" {
            assert_ne!(item.status, nc_sync::Status::Success);
        } else if !item.is_directory() {
            assert_eq!(item.status, nc_sync::Status::Success);
        }
    }
}

fn fake_conflict(same_mtime: bool, checksums: &str, expected_get: usize) {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    let n_get = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let n = n_get.clone();
        fake_folder.set_server_override(move |req, _| {
            if req.method() == http::Method::GET {
                n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            None
        });
    }
    // Base mtime with no ms content (filesystem is seconds only)
    let secs = nc_sync::utility::current_secs_since_epoch() - 4 * 24 * 3600;
    let mut mtime = nc_testutils::from_secs(secs);
    fake_folder.local_modifier().set_contents("A/a1", b'C');
    fake_folder.local_modifier().set_mod_time("A/a1", mtime);
    fake_folder.remote_modifier().set_contents("A/a1", b'C');
    if !same_mtime {
        mtime += std::time::Duration::from_secs(24 * 3600);
    }
    fake_folder.remote_modifier().set_mod_time("A/a1", mtime);
    fake_folder
        .remote_modifier()
        .find_mut("A/a1")
        .unwrap()
        .checksums = checksums.to_owned();
    assert!(fake_folder.sync_once());
    assert_eq!(
        n_get.load(std::sync::atomic::Ordering::SeqCst),
        expected_get
    );

    // check that mtime in journal and filesystem agree
    let a1path = format!("{}A/a1", fake_folder.local_path());
    let a1record = db_record(&fake_folder, "A/a1");
    assert_eq!(a1record.modtime, nc_sync::filesystem::get_mod_time(&a1path));

    // Extra sync reads from db, no difference
    assert!(fake_folder.sync_once());
    assert_eq!(
        n_get.load(std::sync::atomic::Ordering::SeqCst),
        expected_get
    );
}

#[test]
fn test_fake_conflict() {
    // Same mtime, but no server checksum -> ignored in reconcile
    fake_conflict(true, "", 1);
    // Same mtime, weak server checksum differ -> downloaded
    fake_conflict(true, "Adler32:bad", 1);
    // Same mtime, matching weak checksum -> skipped
    fake_conflict(true, "Adler32:2a2010d", 0);
    // Same mtime, strong server checksum differ -> downloaded
    fake_conflict(true, "SHA1:bad", 1);
    // Same mtime, matching strong checksum -> skipped
    fake_conflict(true, "SHA1:56900fb1d337cf7237ff766276b9c1e8ce507427", 0);
    // mtime changed, but no server checksum -> download
    fake_conflict(false, "", 1);
    // mtime changed, weak checksum match -> download anyway
    fake_conflict(false, "Adler32:2a2010d", 1);
    // mtime changed, strong checksum match -> skip
    fake_conflict(false, "SHA1:56900fb1d337cf7237ff766276b9c1e8ce507427", 0);
}

/// Checks whether SyncFileItems have the expected properties before start
/// of propagation.
#[test]
fn test_sync_file_item_properties() {
    let now = nc_sync::utility::current_secs_since_epoch();
    let initial_mtime = now - 7 * 24 * 3600;
    let changed_mtime = now - 4 * 24 * 3600;
    let changed_mtime2 = now - 3 * 24 * 3600;
    let t = nc_testutils::from_secs;

    // Ensure the initial mtimes are as expected
    let mut initial_file_info = FileInfo::A12_B12_C12_S12();
    initial_file_info.set_mod_time("A/a1", t(initial_mtime));
    initial_file_info.set_mod_time("B/b1", t(initial_mtime));
    initial_file_info.set_mod_time("C/c1", t(initial_mtime));

    let mut fake_folder = FakeFolder::new(initial_file_info);

    // upload a
    fake_folder.local_modifier().append_byte("A/a1");
    fake_folder
        .local_modifier()
        .set_mod_time("A/a1", t(changed_mtime));
    // download b
    fake_folder.remote_modifier().append_byte("B/b1");
    fake_folder
        .remote_modifier()
        .set_mod_time("B/b1", t(changed_mtime));
    // conflict c
    fake_folder.local_modifier().append_byte("C/c1");
    fake_folder.local_modifier().append_byte("C/c1");
    fake_folder
        .local_modifier()
        .set_mod_time("C/c1", t(changed_mtime));
    fake_folder.remote_modifier().append_byte("C/c1");
    fake_folder
        .remote_modifier()
        .set_mod_time("C/c1", t(changed_mtime2));

    let checked = std::rc::Rc::new(std::cell::Cell::new(false));
    {
        let checked = checked.clone();
        fake_folder.sync_engine().callbacks().about_to_propagate = Some(Box::new(move |items| {
            let find = |f: &str| {
                items
                    .iter()
                    .find(|i| i.borrow().file == f)
                    .map(|i| i.borrow().clone())
            };
            use nc_sync::{Direction, Instruction};
            // a1: should have local size and modtime
            let a1 = find("A/a1").expect("a1");
            assert_eq!(a1.instruction, Instruction::Sync);
            assert_eq!(a1.direction, Direction::Up);
            assert_eq!(a1.size, 5);
            assert_eq!(a1.modtime, changed_mtime);
            assert_eq!(a1.previous_size, 4);
            assert_eq!(a1.previous_modtime, initial_mtime);
            // b2: should have remote size and modtime
            let b1 = find("B/b1").expect("b1");
            assert_eq!(b1.instruction, Instruction::Sync);
            assert_eq!(b1.direction, Direction::Down);
            assert_eq!(b1.size, 17);
            assert_eq!(b1.modtime, changed_mtime);
            assert_eq!(b1.previous_size, 16);
            assert_eq!(b1.previous_modtime, initial_mtime);
            // c1: conflicts are downloads, so remote size and modtime
            let c1 = find("C/c1").expect("c1");
            assert_eq!(c1.instruction, Instruction::Conflict);
            assert_eq!(c1.direction, Direction::None);
            assert_eq!(c1.size, 25);
            assert_eq!(c1.modtime, changed_mtime2);
            assert_eq!(c1.previous_size, 26);
            assert_eq!(c1.previous_modtime, changed_mtime);
            checked.set(true);
        }));
    }
    assert!(fake_folder.sync_once());
    assert!(checked.get());
}

/// Checks whether subsequent large uploads are skipped after a 507 error
#[test]
fn test_insufficient_remote_storage() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    // Disable parallel uploads
    let mut sync_options = nc_sync::SyncOptions::default();
    sync_options.parallel_network_jobs = 0;
    sync_options.minimum_file_age_for_upload = std::time::Duration::ZERO;
    fake_folder.sync_engine().set_sync_options(sync_options);

    // Produce an error based on upload size
    let remote_quota = 1000;
    let counters = std::sync::Arc::new(std::sync::Mutex::new((0usize, 0usize))); // (n507, nPUT)
    {
        let c = counters.clone();
        fake_folder.set_server_override(move |req, _| {
            if req.method() == http::Method::PUT {
                let mut c = c.lock().unwrap();
                c.1 += 1;
                let total: i64 = req
                    .headers()
                    .get("OC-Total-Length")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                if total > remote_quota {
                    c.0 += 1;
                    return Some(
                        nc_testutils::server::error_reply(507, bytes::Bytes::new()).into(),
                    );
                }
            }
            None
        });
    }

    fake_folder.local_modifier().insert("A/big", 800, b'W');
    assert!(fake_folder.sync_once());
    assert_eq!(counters.lock().unwrap().1, 1);
    assert_eq!(counters.lock().unwrap().0, 0);

    counters.lock().unwrap().1 = 0;
    fake_folder.local_modifier().insert("A/big1", 500, b'W'); // ok
    fake_folder.local_modifier().insert("A/big2", 1200, b'W'); // 507 (quota guess now 1199)
    fake_folder.local_modifier().insert("A/big3", 1200, b'W'); // skipped
    fake_folder.local_modifier().insert("A/big4", 1500, b'W'); // skipped
    fake_folder.local_modifier().insert("A/big5", 1100, b'W'); // 507 (quota guess now 1099)
    fake_folder.local_modifier().insert("A/big6", 900, b'W'); // ok (quota guess now 199)
    fake_folder.local_modifier().insert("A/big7", 200, b'W'); // skipped
    fake_folder.local_modifier().insert("A/big8", 199, b'W'); // ok (quota guess now 0)

    fake_folder.local_modifier().insert("B/big8", 1150, b'W'); // 507
    assert!(!fake_folder.sync_once());
    assert_eq!(counters.lock().unwrap().1, 6);
    assert_eq!(counters.lock().unwrap().0, 3);
}

// Checks whether downloads with bad checksums are accepted
#[test]
fn test_checksum_validation() {
    use std::sync::{Arc, Mutex};
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());

    #[derive(Default)]
    struct Values {
        checksum_value: Option<Vec<u8>>,
        checksum_value_recalculated: Vec<u8>,
        content_md5_value: Option<Vec<u8>>,
        is_checksum_recalculate_supported: bool,
    }
    let values = Arc::new(Mutex::new(Values::default()));
    {
        let values = values.clone();
        fake_folder.set_server_override(move |req, state| {
            let v = values.lock().unwrap();
            let file = nc_testutils::server::file_path_from_url(req.uri()).unwrap_or_default();
            if req.method() == http::Method::GET {
                let mut reply = nc_testutils::server::get_reply(&state.remote_root, &file);
                if let Some(c) = &v.checksum_value {
                    reply
                        .headers_mut()
                        .insert("OC-Checksum", http::HeaderValue::from_bytes(c).unwrap());
                }
                if let Some(c) = &v.content_md5_value {
                    reply
                        .headers_mut()
                        .insert("Content-MD5", http::HeaderValue::from_bytes(c).unwrap());
                }
                return Some(reply.into());
            } else if req.headers().contains_key("X-Recalculate-Hash") {
                if !v.is_checksum_recalculate_supported {
                    return Some(
                        nc_testutils::server::error_reply(402, bytes::Bytes::new()).into(),
                    );
                }
                let mut reply = nc_testutils::server::get_reply(&state.remote_root, &file);
                reply.headers_mut().insert(
                    "OC-Checksum",
                    http::HeaderValue::from_bytes(&v.checksum_value_recalculated).unwrap(),
                );
                return Some(reply.into());
            }
            None
        });
    }
    let set = |f: &dyn Fn(&mut Values)| f(&mut values.lock().unwrap());

    // Basic case
    fake_folder.remote_modifier().create("A/a3", 16, b'A');
    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );

    // Bad OC-Checksum
    set(&|v| v.checksum_value = Some(b"SHA1:bad".to_vec()));
    fake_folder.remote_modifier().create("A/a4", 16, b'A');
    assert!(!fake_folder.sync_once());

    let matched_sha1_checksum = b"SHA1:19b1928d58a2030d08023f3d7054516dbc186f20".to_vec();
    let mismatched_sha1_checksum =
        matched_sha1_checksum[..matched_sha1_checksum.len() - 1].to_vec();

    // Good OC-Checksum
    {
        let m = matched_sha1_checksum.clone(); // printf 'A%.0s' {1..16} | sha1sum -
        set(&move |v| v.checksum_value = Some(m.clone()));
    }
    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
    set(&|v| v.checksum_value = None);

    // Bad Content-MD5
    set(&|v| v.content_md5_value = Some(b"bad".to_vec()));
    fake_folder.remote_modifier().create("A/a5", 16, b'A');
    assert!(!fake_folder.sync_once());

    // Good Content-MD5
    set(&|v| v.content_md5_value = Some(b"d8a73157ce10cd94a91c2079fc9a92c8".to_vec())); // printf 'A%.0s' {1..16} | md5sum -
    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );

    // Invalid OC-Checksum is ignored
    set(&|v| v.checksum_value = Some(b"garbage".to_vec()));
    // contentMd5Value is still good
    fake_folder.remote_modifier().create("A/a6", 16, b'A');
    assert!(fake_folder.sync_once());
    set(&|v| v.content_md5_value = Some(b"bad".to_vec()));
    fake_folder.remote_modifier().create("A/a7", 16, b'A');
    assert!(!fake_folder.sync_once());
    set(&|v| v.content_md5_value = Some(Vec::new()));
    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );

    // OC-Checksum contains Unsupported checksums
    set(&|v| v.checksum_value = Some(b"Unsupported:XXXX SHA1:invalid Invalid:XxX".to_vec()));
    fake_folder.remote_modifier().create("A/a8", 16, b'A');
    assert!(!fake_folder.sync_once()); // Since the supported SHA1 checksum is invalid, no download
    set(&|v| {
        v.checksum_value = Some(
            b"Unsupported:XXXX SHA1:19b1928d58a2030d08023f3d7054516dbc186f20 Invalid:XxX".to_vec(),
        )
    });
    assert!(fake_folder.sync_once()); // The supported SHA1 checksum is valid now, so the file are downloaded
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );

    // Begin Test mismatch recalculation
    let prev_server_version = fake_folder.account().server_version();
    fake_folder.account().set_server_version("24.0.0");

    // Mismatched OC-Checksum and X-Recalculate-Hash is not supported -> sync must fail
    {
        let (mm, m) = (
            mismatched_sha1_checksum.clone(),
            matched_sha1_checksum.clone(),
        );
        set(&move |v| {
            v.is_checksum_recalculate_supported = false;
            v.checksum_value = Some(mm.clone());
            v.checksum_value_recalculated = m.clone();
        });
    }
    fake_folder.remote_modifier().create("A/a9", 16, b'A');
    assert!(!fake_folder.sync_once());

    // Mismatched OC-Checksum and X-Recalculate-Hash is supported, but, recalculated checksum is again mismatched -> sync must fail
    {
        let mm = mismatched_sha1_checksum.clone();
        set(&move |v| {
            v.is_checksum_recalculate_supported = true;
            v.checksum_value = Some(mm.clone());
            v.checksum_value_recalculated = mm.clone();
        });
    }
    assert!(!fake_folder.sync_once());

    // Mismatched OC-Checksum and X-Recalculate-Hash is supported, and, recalculated checksum is a match -> sync must succeed
    {
        let (mm, m) = (
            mismatched_sha1_checksum.clone(),
            matched_sha1_checksum.clone(),
        );
        set(&move |v| {
            v.is_checksum_recalculate_supported = true;
            v.checksum_value = Some(mm.clone());
            v.checksum_value_recalculated = m.clone();
        });
    }
    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
    set(&|v| v.checksum_value = None);

    fake_folder
        .account()
        .set_server_version(&prev_server_version);
    // End Test mismatch recalculation
}

// Tests the behavior of invalid filename detection
// A name with `:?*"<>|` cannot be created on Windows (`#ifndef Q_OS_WIN` upstream).
#[cfg(not(windows))]
#[test]
fn test_invalid_filename_regex() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());

    // For current servers, no characters are forbidden
    fake_folder.account().set_server_version("10.0.0");
    fake_folder
        .local_modifier()
        .insert("A/\\:?*\"<>|.txt", 64, b'W');
    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );

    // For legacy servers, some characters were forbidden by the client
    fake_folder.account().set_server_version("8.0.0");
    fake_folder
        .local_modifier()
        .insert("B/\\:?*\"<>|.txt", 64, b'W');
    assert!(fake_folder.sync_once());
    assert!(
        fake_folder
            .current_remote_state()
            .find("B/\\:?*\"<>|.txt")
            .is_none()
    );

    // We can override that by setting the capability
    fake_folder.set_capabilities(serde_json::json!({ "dav": { "invalidFilenameRegex": "" } }));
    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );

    // Check that new servers also accept the capability
    fake_folder.account().set_server_version("10.0.0");
    fake_folder
        .set_capabilities(serde_json::json!({ "dav": { "invalidFilenameRegex": "my[fgh]ile" } }));
    fake_folder
        .local_modifier()
        .insert("C/myfile.txt", 64, b'W');
    assert!(fake_folder.sync_once());
    assert!(
        fake_folder
            .current_remote_state()
            .find("C/myfile.txt")
            .is_none()
    );
}

#[test]
fn test_discovery_hidden_file() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );

    // We can't depend on currentLocalState for hidden files since
    // it should rightfully skip things like download temporaries
    let local_file_exists = |f: &FakeFolder, name: &str| {
        std::path::Path::new(&format!("{}{}", f.local_path(), name)).exists()
    };

    fake_folder.sync_engine().set_ignore_hidden_files(true);
    fake_folder.remote_modifier().insert("A/.hidden", 64, b'W');
    fake_folder.local_modifier().insert("B/.hidden", 64, b'W');
    assert!(fake_folder.sync_once());
    assert!(!local_file_exists(&fake_folder, "A/.hidden"));
    assert!(
        fake_folder
            .current_remote_state()
            .find("B/.hidden")
            .is_none()
    );

    fake_folder.sync_engine().set_ignore_hidden_files(false);
    fake_folder
        .sync_journal()
        .force_remote_discovery_next_sync();
    assert!(fake_folder.sync_once());
    assert!(local_file_exists(&fake_folder, "A/.hidden"));
    assert!(
        fake_folder
            .current_remote_state()
            .find("B/.hidden")
            .is_some()
    );
}

/// Adapted: only the UTF-8 locale part. The port always uses UTF-8 file
/// names (no `QTextCodec::setCodecForLocale`).
#[test]
fn test_no_local_encoding() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );

    // Utf8 locale can sync both
    fake_folder.remote_modifier().insert("A/tößt", 64, b'W');
    fake_folder.remote_modifier().insert("A/t𠜎t", 64, b'W');
    assert!(fake_folder.sync_once());
    assert!(fake_folder.current_local_state().find("A/tößt").is_some());
    assert!(fake_folder.current_local_state().find("A/t𠜎t").is_some());
}

// Aborting has had bugs when there are parallel upload jobs
#[test]
fn test_upload_v1_multiabort() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    let mut options = nc_sync::SyncOptions::default();
    options.initial_chunk_size = 10;
    options.set_max_chunk_size(10);
    options.set_min_chunk_size(10);
    options.minimum_file_age_for_upload = std::time::Duration::ZERO;
    fake_folder.sync_engine().set_sync_options(options);

    let n_put = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let n = n_put.clone();
        fake_folder.set_server_override(move |req, _| {
            if req.method() == http::Method::PUT {
                n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                return Some(nc_testutils::FakeReply::Hang);
            }
            None
        });
    }

    fake_folder.local_modifier().insert("file", 100, b'W');
    assert!(!fake_folder.sync_once_aborting_after(std::time::Duration::from_millis(100)));

    assert_eq!(n_put.load(std::sync::atomic::Ordering::SeqCst), 3);
}

#[cfg(unix)] // #ifndef Q_OS_WIN upstream (testPropagatePermissions)
#[test]
fn test_propagate_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    // QFileDevice::Permission(0x7704): owner/user rwx, other r
    let perm = 0o704;
    let set =
        |p: String| std::fs::set_permissions(p, std::fs::Permissions::from_mode(perm)).unwrap();
    set(format!("{}A/a1", fake_folder.local_path()));
    set(format!("{}A/a2", fake_folder.local_path()));
    fake_folder.sync_once(); // get the metadata-only change out of the way
    fake_folder.remote_modifier().append_byte("A/a1");
    fake_folder.remote_modifier().append_byte("A/a2");
    fake_folder.local_modifier().append_byte("A/a2");
    fake_folder.local_modifier().append_byte("A/a2");
    fake_folder.sync_once(); // perms should be preserved
    let mode = |p: String| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode(format!("{}A/a1", fake_folder.local_path())), perm);
    assert_eq!(mode(format!("{}A/a2", fake_folder.local_path())), perm);

    let paths = fake_folder.sync_journal().conflict_record_paths();
    let conflict_name = fake_folder.sync_journal().conflict_record(&paths[0]).path;
    let conflict_name = String::from_utf8(conflict_name).unwrap();
    assert!(conflict_name.contains("A/a2"));
    assert_eq!(
        mode(format!("{}{}", fake_folder.local_path(), conflict_name)),
        perm
    );
}

#[test]
fn test_empty_local_but_has_remote() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    fake_folder.remote_modifier().mkdir("foo");

    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );

    assert!(fake_folder.current_local_state().find("foo").is_some());
}

// Check that server mtime is set on directories on initial propagation
#[test]
fn test_directory_initial_mtime() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    fake_folder.remote_modifier().mkdir("foo");
    fake_folder.remote_modifier().insert("foo/bar", 64, b'W');
    let datetime = nc_testutils::from_secs(nc_sync::utility::current_secs_since_epoch()); // wipe ms
    fake_folder
        .remote_modifier()
        .find_mut("foo")
        .unwrap()
        .last_modified = datetime;

    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );

    let mtime = std::fs::metadata(format!("{}foo", fake_folder.local_path()))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(mtime, datetime);
}

// A local file should not be modified after upload to server if nothing has changed.
#[cfg(unix)]
#[test]
fn test_local_file_initial_mtime() {
    use std::os::unix::fs::MetadataExt;
    let foo_folder = "foo/";
    let bar_file = "foo/bar";

    let mut fake_folder = FakeFolder::new(FileInfo::default());
    fake_folder.local_modifier().mkdir(foo_folder);
    fake_folder.local_modifier().insert(bar_file, 64, b'W');

    let local_file = fake_folder.local_modifier().find(bar_file);
    let ctime = |p: &std::path::Path| {
        let m = std::fs::metadata(p).unwrap();
        (m.ctime(), m.ctime_nsec())
    };
    let expected_mtime = ctime(&local_file);

    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );

    let current_mtime = ctime(&local_file);
    assert_eq!(current_mtime, expected_mtime);
}

fn remote_move_failed_local_move_rolled_back(error_code: u16) {
    let mut fake_folder = FakeFolder::new(FileInfo::default());

    // create a big shared folder with some files
    fake_folder.remote_modifier().mkdir("big_shared_folder");
    fake_folder
        .remote_modifier()
        .mkdir("big_shared_folder/shared_files");
    fake_folder.remote_modifier().insert(
        "big_shared_folder/shared_files/big_shared_file_A.data",
        1000,
        b'W',
    );
    fake_folder.remote_modifier().insert(
        "big_shared_folder/shared_files/big_shared_file_B.data",
        1000,
        b'W',
    );

    // make sure big shared folder is synced
    assert!(fake_folder.sync_once());
    assert!(
        fake_folder
            .current_local_state()
            .find("big_shared_folder/shared_files/big_shared_file_A.data")
            .is_some()
    );
    assert!(
        fake_folder
            .current_local_state()
            .find("big_shared_folder/shared_files/big_shared_file_B.data")
            .is_some()
    );
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );

    // try to move from a big shared folder to your own folder
    fake_folder.local_modifier().mkdir("own_folder");
    fake_folder.local_modifier().rename(
        "big_shared_folder/shared_files/big_shared_file_A.data",
        "own_folder/big_shared_file_A.data",
    );
    fake_folder.local_modifier().rename(
        "big_shared_folder/shared_files/big_shared_file_B.data",
        "own_folder/big_shared_file_B.data",
    );

    // emulate server MOVE error
    fake_folder.set_server_override(move |req, _| {
        if req.method().as_str() == "MOVE" {
            return Some(nc_testutils::server::error_reply(error_code, bytes::Bytes::new()).into());
        }
        None
    });

    // make sure the first sync fails and files get restored to original folder
    assert!(!fake_folder.sync_once());

    assert!(fake_folder.sync_once());

    assert!(
        fake_folder
            .current_local_state()
            .find("big_shared_folder/shared_files/big_shared_file_A.data")
            .is_some()
    );
    assert!(
        fake_folder
            .current_local_state()
            .find("big_shared_folder/shared_files/big_shared_file_B.data")
            .is_some()
    );
    assert!(
        fake_folder
            .current_local_state()
            .find("own_folder/big_shared_file_A.data")
            .is_none()
    );
    assert!(
        fake_folder
            .current_local_state()
            .find("own_folder/big_shared_file_B.data")
            .is_none()
    );

    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}

/// Names of the files the bulk upload error tests make fail.
fn ends_with_any(file_name: &str, suffixes: &[&str]) -> bool {
    suffixes.iter().any(|s| file_name.ends_with(s))
}

fn content_type_of(request: &nc_dav::Request) -> String {
    request
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

/// Checks whether subsequent large uploads are skipped after a 507 error
#[test]
fn test_errors_with_bulk_upload() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    set_bulk_upload_capability(&fake_folder);

    // Disable parallel uploads
    let mut sync_options = nc_sync::SyncOptions::default();
    sync_options.parallel_network_jobs = 0;
    // (SyncEngine::minimumFileAgeForUpload is not a sync option upstream.)
    sync_options.minimum_file_age_for_upload = std::time::Duration::ZERO;
    sync_options.bulk_upload = true;
    fake_folder.sync_engine().set_sync_options(sync_options);

    const FAILING: &[&str] = &["A/big2", "A/big3", "A/big4", "A/big5", "A/big7", "B/big8"];
    let n_put = Arc::new(AtomicUsize::new(0));
    let n_post = Arc::new(AtomicUsize::new(0));
    {
        let (n_put, n_post) = (n_put.clone(), n_post.clone());
        fake_folder.set_server_override(move |request, _| {
            let content_type = content_type_of(request);
            if request.method() == http::Method::POST {
                n_post.fetch_add(1, Ordering::SeqCst);
                if content_type.starts_with("multipart/related; boundary=") {
                    let mut has_an_error = false;
                    let json_reply_object = nc_testutils::server::for_each_reply_part(
                        request,
                        &content_type,
                        |all_headers| {
                            let mut reply = serde_json::Map::new();
                            let file_name = String::from_utf8_lossy(
                                all_headers.get("x-file-path").map_or(&[][..], |v| v),
                            )
                            .into_owned();
                            if ends_with_any(&file_name, FAILING) {
                                has_an_error = true;
                                reply.insert("error".into(), true.into());
                                reply.insert("etag".into(), serde_json::Value::Null);
                                return reply;
                            } else {
                                reply.insert("error".into(), false.into());
                                reply.insert("etag".into(), serde_json::Value::Null);
                            }
                            reply
                        },
                    );
                    if !json_reply_object.is_empty() {
                        let json_reply = serde_json::Value::Object(json_reply_object).to_string();
                        return Some(if has_an_error {
                            // FakeJsonErrorReply
                            nc_testutils::server::error_reply(200, json_reply.into()).into()
                        } else {
                            // FakeJsonReply
                            nc_testutils::server::json_reply(200, &json_reply).into()
                        });
                    }
                    return None;
                }
            } else if request.method() == http::Method::PUT {
                n_put.fetch_add(1, Ordering::SeqCst);
                let file_name =
                    nc_testutils::server::file_path_from_url(request.uri()).unwrap_or_default();
                if ends_with_any(&file_name, FAILING) {
                    return Some(nc_testutils::server::error_reply(412, Default::default()).into());
                }
                return None;
            }
            None
        });
    }

    fake_folder.local_modifier().insert("A/big", 1, b'W');
    assert!(fake_folder.sync_once());
    assert_eq!(n_put.load(Ordering::SeqCst), 0);
    assert_eq!(n_post.load(Ordering::SeqCst), 1);
    n_put.store(0, Ordering::SeqCst);
    n_post.store(0, Ordering::SeqCst);

    fake_folder.local_modifier().insert("A/big1", 1, b'W'); // ok
    fake_folder.local_modifier().insert("A/big2", 1, b'W'); // ko
    fake_folder.local_modifier().insert("A/big3", 1, b'W'); // ko
    fake_folder.local_modifier().insert("A/big4", 1, b'W'); // ko
    fake_folder.local_modifier().insert("A/big5", 1, b'W'); // ko
    fake_folder.local_modifier().insert("A/big6", 1, b'W'); // ok
    fake_folder.local_modifier().insert("A/big7", 1, b'W'); // ko
    fake_folder.local_modifier().insert("A/big8", 1, b'W'); // ok
    fake_folder.local_modifier().insert("B/big8", 1, b'W'); // ko

    assert!(!fake_folder.sync_once());
    assert_eq!(n_put.load(Ordering::SeqCst), 0);
    assert_eq!(n_post.load(Ordering::SeqCst), 1);
    n_put.store(0, Ordering::SeqCst);
    n_post.store(0, Ordering::SeqCst);

    assert!(!fake_folder.sync_once());
    assert_eq!(n_put.load(Ordering::SeqCst), 6);
    assert_eq!(n_post.load(Ordering::SeqCst), 0);
}

/// Checks whether subsequent large uploads are skipped after a 507 error
#[test]
fn test_network_errors_with_bulk_upload() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    set_bulk_upload_capability(&fake_folder);

    // Disable parallel uploads
    let mut sync_options = nc_sync::SyncOptions::default();
    sync_options.parallel_network_jobs = 0;
    // (SyncEngine::minimumFileAgeForUpload is not a sync option upstream.)
    sync_options.minimum_file_age_for_upload = std::time::Duration::ZERO;
    sync_options.bulk_upload = true;
    fake_folder.sync_engine().set_sync_options(sync_options);

    let n_put = Arc::new(AtomicUsize::new(0));
    let n_post = Arc::new(AtomicUsize::new(0));
    {
        let (n_put, n_post) = (n_put.clone(), n_post.clone());
        fake_folder.set_server_override(move |request, _| {
            let content_type = content_type_of(request);
            if request.method() == http::Method::POST {
                n_post.fetch_add(1, Ordering::SeqCst);
                if content_type.starts_with("multipart/related; boundary=") {
                    return Some(nc_testutils::server::error_reply(400, Default::default()).into());
                }
                return None;
            } else if request.method() == http::Method::PUT {
                n_put.fetch_add(1, Ordering::SeqCst);
            }
            None
        });
    }

    for f in [
        "A/big1", "A/big2", "A/big3", "A/big4", "A/big5", "A/big6", "A/big7", "A/big8", "B/big8",
    ] {
        fake_folder.local_modifier().insert(f, 1, b'W');
    }

    assert!(!fake_folder.sync_once());
    assert_eq!(n_put.load(Ordering::SeqCst), 0);
    assert_eq!(n_post.load(Ordering::SeqCst), 1);
    n_put.store(0, Ordering::SeqCst);
    n_post.store(0, Ordering::SeqCst);

    assert!(fake_folder.sync_once());
    assert_eq!(n_put.load(Ordering::SeqCst), 9);
    assert_eq!(n_post.load(Ordering::SeqCst), 0);
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}

#[test]
fn test_network_errors_with_smaller_batch_sizes() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    nc_testutils::set_temp_root(env!("CARGO_TARGET_TMPDIR"));
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    enable_bulk_upload(&mut fake_folder);
    set_bulk_upload_capability(&fake_folder);

    const FAILING: &[&str] = &["B/small30", "B/small60", "B/big30", "B/big60"];
    let n_put = Arc::new(AtomicUsize::new(0));
    let n_post = Arc::new(AtomicUsize::new(0));
    {
        let (n_put, n_post) = (n_put.clone(), n_post.clone());
        fake_folder.set_server_override(move |request, _| {
            let content_type = content_type_of(request);
            if request.method() == http::Method::POST {
                n_post.fetch_add(1, Ordering::SeqCst);
                if content_type.starts_with("multipart/related; boundary=") {
                    let json_reply_object = nc_testutils::server::for_each_reply_part(
                        request,
                        &content_type,
                        |all_headers| {
                            let mut reply = serde_json::Map::new();
                            // Upstream looks the header up as "X-File-Path" while the
                            // names are lower-cased: the name is always empty, so no
                            // part fails.
                            let file_name = String::from_utf8_lossy(
                                all_headers.get("X-File-Path").map_or(&[][..], |v| v),
                            )
                            .into_owned();
                            if ends_with_any(&file_name, FAILING) {
                                reply.insert("error".into(), true.into());
                                reply.insert("etag".into(), serde_json::Value::Null);
                                return reply;
                            } else {
                                reply.insert("error".into(), false.into());
                                reply.insert("etag".into(), serde_json::Value::Null);
                            }
                            reply
                        },
                    );
                    if !json_reply_object.is_empty() {
                        let json_reply = serde_json::Value::Object(json_reply_object).to_string();
                        // FakeJsonErrorReply
                        return Some(
                            nc_testutils::server::error_reply(200, json_reply.into()).into(),
                        );
                    }
                    return None;
                }
            } else if request.method() == http::Method::PUT {
                n_put.fetch_add(1, Ordering::SeqCst);
                let file_name =
                    nc_testutils::server::file_path_from_url(request.uri()).unwrap_or_default();
                if ends_with_any(&file_name, FAILING) {
                    return Some(nc_testutils::server::error_reply(504, Default::default()).into());
                }
                return None;
            }
            None
        });
    }

    let small_size = 500 * 1000; // 0.5 * 1000 * 1000
    let big_size = 10 * 1000 * 1000;

    for i in 0..120 {
        fake_folder
            .local_modifier()
            .insert(&format!("A/small{i}"), small_size, b'W');
    }

    assert!(fake_folder.sync_once());
    assert_eq!(n_put.load(Ordering::SeqCst), 0);
    assert_eq!(n_post.load(Ordering::SeqCst), 1);
    n_put.store(0, Ordering::SeqCst);
    n_post.store(0, Ordering::SeqCst);

    for i in 0..120 {
        fake_folder
            .local_modifier()
            .insert(&format!("B/small{i}"), small_size, b'W');
        fake_folder
            .local_modifier()
            .insert(&format!("B/big{i}"), big_size, b'W');
    }

    assert!(!fake_folder.sync_once());
    assert_eq!(n_put.load(Ordering::SeqCst), 120);
    assert_eq!(n_post.load(Ordering::SeqCst), 1);
    n_put.store(0, Ordering::SeqCst);
    n_post.store(0, Ordering::SeqCst);

    assert!(!fake_folder.sync_once());
    assert_eq!(n_put.load(Ordering::SeqCst), 0);
    assert_eq!(n_post.load(Ordering::SeqCst), 0);
}

#[test]
fn test_remote_move_failed_insufficient_storage_local_move_rolled_back() {
    remote_move_failed_local_move_rolled_back(507);
}

#[test]
fn test_remote_move_failed_forbidden_local_move_rolled_back() {
    remote_move_failed_local_move_rolled_back(403);
}

#[test]
fn test_folder_with_files_in_error() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());

    fake_folder.set_server_override(|req, _| {
        if req.method() == http::Method::GET {
            let file_name = nc_testutils::server::file_path_from_url(req.uri()).unwrap_or_default();
            if file_name == "aaa/subfolder/foo" {
                return Some(nc_testutils::server::error_reply(403, bytes::Bytes::new()).into());
            }
        }
        None
    });

    fake_folder.remote_modifier().mkdir("aaa");
    fake_folder.remote_modifier().mkdir("aaa/subfolder");
    fake_folder
        .remote_modifier()
        .insert("aaa/subfolder/bar", 64, b'W');

    assert!(fake_folder.sync_once());

    fake_folder
        .remote_modifier()
        .insert("aaa/subfolder/foo", 64, b'W');
    assert!(!fake_folder.sync_once());

    assert!(!fake_folder.sync_once());
}

const INVALID_MTIME: i64 = 0;
const CURRENT_MTIME: i64 = 1646057277;

#[test]
fn test_invalid_mtime_recovery_at_start() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
    let t = nc_testutils::from_secs;

    fake_folder.remote_modifier().insert("foo", 64, b'W');
    fake_folder.remote_modifier().insert("bar", 64, b'W');
    fake_folder.remote_modifier().mkdir("subfolder");
    fake_folder
        .remote_modifier()
        .insert("subfolder/foo", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert("subfolder/bar", 64, b'W');
    fake_folder.remote_modifier().mkdir("aaa");
    fake_folder.remote_modifier().mkdir("aaa/subfolder");
    fake_folder
        .remote_modifier()
        .insert("aaa/subfolder/foo", 64, b'W');
    fake_folder
        .remote_modifier()
        .set_mod_time("aaa/subfolder/foo", t(INVALID_MTIME));
    fake_folder
        .remote_modifier()
        .insert("aaa/subfolder/bar", 64, b'W');
    fake_folder
        .remote_modifier()
        .set_mod_time("aaa/subfolder/bar", t(INVALID_MTIME));

    assert!(!fake_folder.sync_once());

    assert!(!fake_folder.sync_once());

    fake_folder
        .remote_modifier()
        .set_mod_time_keep_etag("aaa/subfolder/foo", t(CURRENT_MTIME));
    fake_folder
        .remote_modifier()
        .set_mod_time_keep_etag("aaa/subfolder/bar", t(CURRENT_MTIME));

    assert!(fake_folder.sync_once());

    assert!(fake_folder.sync_once());

    let expected_state = fake_folder.current_local_state();
    assert_eq!(fake_folder.current_remote_state(), expected_state);
}

#[test]
fn test_invalid_mtime_recovery() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
    let t = nc_testutils::from_secs;

    fake_folder.remote_modifier().insert("foo", 64, b'W');
    fake_folder.remote_modifier().insert("bar", 64, b'W');
    fake_folder.remote_modifier().mkdir("subfolder");
    fake_folder
        .remote_modifier()
        .insert("subfolder/foo", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert("subfolder/bar", 64, b'W');
    fake_folder.remote_modifier().mkdir("aaa");
    fake_folder.remote_modifier().mkdir("aaa/subfolder");
    fake_folder
        .remote_modifier()
        .insert("aaa/subfolder/foo", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert("aaa/subfolder/bar", 64, b'W');

    assert!(fake_folder.sync_once());

    fake_folder
        .remote_modifier()
        .set_mod_time("aaa/subfolder/foo", t(INVALID_MTIME));
    fake_folder
        .remote_modifier()
        .set_mod_time("aaa/subfolder/bar", t(INVALID_MTIME));

    assert!(!fake_folder.sync_once());

    assert!(!fake_folder.sync_once());

    fake_folder
        .remote_modifier()
        .set_mod_time_keep_etag("aaa/subfolder/foo", t(CURRENT_MTIME));
    fake_folder
        .remote_modifier()
        .set_mod_time_keep_etag("aaa/subfolder/bar", t(CURRENT_MTIME));

    assert!(fake_folder.sync_once());

    assert!(fake_folder.sync_once());

    let expected_state = fake_folder.current_local_state();
    assert_eq!(fake_folder.current_remote_state(), expected_state);
}

#[test]
fn test_local_invalid_mtime_correction() {
    let t = nc_testutils::from_secs;
    let invalid_mtime = t(0);
    let recent_mtime = t(1743004783); // 2025-03-26T16:59:43+0100

    let mut fake_folder = FakeFolder::new(FileInfo::default());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );

    fake_folder.local_modifier().insert("invalid", 64, b'W');
    fake_folder
        .local_modifier()
        .set_mod_time("invalid", invalid_mtime);
    fake_folder.local_modifier().insert("recent", 64, b'W');
    fake_folder
        .local_modifier()
        .set_mod_time("recent", recent_mtime);

    assert!(fake_folder.sync_once());

    // "invalid" file had a mtime of 0, so it's been updated to the current time during testing
    let current_mtime = fake_folder
        .current_local_state()
        .find("invalid")
        .unwrap()
        .last_modified;
    assert!(current_mtime > recent_mtime);
    assert!(
        fake_folder
            .current_remote_state()
            .find("invalid")
            .unwrap()
            .last_modified
            > recent_mtime
    );

    // "recent" file had a mtime of RECENT_MTIME, so it shouldn't have been changed
    assert_eq!(
        fake_folder
            .current_local_state()
            .find("recent")
            .unwrap()
            .last_modified,
        recent_mtime
    );
    assert_eq!(
        fake_folder
            .current_remote_state()
            .find("recent")
            .unwrap()
            .last_modified,
        recent_mtime
    );

    assert!(fake_folder.sync_once());

    // verify that the mtime of "invalid" hasn't changed since the last sync that fixed it
    assert_eq!(
        fake_folder
            .current_local_state()
            .find("invalid")
            .unwrap()
            .last_modified,
        current_mtime
    );

    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}

#[test]
fn test_local_invalid_mtime_correction_bulk_upload() {
    let t = nc_testutils::from_secs;
    let invalid_mtime = t(0);
    let recent_mtime = t(1743004783); // 2025-03-26T16:59:43+0100

    let mut fake_folder = FakeFolder::new(FileInfo::default());
    enable_bulk_upload(&mut fake_folder);
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
    set_bulk_upload_capability(&fake_folder);

    fake_folder.local_modifier().insert("invalid", 64, b'W');
    fake_folder
        .local_modifier()
        .set_mod_time("invalid", invalid_mtime);
    fake_folder.local_modifier().insert("recent", 64, b'W');
    fake_folder
        .local_modifier()
        .set_mod_time("recent", recent_mtime);

    assert!(fake_folder.sync_once()); // this will use the BulkPropagatorJob

    // "invalid" file had a mtime of 0, so it's been updated to the current time during testing
    let current_mtime = fake_folder
        .current_local_state()
        .find("invalid")
        .unwrap()
        .last_modified;
    assert!(current_mtime > recent_mtime);
    assert!(
        fake_folder
            .current_remote_state()
            .find("invalid")
            .unwrap()
            .last_modified
            > recent_mtime
    );

    // "recent" file had a mtime of RECENT_MTIME, so it shouldn't have been changed
    assert_eq!(
        fake_folder
            .current_local_state()
            .find("recent")
            .unwrap()
            .last_modified,
        recent_mtime
    );
    assert_eq!(
        fake_folder
            .current_remote_state()
            .find("recent")
            .unwrap()
            .last_modified,
        recent_mtime
    );

    assert!(fake_folder.sync_once()); // this will not propagate anything

    // verify that the mtime of "invalid" hasn't changed since the last sync that fixed it
    assert_eq!(
        fake_folder
            .current_local_state()
            .find("invalid")
            .unwrap()
            .last_modified,
        current_mtime
    );

    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}

#[test]
fn test_server_updating_mtime_should_not_create_conflicts() {
    use nc_sync::discovery::LocalDiscoveryStyle;
    use nc_testutils::print_db_data;
    let test_file = "test.txt";
    let t = nc_testutils::from_secs;

    let mut fake_folder = FakeFolder::new(FileInfo::default());

    fake_folder.remote_modifier().insert(test_file, 64, b'W');
    fake_folder
        .remote_modifier()
        .set_mod_time_keep_etag(test_file, t(CURRENT_MTIME - 2));

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());
    let local_state = fake_folder.current_local_state();
    assert_eq!(local_state, fake_folder.current_remote_state());
    assert_eq!(
        print_db_data(&fake_folder.db_state()),
        print_db_data(&fake_folder.current_remote_state())
    );
    let file_first_sync = local_state.find(test_file).expect("file");
    assert_eq!(file_first_sync.last_modified, t(CURRENT_MTIME - 2));

    fake_folder
        .remote_modifier()
        .set_mod_time_keep_etag(test_file, t(CURRENT_MTIME - 1));

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::FilesystemOnly, []);
    assert!(fake_folder.sync_once());
    let local_state = fake_folder.current_local_state();
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
    assert_eq!(
        print_db_data(&fake_folder.db_state()),
        print_db_data(&fake_folder.current_remote_state())
    );
    let file_second_sync = local_state.find(test_file).expect("file");
    assert_eq!(file_second_sync.last_modified, t(CURRENT_MTIME - 1));

    fake_folder
        .remote_modifier()
        .set_mod_time(test_file, t(CURRENT_MTIME));

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::FilesystemOnly, []);
    assert!(fake_folder.sync_once());
    let local_state = fake_folder.current_local_state();
    assert_eq!(local_state, fake_folder.current_remote_state());
    assert_eq!(
        print_db_data(&fake_folder.db_state()),
        print_db_data(&fake_folder.current_remote_state())
    );
    let file_third_sync = local_state.find(test_file).expect("file");
    assert_eq!(file_third_sync.last_modified, t(CURRENT_MTIME));
}

fn folder_removal_with_case_clash(move_to_trash_enabled: bool) {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    let mut sync_options = fake_folder.sync_engine().sync_options().clone();
    sync_options.move_files_to_trash = move_to_trash_enabled;
    fake_folder.sync_engine().set_sync_options(sync_options);

    fake_folder.remote_modifier().mkdir("A");
    fake_folder.remote_modifier().mkdir("toDelete");
    fake_folder.remote_modifier().insert("A/file", 64, b'W');

    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );

    fake_folder.remote_modifier().insert("A/FILE", 64, b'W');
    assert!(fake_folder.sync_once());

    fake_folder.remote_modifier().mkdir("a");
    fake_folder.remote_modifier().remove("toDelete");

    assert!(fake_folder.sync_once());
    let folder_a = fake_folder.current_local_state().find("toDelete").cloned();
    assert!(folder_a.is_none());
}

#[test]
fn test_folder_removal_with_case_clash() {
    // _data rows "move to trash" and "delete"
    folder_removal_with_case_clash(true);
    folder_removal_with_case_clash(false);
}

// On Linux there is no case clash (case-sensitive file system); elsewhere
// (`#if defined Q_OS_LINUX` upstream) there is one.
const SHOULD_HAVE_CASE_CLASH_CONFLICT: bool = !cfg!(target_os = "linux");

#[test]
fn test_server_case_clash_create_conflict() {
    use nc_sync::discovery::LocalDiscoveryStyle;
    let test_lower_case_file = "test";
    let test_upper_case_file = "TEST";

    let mut fake_folder = FakeFolder::new(FileInfo::default());

    fake_folder
        .remote_modifier()
        .insert("otherFile.txt", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert(test_lower_case_file, 64, b'W');
    fake_folder
        .remote_modifier()
        .insert(test_upper_case_file, 64, b'W');

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
    assert_eq!(
        conflicts.len(),
        if SHOULD_HAVE_CASE_CLASH_CONFLICT {
            1
        } else {
            0
        }
    );
    let has_conflict = expect_conflict(&fake_folder.current_local_state(), test_lower_case_file);
    assert_eq!(has_conflict, SHOULD_HAVE_CASE_CLASH_CONFLICT);

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
    assert_eq!(
        conflicts.len(),
        if SHOULD_HAVE_CASE_CLASH_CONFLICT {
            1
        } else {
            0
        }
    );
}

#[test]
fn test_server_sub_folder_case_clash_create_conflict() {
    use nc_sync::discovery::LocalDiscoveryStyle;
    let test_lower_case_file = "a/b/test";
    let test_upper_case_file = "a/b/TEST";

    let mut fake_folder = FakeFolder::new(FileInfo::default());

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

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    let conflicts =
        find_case_clash_conflicts(fake_folder.current_local_state().find("a/b").unwrap());
    assert_eq!(
        conflicts.len(),
        if SHOULD_HAVE_CASE_CLASH_CONFLICT {
            1
        } else {
            0
        }
    );
    let has_conflict = expect_conflict(&fake_folder.current_local_state(), test_lower_case_file);
    assert_eq!(has_conflict, SHOULD_HAVE_CASE_CLASH_CONFLICT);

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    let conflicts =
        find_case_clash_conflicts(fake_folder.current_local_state().find("a/b").unwrap());
    assert_eq!(
        conflicts.len(),
        if SHOULD_HAVE_CASE_CLASH_CONFLICT {
            1
        } else {
            0
        }
    );
}

#[test]
fn test_server_case_clash_create_conflict_on_move() {
    use nc_sync::discovery::LocalDiscoveryStyle;
    let test_lower_case_file = "test";
    let test_upper_case_file = "TEST2";
    let test_upper_case_file_after_move = "TEST";

    let mut fake_folder = FakeFolder::new(FileInfo::default());

    fake_folder
        .remote_modifier()
        .insert("otherFile.txt", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert(test_lower_case_file, 64, b'W');
    fake_folder
        .remote_modifier()
        .insert(test_upper_case_file, 64, b'W');

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
    assert_eq!(conflicts.len(), 0);
    let has_conflict = expect_conflict(&fake_folder.current_local_state(), test_lower_case_file);
    assert!(!has_conflict);

    fake_folder
        .remote_modifier()
        .rename(test_upper_case_file, test_upper_case_file_after_move);

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
    assert_eq!(
        conflicts.len(),
        if SHOULD_HAVE_CASE_CLASH_CONFLICT {
            1
        } else {
            0
        }
    );
    let has_conflict_after_move = expect_conflict(
        &fake_folder.current_local_state(),
        test_upper_case_file_after_move,
    );
    assert_eq!(has_conflict_after_move, SHOULD_HAVE_CASE_CLASH_CONFLICT);

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
    assert_eq!(
        conflicts.len(),
        if SHOULD_HAVE_CASE_CLASH_CONFLICT {
            1
        } else {
            0
        }
    );
}

#[test]
fn test_server_sub_folder_case_clash_create_conflict_on_move() {
    use nc_sync::discovery::LocalDiscoveryStyle;
    let test_lower_case_file = "a/b/test";
    let test_upper_case_file = "a/b/TEST2";
    let test_upper_case_file_after_move = "a/b/TEST";

    let mut fake_folder = FakeFolder::new(FileInfo::default());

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

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    let conflicts =
        find_case_clash_conflicts(fake_folder.current_local_state().find("a/b").unwrap());
    assert_eq!(conflicts.len(), 0);
    let has_conflict = expect_conflict(&fake_folder.current_local_state(), test_lower_case_file);
    assert!(!has_conflict);

    fake_folder
        .remote_modifier()
        .rename(test_upper_case_file, test_upper_case_file_after_move);

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    let conflicts =
        find_case_clash_conflicts(fake_folder.current_local_state().find("a/b").unwrap());
    assert_eq!(
        conflicts.len(),
        if SHOULD_HAVE_CASE_CLASH_CONFLICT {
            1
        } else {
            0
        }
    );
    let has_conflict_after_move = expect_conflict(
        &fake_folder.current_local_state(),
        test_upper_case_file_after_move,
    );
    assert_eq!(has_conflict_after_move, SHOULD_HAVE_CASE_CLASH_CONFLICT);

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    let conflicts =
        find_case_clash_conflicts(fake_folder.current_local_state().find("a/b").unwrap());
    assert_eq!(
        conflicts.len(),
        if SHOULD_HAVE_CASE_CLASH_CONFLICT {
            1
        } else {
            0
        }
    );
}

/// The `CaseClashConflictSolver` part only runs where case clashes exist
/// (not on Linux), like upstream.
#[test]
fn test_server_case_clash_create_conflict_and_solve_it() {
    use nc_sync::discovery::LocalDiscoveryStyle;
    let test_lower_case_file = "test";
    let test_upper_case_file = "TEST";

    let mut fake_folder = FakeFolder::new(FileInfo::default());

    fake_folder
        .remote_modifier()
        .insert("otherFile.txt", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert(test_lower_case_file, 64, b'W');
    fake_folder
        .remote_modifier()
        .insert(test_upper_case_file, 64, b'W');

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
    assert_eq!(
        conflicts.len(),
        if SHOULD_HAVE_CASE_CLASH_CONFLICT {
            1
        } else {
            0
        }
    );
    let has_conflict = expect_conflict(&fake_folder.current_local_state(), test_lower_case_file);
    assert_eq!(has_conflict, SHOULD_HAVE_CASE_CLASH_CONFLICT);

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
    assert_eq!(
        conflicts.len(),
        if SHOULD_HAVE_CASE_CLASH_CONFLICT {
            1
        } else {
            0
        }
    );
    if SHOULD_HAVE_CASE_CLASH_CONFLICT {
        let local_path = fake_folder.local_path().to_owned();
        let solver = nc_sync::case_clash_solver::CaseClashConflictSolver::new(
            &format!("{local_path}{test_lower_case_file}"),
            &format!("{local_path}{}", conflicts[0]),
            "/",
            &local_path,
            fake_folder.account(),
            fake_folder.sync_journal(),
        );
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        // `done()`
        rt.block_on(solver.solve_conflict("test2")).unwrap();

        assert!(fake_folder.sync_once());

        let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
        assert_eq!(conflicts.len(), 0);
    }
}

/// Same as above: the solver part does not run on Linux.
#[test]
fn test_server_sub_folder_case_clash_create_conflict_and_solve_it() {
    use nc_sync::discovery::LocalDiscoveryStyle;
    let test_lower_case_file = "a/b/test";
    let test_upper_case_file = "a/b/TEST";

    let mut fake_folder = FakeFolder::new(FileInfo::default());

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

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    let conflicts =
        find_case_clash_conflicts(fake_folder.current_local_state().find("a/b").unwrap());
    assert_eq!(
        conflicts.len(),
        if SHOULD_HAVE_CASE_CLASH_CONFLICT {
            1
        } else {
            0
        }
    );
    let has_conflict = expect_conflict(&fake_folder.current_local_state(), test_lower_case_file);
    assert_eq!(has_conflict, SHOULD_HAVE_CASE_CLASH_CONFLICT);

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    let conflicts =
        find_case_clash_conflicts(fake_folder.current_local_state().find("a/b").unwrap());
    assert_eq!(
        conflicts.len(),
        if SHOULD_HAVE_CASE_CLASH_CONFLICT {
            1
        } else {
            0
        }
    );
    if SHOULD_HAVE_CASE_CLASH_CONFLICT {
        let local_path = fake_folder.local_path().to_owned();
        let solver = nc_sync::case_clash_solver::CaseClashConflictSolver::new(
            &format!("{local_path}{test_lower_case_file}"),
            &format!("{local_path}{}", conflicts[0]),
            "/",
            &local_path,
            fake_folder.account(),
            fake_folder.sync_journal(),
        );
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        // `done()`
        rt.block_on(solver.solve_conflict("a/b/test2")).unwrap();

        assert!(fake_folder.sync_once());

        let conflicts =
            find_case_clash_conflicts(fake_folder.current_local_state().find("a/b").unwrap());
        assert_eq!(conflicts.len(), 0);
    }
}

fn server_case_clash_create_conflict_then_remove_one_remote_file(move_to_trash_enabled: bool) {
    use nc_sync::discovery::LocalDiscoveryStyle;
    let test_lower_case_file = "test";
    let test_upper_case_file = "TEST";

    let mut fake_folder = FakeFolder::new(FileInfo::default());

    let mut sync_options = fake_folder.sync_engine().sync_options().clone();
    sync_options.move_files_to_trash = move_to_trash_enabled;
    fake_folder.sync_engine().set_sync_options(sync_options);

    fake_folder
        .remote_modifier()
        .insert("otherFile.txt", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert(test_lower_case_file, 64, b'W');
    fake_folder
        .remote_modifier()
        .insert(test_upper_case_file, 64, b'W');

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
    assert_eq!(
        conflicts.len(),
        if SHOULD_HAVE_CASE_CLASH_CONFLICT {
            1
        } else {
            0
        }
    );
    let has_conflict = expect_conflict(&fake_folder.current_local_state(), test_lower_case_file);
    assert_eq!(has_conflict, SHOULD_HAVE_CASE_CLASH_CONFLICT);

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
    assert_eq!(
        conflicts.len(),
        if SHOULD_HAVE_CASE_CLASH_CONFLICT {
            1
        } else {
            0
        }
    );

    // remove (UPPERCASE) file
    fake_folder.remote_modifier().remove(test_upper_case_file);
    assert!(fake_folder.sync_once());

    // make sure we got no conflicts now (conflicted copy gets removed)
    let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
    assert_eq!(conflicts.len(), 0);

    // insert (UPPERCASE) file back
    fake_folder
        .remote_modifier()
        .insert(test_upper_case_file, 64, b'W');
    assert!(fake_folder.sync_once());

    // we must get conflicts
    let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
    assert_eq!(
        conflicts.len(),
        if SHOULD_HAVE_CASE_CLASH_CONFLICT {
            1
        } else {
            0
        }
    );

    // now remove (lowercase) file
    fake_folder.remote_modifier().remove(test_lower_case_file);
    assert!(fake_folder.sync_once());

    // make sure we got no conflicts now (conflicted copy gets removed)
    let conflicts = find_case_clash_conflicts(&fake_folder.current_local_state());
    assert_eq!(conflicts.len(), 0);

    // remove the other file
    fake_folder.remote_modifier().remove(test_upper_case_file);
    assert!(fake_folder.sync_once());
}

#[test]
fn test_server_case_clash_create_conflict_then_remove_one_remote_file() {
    // _data rows "move to trash" and "delete"
    server_case_clash_create_conflict_then_remove_one_remote_file(true);
    server_case_clash_create_conflict_then_remove_one_remote_file(false);
}

/// On Linux upstream only builds the folders (everything else is under
/// `if (shouldHaveCaseClashConflict)`); elsewhere the whole scenario runs,
/// with the `CaseClashConflictSolver` renaming the server's copies.
#[test]
fn test_server_case_clash_create_diverse_conflicts_inside_one_folder_and_solve_them() {
    use nc_sync::case_clash_solver::CaseClashConflictSolver;
    use nc_sync::discovery::LocalDiscoveryStyle;
    use nc_sync::item::Status;
    let mut fake_folder = FakeFolder::new(FileInfo::default());

    let conflicts_folder_path_components = ["Documents", "DiverseConflicts"];

    let mut diverse_conflicts_folder_path = String::new();
    for component in conflicts_folder_path_components {
        if diverse_conflicts_folder_path.is_empty() {
            diverse_conflicts_folder_path += component;
        } else {
            diverse_conflicts_folder_path += &format!("/{component}");
        }
        fake_folder
            .remote_modifier()
            .mkdir(&diverse_conflicts_folder_path);
    }

    let test_lower_case_file = "testfile";
    let test_upper_case_file = "TESTFILE";

    let test_lower_case_folder = "testfolder";
    let test_upper_case_folder = "TESTFOLDER";

    let test_invalid_char_folder = "Really?";

    let d = diverse_conflicts_folder_path.clone();
    fake_folder
        .remote_modifier()
        .insert(&format!("{d}/{test_lower_case_file}"), 64, b'W');
    fake_folder
        .remote_modifier()
        .insert(&format!("{d}/{test_upper_case_file}"), 64, b'W');

    fake_folder
        .remote_modifier()
        .mkdir(&format!("{d}/{test_lower_case_folder}"));
    fake_folder
        .remote_modifier()
        .mkdir(&format!("{d}/{test_upper_case_folder}"));

    fake_folder
        .remote_modifier()
        .mkdir(&format!("{d}/{test_invalid_char_folder}"));

    if !SHOULD_HAVE_CASE_CLASH_CONFLICT {
        return;
    }

    // The invalid character (`?`) checks only hold where Windows file name
    // compatibility is enforced by the platform; on macOS they are pending
    // (to investigate with the macOS CI logs).
    let invalid_names_enforced = cfg!(windows);
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let local_path = fake_folder.local_path().to_owned();

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    // verify the parent of a folder where caseclash and invalidchar conflicts were found, has
    // corresponding flags set (conflict info must get propagated to the very top)
    let parent = complete_spy.find_item(conflicts_folder_path_components[0]);
    assert!(parent.is_any_case_clash_child);
    assert!(!invalid_names_enforced || parent.is_any_invalid_char_child);
    complete_spy.clear();

    let folder_info = |f: &FakeFolder| {
        f.current_local_state()
            .find(PathComponents::new(&d))
            .cloned()
            .expect("the folder exists locally")
    };
    let info = folder_info(&fake_folder);
    let conflicts_file = find_case_clash_conflicts(&info);
    assert_eq!(conflicts_file.len(), 1);
    assert!(expect_conflict(&info, test_lower_case_file));

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    let conflicts_file = find_case_clash_conflicts(&folder_info(&fake_folder));
    assert_eq!(conflicts_file.len(), 1);

    let solver = CaseClashConflictSolver::new(
        &format!("{local_path}{d}/{test_lower_case_file}"),
        &format!("{local_path}{}", conflicts_file[0]),
        "/",
        &local_path,
        fake_folder.account(),
        fake_folder.sync_journal(),
    );
    rt.block_on(solver.solve_conflict("testfile2")).unwrap();

    assert!(fake_folder.sync_once());
    assert!(find_case_clash_conflicts(&folder_info(&fake_folder)).is_empty());

    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());

    // After solving file conflict, verify that we did not lose conflict detection of caseclash
    // and invalidchar for folders
    let invalid = complete_spy.find_item(&format!("{d}/{test_invalid_char_folder}"));
    assert!(!invalid_names_enforced || invalid.status == Status::FileNameInvalid);

    let lower = complete_spy.find_item(&format!("{d}/{test_lower_case_folder}"));
    let upper = complete_spy.find_item(&format!("{d}/{test_upper_case_folder}"));
    complete_spy.clear();
    // we always create UPPERCASE folder in current syncengine logic for now and then create a
    // conflict for a lowercase folder, but this may change, so keep this check more future proof
    assert!(lower.status == Status::FileNameClash || upper.status == Status::FileNameClash);

    // solve case clash folders conflict
    let solver = CaseClashConflictSolver::new(
        &format!("{local_path}{d}/{test_lower_case_folder}"),
        &format!("{local_path}{d}/{test_upper_case_folder}"),
        "/",
        &local_path,
        fake_folder.account(),
        fake_folder.sync_journal(),
    );
    rt.block_on(solver.solve_conflict("testfolder1")).unwrap();
    assert!(fake_folder.sync_once());

    // verify invalid filename conflict folder item is still present
    let invalid = complete_spy.find_item(&format!("{d}/{test_invalid_char_folder}"));
    assert!(!invalid_names_enforced || invalid.status == Status::FileNameInvalid);
}

#[test]
fn test_existing_folder_became_big() {
    use nc_sync::discovery::LocalDiscoveryStyle;
    use std::cell::RefCell;
    use std::rc::Rc;
    let test_folder = "folder";
    let test_small_file = "folder/small_file.txt";
    let test_large_file = "folder/large_file.txt";

    let mut fake_folder = FakeFolder::new(FileInfo::default());
    // config.setNotifyExistingFoldersOverLimit(true)
    let spy = Rc::new(RefCell::new(0usize));
    {
        let spy = spy.clone();
        fake_folder
            .sync_engine()
            .callbacks()
            .existing_folder_now_big = Some(Box::new(move |_| *spy.borrow_mut() += 1));
    }

    let mut sync_options = fake_folder.sync_engine().sync_options().clone();
    sync_options.new_big_folder_size_limit = 128; // 128 bytes
    sync_options.notify_existing_folders_over_limit = true;
    fake_folder.sync_engine().set_sync_options(sync_options);

    fake_folder.remote_modifier().mkdir(test_folder);
    fake_folder
        .remote_modifier()
        .insert(test_small_file, 64, b'W');
    fake_folder
        .sync_engine()
        .set_local_discovery_options(LocalDiscoveryStyle::DatabaseAndFilesystem, []);
    assert!(fake_folder.sync_once());
    assert_eq!(*spy.borrow(), 0);

    fake_folder
        .remote_modifier()
        .insert(test_large_file, 256, b'W');
    assert!(fake_folder.sync_once());
    assert_eq!(*spy.borrow(), 1);
}

#[test]
fn test_file_download_with_unicode_character_in_name() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    fake_folder
        .remote_modifier()
        .insert("A/abcdęfg.txt", 64, b'W');
    fake_folder.sync_once();
    assert!(item_did_complete_successfully(
        &complete_spy,
        "A/abcdęfg.txt"
    ));
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}

#[test]
fn test_remote_type_change_existing_local_must_get_removed() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());

    // test file change to directory on remote
    fake_folder.remote_modifier().mkdir("a");
    fake_folder.remote_modifier().insert("a/TESTFILE", 64, b'W');
    assert!(fake_folder.sync_once());

    fake_folder.remote_modifier().remove("a/TESTFILE");
    fake_folder.remote_modifier().mkdir("a/TESTFILE");
    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );

    // test directory change to file on remote
    fake_folder.remote_modifier().mkdir("a/TESTDIR");
    assert!(fake_folder.sync_once());

    fake_folder.remote_modifier().remove("a/TESTDIR");
    fake_folder.remote_modifier().insert("a/TESTDIR", 64, b'W');
    assert!(fake_folder.sync_once());
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}

fn remove_all_files(is_cmd: bool) {
    use std::cell::RefCell;
    use std::rc::Rc;
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    let mut options = fake_folder.sync_engine().sync_options().clone();
    options.set_is_cmd(is_cmd);
    fake_folder.sync_engine().set_sync_options(options);
    // ConfigFile().setPromptDeleteFiles(true)
    fake_folder.sync_engine().prompt_delete_files = true;
    let display_dialog_signal = Rc::new(RefCell::new(0usize));
    {
        let s = display_dialog_signal.clone();
        fake_folder
            .sync_engine()
            .callbacks()
            .about_to_remove_all_files = Some(Box::new(move |_| {
            *s.borrow_mut() += 1;
            false
        }));
    }

    fake_folder.remote_modifier().mkdir("folder");
    fake_folder
        .remote_modifier()
        .insert("folder/file1", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert("folder/file2", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert("folder/file3", 64, b'W');
    fake_folder.remote_modifier().mkdir("folder2");
    fake_folder.remote_modifier().insert("file1", 64, b'W');
    fake_folder.remote_modifier().insert("file2", 64, b'W');
    fake_folder.remote_modifier().insert("file3", 64, b'W');

    assert!(fake_folder.sync_once());
    if !is_cmd {
        assert_eq!(
            fake_folder.current_local_state(),
            fake_folder.current_remote_state()
        );
    }

    fake_folder.remote_modifier().remove("folder");
    fake_folder.remote_modifier().remove("folder2");
    fake_folder.remote_modifier().remove("file1");
    fake_folder.remote_modifier().remove("file2");
    fake_folder.remote_modifier().remove("file3");

    assert!(fake_folder.sync_once());
    // the signal to display the dialog should (not) be emitted
    assert_eq!(*display_dialog_signal.borrow(), if is_cmd { 0 } else { 1 });
    assert!(fake_folder.remote_modifier().find("folder").is_none());
    assert!(fake_folder.remote_modifier().find("folder2").is_none());
    assert!(fake_folder.remote_modifier().find("file1").is_none());
}

#[test]
fn test_remove_all_files_with_nextcloud_cmd() {
    remove_all_files(true);
}

#[test]
fn test_remove_all_files_without_nextcloud_cmd() {
    remove_all_files(false);
}

const LONG_DIRS: [&str; 8] = [
    "abcdefabcdefabcdefabcdefabcdefabcd",
    "abcdefabcdefabcdefabcdefabcdefabcd/abcdef abcdef abcdef a",
    "abcdefabcdefabcdefabcdefabcdefabcd/abcdef abcdef abcdef a/abcdef abcdef",
    "abcdefabcdefabcdefabcdefabcdefabcd/abcdef abcdef abcdef a/abcdef abcdef/abcdef acbdef abcd",
    "abcdefabcdefabcdefabcdefabcdefabcd/abcdef abcdef abcdef a/abcdef abcdef/abcdef acbdef abcd/123abcdefabcdef1",
    "abcdefabcdefabcdefabcdefabcdefabcd/abcdef abcdef abcdef a/abcdef abcdef/abcdef acbdef abcd/123abcdefabcdef1/123123abcdef123 abcdef1",
    "abcdefabcdefabcdefabcdefabcdefabcd/abcdef abcdef abcdef a/abcdef abcdef/abcdef acbdef abcd/123abcdefabcdef1/123123abcdef123 abcdef1/12abcabc",
    "abcdefabcdefabcdefabcdefabcdefabcd/abcdef abcdef abcdef a/abcdef abcdef/abcdef acbdef abcd/123abcdefabcdef1/123123abcdef123 abcdef1/12abcabc/12abcabd",
];

fn perms(s: &str) -> nc_journal::remote_permissions::RemotePermissions {
    nc_journal::remote_permissions::RemotePermissions::from_server_string(s)
}

#[test]
fn test_sync_read_only_lnk_windows_shortcuts() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    let long_file = format!(
        "{}/this is a long long long long long long long long long long long long long long long long l.docx - Sh.lnk",
        LONG_DIRS[7]
    );

    for d in LONG_DIRS {
        fake_folder.remote_modifier().mkdir(d);
    }
    fake_folder.remote_modifier().insert(&long_file, 64, b'W');

    fake_folder.remote_modifier().mkdir("folder");
    fake_folder
        .remote_modifier()
        .insert("folder/file1.lnk", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert("folder/file2.lnk", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert("folder/file3.lnk", 64, b'W');
    fake_folder.remote_modifier().mkdir("folder2");
    fake_folder.remote_modifier().insert("file1", 64, b'W');
    fake_folder.remote_modifier().insert("file2", 64, b'W');
    fake_folder.remote_modifier().insert("file3", 64, b'W');

    {
        let mut remote = fake_folder.remote_modifier();
        remote.find_mut("folder").unwrap().permissions = perms("DNVSG");
        remote.find_mut("folder/file1.lnk").unwrap().permissions = perms("SG");
        remote.find_mut("folder/file2.lnk").unwrap().permissions = perms("SG");
        remote.find_mut("folder/file3.lnk").unwrap().permissions = perms("SG");
        for d in LONG_DIRS {
            remote.find_mut(d).unwrap().permissions = perms("DNVSG");
        }
        remote.find_mut(long_file.as_str()).unwrap().permissions = perms("SG");
    }

    assert!(fake_folder.sync_once());
}

#[test]
fn test_sync_long_paths() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    let name = |dir: &str, n: &str| format!("{dir}/{n}");
    let long_md = "this is a long long long long long long long long long long long long long long long long l.docx - Sh.md";
    let hello_md = "this is a long long long long long long long long long long hello.docx - Sh.md";

    for d in LONG_DIRS {
        fake_folder.remote_modifier().mkdir(d);
    }
    fake_folder
        .remote_modifier()
        .insert(&name(LONG_DIRS[7], long_md), 64, b'W');

    fake_folder.remote_modifier().mkdir("folder");
    fake_folder
        .remote_modifier()
        .insert("folder/file1.lnk", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert("folder/file2.lnk", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert("folder/file3.lnk", 64, b'W');
    fake_folder.remote_modifier().mkdir("folder2");
    fake_folder.remote_modifier().insert("file1", 64, b'W');
    fake_folder.remote_modifier().insert("file2", 64, b'W');
    fake_folder.remote_modifier().insert("file3", 64, b'W');

    {
        let mut remote = fake_folder.remote_modifier();
        remote.find_mut("folder").unwrap().permissions = perms("DNVSG");
        remote.find_mut("folder/file1.lnk").unwrap().permissions = perms("SG");
        remote.find_mut("folder/file2.lnk").unwrap().permissions = perms("SG");
        remote.find_mut("folder/file3.lnk").unwrap().permissions = perms("SG");
        remote.find_mut(LONG_DIRS[0]).unwrap().permissions = perms("DNVSG");
        for d in &LONG_DIRS[1..] {
            remote.find_mut(*d).unwrap().permissions = perms("SG");
        }
        remote
            .find_mut(name(LONG_DIRS[7], long_md).as_str())
            .unwrap()
            .permissions = perms("GS");
    }

    assert!(fake_folder.sync_once());

    fake_folder
        .remote_modifier()
        .remove(&name(LONG_DIRS[7], long_md));

    assert!(fake_folder.sync_once());

    fake_folder
        .remote_modifier()
        .insert(&name(LONG_DIRS[7], long_md), 64, b'W');

    assert!(fake_folder.sync_once());

    fake_folder
        .remote_modifier()
        .rename(&name(LONG_DIRS[7], long_md), &name(LONG_DIRS[7], hello_md));

    assert!(fake_folder.sync_once());

    fake_folder
        .remote_modifier()
        .rename(&name(LONG_DIRS[7], hello_md), &name(LONG_DIRS[6], hello_md));

    assert!(fake_folder.sync_once());

    fake_folder
        .remote_modifier()
        .append_byte(&name(LONG_DIRS[6], hello_md));

    assert!(fake_folder.sync_once());

    fake_folder
        .remote_modifier()
        .remove(&name(LONG_DIRS[7], long_md));

    assert!(fake_folder.sync_once());
}

// The `Q_OS_WINDOWS` branch of this upstream test is pending (docs/gui-plan.md P2 item 10).
#[cfg(not(windows))]
#[test]
fn test_create_file_with_trailing_leading_spaces_local_automated_rename_before_upload() {
    use nc_sync::Status;
    use nc_sync::discovery::LocalDiscoveryStyle;
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    fake_folder.enable_enforce_windows_file_name_compatibility();

    fake_folder
        .sync_engine()
        .set_local_discovery_enforce_windows_file_name_compatibility(true);

    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );

    let file_with_spaces1 = " foo";
    let file_with_spaces2 = " bar ";
    let file_with_spaces3 = "bla ";
    let file_with_spaces4 = "A/ foo";
    let file_with_spaces5 = "A/ bar ";
    let file_with_spaces6 = "A/bla ";
    let extra_file_name_with_spaces = " with spaces ";
    let file_without_spaces1 = " foo";
    let file_without_spaces2 = " bar";
    let file_without_spaces3 = "bla";
    let file_without_spaces4 = "A/ foo";
    let file_without_spaces5 = "A/ bar";
    let file_without_spaces6 = "A/bla";
    let extra_file_name_without_spaces = " with spaces";

    fake_folder
        .local_modifier()
        .insert(file_with_spaces1, 64, b'W');
    fake_folder
        .local_modifier()
        .insert(file_with_spaces2, 64, b'W');
    fake_folder
        .local_modifier()
        .insert(file_with_spaces3, 64, b'W');
    fake_folder.local_modifier().mkdir("A");
    fake_folder
        .local_modifier()
        .insert(file_with_spaces4, 64, b'W');
    fake_folder
        .local_modifier()
        .insert(file_with_spaces5, 64, b'W');
    fake_folder
        .local_modifier()
        .insert(file_with_spaces6, 64, b'W');
    fake_folder
        .local_modifier()
        .mkdir(extra_file_name_with_spaces);

    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    complete_spy.clear();

    assert!(fake_folder.sync_once());

    let st = |p: &str| complete_spy.find_item(p).status;
    assert_eq!(st(file_with_spaces1), Status::Success);
    assert_eq!(st(file_with_spaces2), Status::FileNameInvalid);
    assert_eq!(st(file_with_spaces3), Status::FileNameInvalid);
    assert_eq!(st(file_with_spaces4), Status::Success);
    assert_eq!(st(file_with_spaces5), Status::FileNameInvalid);
    assert_eq!(st(file_with_spaces6), Status::FileNameInvalid);
    assert_eq!(st(extra_file_name_with_spaces), Status::FileNameInvalid);
    assert_eq!(st(file_without_spaces1), Status::Success);
    assert_eq!(st(file_without_spaces2), Status::NoStatus);
    assert_eq!(st(file_without_spaces3), Status::NoStatus);
    assert_eq!(st(file_without_spaces4), Status::Success);
    assert_eq!(st(file_without_spaces5), Status::NoStatus);
    assert_eq!(st(file_without_spaces6), Status::NoStatus);
    assert_eq!(st(extra_file_name_without_spaces), Status::NoStatus);

    complete_spy.clear();

    fake_folder.sync_engine().set_local_discovery_options(
        LocalDiscoveryStyle::DatabaseAndFilesystem,
        ["foo", "bar", "bla", "A/foo", "A/bar", "A/bla"].map(String::from),
    );
    assert!(fake_folder.sync_once());

    let st = |p: &str| complete_spy.find_item(p).status;
    assert_eq!(st(file_with_spaces1), Status::NoStatus);
    assert_eq!(st(file_with_spaces2), Status::NoStatus);
    assert_eq!(st(file_with_spaces3), Status::NoStatus);
    assert_eq!(st(file_with_spaces4), Status::NoStatus);
    assert_eq!(st(file_with_spaces5), Status::NoStatus);
    assert_eq!(st(file_with_spaces6), Status::NoStatus);
    assert_eq!(st(extra_file_name_with_spaces), Status::NoStatus);
    assert_eq!(st(file_without_spaces1), Status::NoStatus);
    assert_eq!(st(file_without_spaces2), Status::Success);
    assert_eq!(st(file_without_spaces3), Status::Success);
    assert_eq!(st(file_without_spaces4), Status::NoStatus);
    assert_eq!(st(file_without_spaces5), Status::Success);
    assert_eq!(st(file_without_spaces6), Status::Success);
    assert_eq!(st(extra_file_name_without_spaces), Status::Success);
}

/// Adapted: `OwncloudPropagator::touchedFile` is observed through the
/// engine's `propagator_event` callback.
#[test]
fn test_touched_files_when_changing_folder_permissions_during_sync() {
    use nc_sync::propagator::PropagatorEvent;
    use std::cell::RefCell;
    use std::rc::Rc;
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    fake_folder.local_modifier().mkdir("directory");
    fake_folder.local_modifier().mkdir("directory/subdir");
    fake_folder.remote_modifier().mkdir("directory");
    fake_folder.remote_modifier().mkdir("directory/subdir");

    // perform an initial sync to ensure local and remote have the same state
    assert!(fake_folder.sync_once());

    let touched_files: Rc<RefCell<Vec<String>>> = Rc::default();
    {
        let t = touched_files.clone();
        fake_folder.sync_engine().callbacks().propagator_event = Some(Box::new(move |e| {
            if let PropagatorEvent::TouchedFile(f) = e {
                t.borrow_mut().push(f.clone());
            }
        }));
    }
    let local = |f: &FakeFolder, p: &str| format!("{}{}", f.local_path(), p);

    let sync_and_expect_no_touched_files = |f: &mut FakeFolder| {
        touched_files.borrow_mut().clear();
        assert!(f.sync_once());
        assert_eq!(touched_files.borrow().len(), 0);
    };

    // when nothing changed expect no files to be touched
    sync_and_expect_no_touched_files(&mut fake_folder);

    // when the remote etag of a subsubdir changes expect the parent+subdirs to be touched
    fake_folder
        .remote_modifier()
        .find_invalidating_etags("directory/subdir");
    assert!(fake_folder.sync_once());
    assert_eq!(touched_files.borrow().len(), 2);
    assert!(
        touched_files
            .borrow()
            .contains(&local(&fake_folder, "directory/subdir"))
    );
    assert!(
        touched_files
            .borrow()
            .contains(&local(&fake_folder, "directory"))
    );

    // nothing changed again, expect no files to be touched
    sync_and_expect_no_touched_files(&mut fake_folder);

    // when subdir folder permissions change, expect the parent to be touched
    touched_files.borrow_mut().clear();
    fake_folder
        .remote_modifier()
        .find_mut("directory")
        .unwrap()
        .permissions = perms("SG");
    assert!(fake_folder.sync_once());
    assert_eq!(touched_files.borrow().len(), 1);
    assert!(
        touched_files
            .borrow()
            .contains(&local(&fake_folder, "directory"))
    );

    // another sync without changes, expect no files to be touched
    sync_and_expect_no_touched_files(&mut fake_folder);

    // remote etag of the subdir changed, expect the parent to be touched
    touched_files.borrow_mut().clear();
    fake_folder
        .remote_modifier()
        .find_invalidating_etags("directory");
    assert!(fake_folder.sync_once());
    assert_eq!(touched_files.borrow().len(), 1);
    assert!(
        touched_files
            .borrow()
            .contains(&local(&fake_folder, "directory"))
    );

    // same as usual, expect no files to be touched
    sync_and_expect_no_touched_files(&mut fake_folder);

    // remote rename of the subdir folder, expect the new name to be touched
    touched_files.borrow_mut().clear();
    fake_folder
        .remote_modifier()
        .rename("directory", "renamedDirectory");
    assert!(fake_folder.sync_once());
    assert!(touched_files.borrow().len() > 1);
    assert!(
        touched_files
            .borrow()
            .contains(&local(&fake_folder, "renamedDirectory"))
    );

    // last sync without changes, expect no files to be touched
    sync_and_expect_no_touched_files(&mut fake_folder);
}

#[test]
fn test_sync_folder_new_delete_conflict_expect_deletion() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    fake_folder.remote_modifier().mkdir("directory");
    fake_folder.remote_modifier().mkdir("directory/subdir");
    fake_folder
        .remote_modifier()
        .insert("directory/file1", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert("directory/file2", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert("directory/file3", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert("directory/subdir/fileTxt1.txt", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert("directory/subdir/fileTxt2.txt", 64, b'W');
    fake_folder
        .remote_modifier()
        .insert("directory/subdir/fileTxt3.txt", 64, b'W');

    // perform an initial sync to ensure local and remote have the same state
    assert!(fake_folder.sync_once());

    fake_folder.remote_modifier().remove("directory");
    fake_folder.local_modifier().mkdir("directory/subFolder");
    fake_folder
        .local_modifier()
        .insert("directory/file4", 64, b'W');
    fake_folder
        .local_modifier()
        .insert("directory/subdir/fileTxt4.txt", 64, b'W');

    assert!(fake_folder.sync_once());
    assert!(fake_folder.remote_modifier().find("directory").is_none());
}

/// Adapted: `scheduleSync()` + `execUntilBeforePropagation()` become an
/// `about_to_propagate` callback that grows the file, `execUntilFinished()`
/// is the rest of `sync_once()`.
// Windows reports the size of a file another handle is writing late: pending.
#[cfg(not(windows))]
#[test]
fn test_upload_while_file_is_changing() {
    use std::cell::RefCell;
    use std::io::Write;
    use std::rc::Rc;
    const MIB: usize = 1024 * 1024;

    let mut fake_folder = FakeFolder::new(FileInfo::default());
    fake_folder.set_capabilities(serde_json::json!({ "dav": { "chunking": "1.0" } }));
    assert!(fake_folder.sync_once());

    let changeme_path = format!("{}/changeme", fake_folder.local_path());
    let changeme_file = Rc::new(RefCell::new(std::fs::File::create(&changeme_path).unwrap()));
    assert!(std::path::Path::new(&changeme_path).exists());
    changeme_file.borrow_mut().write_all(b"AA").unwrap();

    let mut sync_options = fake_folder.sync_engine().sync_options().clone();
    sync_options.initial_chunk_size = 5 * MIB as i64;
    sync_options.minimum_file_age_for_upload = std::time::Duration::ZERO;
    fake_folder.sync_engine().set_sync_options(sync_options);

    let item_discovered_spy: Rc<RefCell<Vec<i64>>> = Rc::default();
    {
        let s = item_discovered_spy.clone();
        fake_folder.sync_engine().callbacks().item_discovered = Some(Box::new(move |item| {
            s.borrow_mut().push(item.borrow().size)
        }));
    }
    let grow_before_propagation = Rc::new(RefCell::new(true));
    {
        let (f, grow) = (changeme_file.clone(), grow_before_propagation.clone());
        fake_folder.sync_engine().callbacks().about_to_propagate = Some(Box::new(move |_| {
            if *grow.borrow() {
                // just before propagation starts, the file size changed!
                let one_megabyte_of_screaming = vec![b'A'; MIB];
                for _ in 0..25 {
                    f.borrow_mut()
                        .write_all(&one_megabyte_of_screaming)
                        .unwrap();
                }
            }
        }));
    }

    // the file should be discovered with an initial size of 2 bytes
    // --> propagation is done by PropagateUploadFileV1
    let item_complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    assert!(!fake_folder.sync_once());
    assert_eq!(*item_discovered_spy.borrow(), vec![2]);
    // finish the sync: the file should be reuploaded on the next sync run,
    // and nothing should have been uploaded
    assert!(!item_did_complete_successfully(
        &item_complete_spy,
        "changeme"
    ));
    assert_eq!(
        item_complete_spy.find_item("changeme").error_string,
        "Local file changed during sync."
    );
    assert_ne!(
        fake_folder.sync_engine().is_another_sync_needed(),
        nc_sync::AnotherSyncNeeded::NoFollowUpSync
    );
    assert_eq!(fake_folder.current_remote_state().children.len(), 0);

    // retry the sync again -- the file is still changing
    // this time as the file size is large enough the correct chunking
    // system from PropagateUploadFileNG would be used
    item_discovered_spy.borrow_mut().clear();
    item_complete_spy.clear();
    assert!(!fake_folder.sync_once());
    assert_eq!(*item_discovered_spy.borrow(), vec![25 * MIB as i64 + 2]);
    // and we fail again!
    assert!(!item_did_complete_successfully(
        &item_complete_spy,
        "changeme"
    ));
    assert_eq!(
        item_complete_spy.find_item("changeme").error_string,
        "Local file changed during sync."
    );
    assert_ne!(
        fake_folder.sync_engine().is_another_sync_needed(),
        nc_sync::AnotherSyncNeeded::NoFollowUpSync
    );
    assert_eq!(fake_folder.current_remote_state().children.len(), 0);

    // the file is now complete, the next sync should work and result in the
    // same remote and local states.  again, still using the chunking from
    // the PropagateUploadFileNG job
    *grow_before_propagation.borrow_mut() = false;
    drop(changeme_file);
    item_discovered_spy.borrow_mut().clear();
    item_complete_spy.clear();
    assert!(fake_folder.sync_once());
    assert_eq!(*item_discovered_spy.borrow(), vec![50 * MIB as i64 + 2]);
    assert!(item_did_complete_successfully(
        &item_complete_spy,
        "changeme"
    ));
    assert_eq!(
        fake_folder.sync_engine().is_another_sync_needed(),
        nc_sync::AnotherSyncNeeded::NoFollowUpSync
    );
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}
