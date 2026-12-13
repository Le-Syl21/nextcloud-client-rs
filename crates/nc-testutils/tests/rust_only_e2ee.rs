// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later
//
// rust_only: the engine side of end-to-end encryption (docs/e2ee-plan.md,
// phase E4). Upstream has no FakeServer test for it: the fake server here
// serves an encrypted folder written with nc-e2ee (the format proven
// against the official client by tools/e2ee/run-format-oracle.sh): mangled
// names, `nc:is-encrypted`, the OCS metadata endpoint with its signature
// header, and encrypted file bodies.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use nc_e2ee::helper::{file_encryption, generate_random, generate_random_filename};
use nc_e2ee::metadata::{
    E2eKeys, EncryptedFile, FolderMetadata, FolderType, RootEncryptedFolderInfo, e2e_keys_from_pem,
    ocs_wrap,
};
use nc_journal::journal::SelectiveSyncListType;
use nc_sync::Status;
use nc_sync::propagator::E2EE_READ_ONLY_ERROR;
use nc_testutils::server::{get_with_data_reply, json_reply};
use nc_testutils::{FakeFolder, FakeReply, FileInfo, FileModifier, ItemCompletedSpy};
use serde_json::json;

const CERT: &[u8] = include_bytes!("../../nc-e2ee/testdata/e2etestsfakecert.pem");
const KEY: &[u8] = include_bytes!("../../nc-e2ee/testdata/e2etestsfakecertprivatekey.pem");
const MNEMONIC: &str =
    "abandon ability able about above absent absorb abstract absurd abuse access accident";

fn keys() -> Arc<E2eKeys> {
    Arc::new(e2e_keys_from_pem(MNEMONIC, CERT, KEY).expect("fixture keys"))
}

fn e2ee_capabilities() -> serde_json::Value {
    json!({
        "end-to-end-encryption": {"enabled": true, "api-version": "2.0"},
        "dav": {"chunking": "1.0"},
    })
}

/// An encrypted file: its metadata entry and its body on the server.
fn encrypted_file(name: &str, data: &[u8]) -> (EncryptedFile, Vec<u8>) {
    let key = generate_random(16);
    let iv = generate_random(16);
    let mut body = Vec::new();
    let tag = file_encryption(&key, &iv, &mut &data[..], &mut body).expect("encrypt");
    let file = EncryptedFile {
        encryption_key: key,
        mimetype: "text/plain".to_owned(),
        initialization_vector: iv,
        authentication_tag: tag.to_vec(),
        encrypted_filename: generate_random_filename(),
        original_filename: name.to_owned(),
    };
    (file, body)
}

fn encrypted_dir(name: &str) -> EncryptedFile {
    EncryptedFile {
        mimetype: "httpd/unix-directory".to_owned(),
        encrypted_filename: generate_random_filename(),
        original_filename: name.to_owned(),
        ..EncryptedFile::default()
    }
}

/// The server side of an encrypted tree `Enc/{a.txt, sub/{b.txt}}`.
struct EncryptedTree {
    /// Encrypted bodies by server path.
    bodies: HashMap<String, Vec<u8>>,
    /// (metadata JSON, signature) by folder server path.
    metadata: HashMap<String, (String, String)>,
}

const A_TXT: &[u8] = b"Hello from an end-to-end encrypted folder\n";
const B_TXT: &[u8] = b"A nested encrypted file\n";

/// Builds `Enc` on the fake server and returns what the override serves.
fn build_encrypted_tree(folder: &FakeFolder) -> EncryptedTree {
    let ctx = folder.account().e2e_context();
    let (a, a_body) = encrypted_file("a.txt", A_TXT);
    let sub = encrypted_dir("sub");
    let (b, b_body) = encrypted_file("b.txt", B_TXT);

    let mut root = FolderMetadata::new_empty(ctx.clone(), FolderType::Root);
    assert!(root.add_encrypted_file(a.clone()));
    assert!(root.add_encrypted_file(sub.clone()));
    let root_json = root.encrypted_metadata().expect("root metadata");
    let root_sig = root.metadata_signature().to_owned();

    // A nested folder takes the key of its root.
    let root_back = FolderMetadata::from_existing(
        ctx.clone(),
        &ocs_wrap(&root_json),
        &RootEncryptedFolderInfo::make_default(),
        root_sig.as_bytes(),
        FolderType::Root,
    );
    assert!(root_back.is_valid());
    let mut info = RootEncryptedFolderInfo::new("Enc");
    info.apply_fetched_root(Some(&root_back), b"");
    let mut nested = FolderMetadata::from_existing(ctx, b"", &info, b"", FolderType::Nested);
    assert!(nested.add_encrypted_file(b.clone()));
    let nested_json = nested.encrypted_metadata().expect("nested metadata");
    let nested_sig = nested.metadata_signature().to_owned();

    let sub_path = format!("Enc/{}", sub.encrypted_filename);
    let a_path = format!("Enc/{}", a.encrypted_filename);
    let b_path = format!("{sub_path}/{}", b.encrypted_filename);
    {
        let mut remote = folder.remote_modifier();
        remote.mkdir("Enc");
        remote.set_e2ee("Enc", true);
        remote.insert(&a_path, a_body.len() as i64, b'x');
        remote.mkdir(&sub_path);
        remote.set_e2ee(&sub_path, true);
        remote.insert(&b_path, b_body.len() as i64, b'x');
    }
    EncryptedTree {
        bodies: HashMap::from([(a_path, a_body), (b_path, b_body)]),
        metadata: HashMap::from([
            ("Enc".to_owned(), (root_json, root_sig)),
            (sub_path, (nested_json, nested_sig)),
        ]),
    }
}

/// Serves the metadata endpoint and the encrypted bodies; returns the
/// writes (method and path) that reached the encrypted folder.
fn serve(folder: &FakeFolder, tree: EncryptedTree) -> Arc<Mutex<Vec<String>>> {
    serve_with(folder, tree, Arc::new(AtomicBool::new(false)))
}

/// [`serve`], answering 502 to the metadata requests while `fail_metadata`.
fn serve_with(
    folder: &FakeFolder,
    tree: EncryptedTree,
    fail_metadata: Arc<AtomicBool>,
) -> Arc<Mutex<Vec<String>>> {
    let writes = Arc::new(Mutex::new(Vec::new()));
    let recorded = writes.clone();
    let remote = folder.current_remote_state();
    let by_file_id: HashMap<String, (String, String)> = tree
        .metadata
        .iter()
        .map(|(path, m)| {
            let id = remote
                .find(path.as_str())
                .expect("encrypted folder")
                .numeric_file_id();
            (id, m.clone())
        })
        .collect();
    let bodies = tree.bodies;
    folder.set_server_override(move |req, state| {
        let path = req.uri().path().to_owned();
        let method = req.method().clone();
        if !matches!(method.as_str(), "GET" | "PROPFIND" | "HEAD")
            && nc_testutils::server::file_path_from_url(req.uri())
                .is_some_and(|p| p.starts_with("Enc"))
        {
            recorded.lock().unwrap().push(format!("{method} {path}"));
        }
        if let Some(id) = path.strip_prefix("/owncloud/ocs/v2.php/apps/end_to_end_encryption/api/v2/meta-data/") {
            assert_eq!(req.method(), http::Method::GET, "only reads in phase E4");
            if fail_metadata.load(Ordering::SeqCst) {
                return Some(FakeReply::Response(json_reply(502, "{}")));
            }
            let Some((json, sig)) = by_file_id.get(id) else {
                return Some(FakeReply::Response(json_reply(404, "{}")));
            };
            let body = json!({"ocs": {"meta": {"status": "ok", "statuscode": 200}, "data": {"meta-data": json}}});
            let mut reply = json_reply(200, &body.to_string());
            reply.headers_mut().insert(
                "X-NC-E2EE-SIGNATURE",
                http::HeaderValue::from_str(sig).expect("signature header"),
            );
            return Some(FakeReply::Response(reply));
        }
        if req.method() == http::Method::GET
            && let Some(name) = nc_testutils::server::file_path_from_url(req.uri())
            && let Some(body) = bodies.get(&name)
        {
            return Some(FakeReply::Response(get_with_data_reply(
                &state.remote_root,
                body,
                req,
            )));
        }
        None
    });
    writes
}

fn local_contents(folder: &FakeFolder, path: &str) -> Vec<u8> {
    std::fs::read(folder.local_dir().join(path)).unwrap_or_default()
}

/// With the keys, an encrypted folder written by another client is
/// downloaded and decrypted under its real names, nested folder included.
#[test]
fn rust_only_encrypted_folder_is_read_with_keys() {
    let mut folder = FakeFolder::with_options(FileInfo::A12_B12_C12_S12(), None, "", false);
    folder.set_capabilities(e2ee_capabilities());
    folder.account().set_e2e(Some(keys()));
    let tree = build_encrypted_tree(&folder);
    let _ = serve(&folder, tree);

    assert!(folder.sync_once());
    assert_eq!(local_contents(&folder, "Enc/a.txt"), A_TXT);
    assert_eq!(local_contents(&folder, "Enc/sub/b.txt"), B_TXT);

    // The journal keeps the mangled names and the encryption status.
    let journal = folder.sync_journal_handle();
    let a = journal
        .get_file_record(b"Enc/a.txt")
        .unwrap()
        .expect("record");
    assert!(a.is_e2e_encrypted());
    assert!(String::from_utf8_lossy(&a.e2e_mangled_name).starts_with("Enc/"));
    let root = journal.get_file_record(b"Enc").unwrap().expect("record");
    assert!(root.is_e2e_encrypted());
    assert!(root.e2e_mangled_name.is_empty());
    let b = journal
        .get_file_record(b"Enc/sub/b.txt")
        .unwrap()
        .expect("record");
    assert!(b.is_e2e_encrypted());

    // Nothing to do on the next sync.
    let spy = ItemCompletedSpy::new(&mut folder);
    assert!(folder.sync_once());
    assert!(spy.is_empty(), "{:?}", spy.items());
    assert!(
        journal
            .get_selective_sync_list(SelectiveSyncListType::BlackList)
            .unwrap()
            .is_empty()
    );
}

/// Without keys the folder is blacklisted (like the official client when
/// E2EE is not set up) and leaves the blacklist once the keys are there.
#[test]
fn rust_only_encrypted_folder_is_blacklisted_without_keys() {
    let mut folder = FakeFolder::with_options(FileInfo::A12_B12_C12_S12(), None, "", false);
    folder.set_capabilities(e2ee_capabilities());
    // The tree is written with keys, the client then has none.
    folder.account().set_e2e(Some(keys()));
    let tree = build_encrypted_tree(&folder);
    folder.account().set_e2e(None);
    let _ = serve(&folder, tree);

    assert!(folder.sync_once());
    assert!(!folder.local_dir().join("Enc").exists());
    let journal = folder.sync_journal_handle();
    assert_eq!(
        journal
            .get_selective_sync_list(SelectiveSyncListType::BlackList)
            .unwrap(),
        vec!["Enc/".to_owned()]
    );

    // ClientSideEncryption::initialize, then
    // slotPossiblyUnblacklistE2EeFoldersAndRestartSync.
    folder.account().set_e2e(Some(keys()));
    let to_remove = journal
        .get_selective_sync_list(SelectiveSyncListType::E2eFoldersToRemoveFromBlacklist)
        .unwrap();
    assert_eq!(to_remove, vec!["Enc/".to_owned()]);
    journal.set_selective_sync_list(SelectiveSyncListType::BlackList, &[]);
    journal.set_selective_sync_list(SelectiveSyncListType::E2eFoldersToRemoveFromBlacklist, &[]);
    journal.schedule_path_for_remote_discovery(b"Enc/");

    assert!(folder.sync_once());
    assert_eq!(local_contents(&folder, "Enc/a.txt"), A_TXT);
    assert_eq!(local_contents(&folder, "Enc/sub/b.txt"), B_TXT);
}

/// Phase E4 only reads: a local change inside an encrypted folder fails
/// instead of reaching the server unencrypted.
#[test]
fn rust_only_local_changes_in_encrypted_folder_are_not_uploaded() {
    let mut folder = FakeFolder::with_options(FileInfo::A12_B12_C12_S12(), None, "", false);
    folder.set_capabilities(e2ee_capabilities());
    folder.account().set_e2e(Some(keys()));
    let tree = build_encrypted_tree(&folder);
    let writes = serve(&folder, tree);
    assert!(folder.sync_once());
    assert!(writes.lock().unwrap().is_empty());

    folder.local_modifier().insert("Enc/new.txt", 10, b'n');
    folder.local_modifier().append_byte("Enc/a.txt");
    folder.local_modifier().mkdir("Enc/newdir");
    folder.local_modifier().remove("Enc/sub/b.txt");
    let spy = ItemCompletedSpy::new(&mut folder);
    assert!(!folder.sync_once());
    for path in ["Enc/new.txt", "Enc/a.txt", "Enc/newdir", "Enc/sub/b.txt"] {
        let item = spy.find_item(path);
        assert_eq!(item.status, Status::NormalError, "{path}");
        assert_eq!(item.error_string, E2EE_READ_ONLY_ERROR, "{path}");
    }
    assert!(
        writes.lock().unwrap().is_empty(),
        "{:?}",
        writes.lock().unwrap()
    );
    // The other files still sync.
    folder.local_modifier().insert("A/plain.txt", 10, b'p');
    assert!(!folder.sync_once());
    assert!(folder.current_remote_state().find("A/plain.txt").is_some());
}

/// A failed metadata request (not a 404) leaves the folder alone: upstream
/// goes on with the mangled names and removes the local files.
#[test]
fn rust_only_metadata_error_keeps_local_files() {
    let mut folder = FakeFolder::with_options(FileInfo::A12_B12_C12_S12(), None, "", false);
    folder.set_capabilities(e2ee_capabilities());
    folder.account().set_e2e(Some(keys()));
    let tree = build_encrypted_tree(&folder);
    let fail = Arc::new(AtomicBool::new(false));
    let _ = serve_with(&folder, tree, fail.clone());
    assert!(folder.sync_once());
    assert_eq!(local_contents(&folder, "Enc/sub/b.txt"), B_TXT);

    fail.store(true, Ordering::SeqCst);
    // Something changed in the folder: discovery lists it again.
    {
        let mut remote = folder.remote_modifier();
        remote.etag = nc_testutils::file_info::generate_etag();
        let enc = remote.find_mut("Enc").expect("Enc");
        enc.etag = nc_testutils::file_info::generate_etag();
        for child in enc.children.values_mut().filter(|c| c.is_dir) {
            child.etag = nc_testutils::file_info::generate_etag();
        }
    }
    folder
        .sync_journal_handle()
        .schedule_path_for_remote_discovery(b"Enc/");
    let _ = folder.sync_once();
    assert_eq!(local_contents(&folder, "Enc/a.txt"), A_TXT);
    assert_eq!(local_contents(&folder, "Enc/sub/b.txt"), B_TXT);
    let names: Vec<String> = std::fs::read_dir(folder.local_dir().join("Enc"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.iter().all(|n| n.len() != 32), "{names:?}");

    fail.store(false, Ordering::SeqCst);
    assert!(folder.sync_once());
    assert_eq!(local_contents(&folder, "Enc/sub/b.txt"), B_TXT);
}
