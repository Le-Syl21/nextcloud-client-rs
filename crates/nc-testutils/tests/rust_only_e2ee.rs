// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later
//
// rust_only: the engine side of end-to-end encryption (docs/e2ee-plan.md,
// phases E4 to E6). Upstream has no FakeServer test for it: the fake
// server here serves an encrypted folder written with nc-e2ee (the format
// proven against the official client by tools/e2ee/run-format-oracle.sh):
// mangled names, `nc:is-encrypted`, the OCS metadata endpoint with its
// signature header, encrypted file bodies, and for the write side the
// folder locks (token, counter) and the metadata uploads. The proof against
// the official engine is tools/e2ee/run-engine-interop.sh.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use nc_e2ee::helper::{
    b64, file_encryption, generate_random, generate_random_filename, gzip_then_encrypt_data,
};
use nc_e2ee::metadata::{
    E2eKeys, EncryptedFile, FolderMetadata, FolderType, RootEncryptedFolderInfo, e2e_keys_from_pem,
    ocs_wrap,
};
use nc_journal::csync::JournalDbEncryptionStatus;
use nc_journal::journal::SelectiveSyncListType;
use nc_sync::e2ee::{FolderUsersOperation, update_folder_users_metadata};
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
    build_encrypted_tree_with(folder, folder.account().e2e_context(), None)
}

/// [`build_encrypted_tree`] written with `ctx` (another metadata version),
/// with `file_drop` (name, contents) dropped into `Enc` by a file drop
/// share: in the metadata's `filedrop`, not in its files.
fn build_encrypted_tree_with(
    folder: &FakeFolder,
    ctx: nc_e2ee::metadata::E2eContext,
    file_drop: Option<(&str, &[u8])>,
) -> EncryptedTree {
    let (a, a_body) = encrypted_file("a.txt", A_TXT);
    let sub = encrypted_dir("sub");
    let (b, b_body) = encrypted_file("b.txt", B_TXT);

    let mut root = FolderMetadata::new_empty(ctx.clone(), FolderType::Root);
    assert!(root.add_encrypted_file(a.clone()));
    assert!(root.add_encrypted_file(sub.clone()));
    let mut dropped = None;
    if let Some((name, data)) = file_drop {
        let (f, body) = encrypted_file(name, data);
        // A file drop entry: the file's metadata gzipped and encrypted with
        // a key of its own, that key encrypted for the folder's user.
        let entry = json!({
            "filename": f.original_filename,
            "mimetype": f.mimetype,
            "key": b64(&f.encryption_key),
            "nonce": b64(&f.initialization_vector),
            "authenticationTag": b64(&f.authentication_tag),
        });
        let key = generate_random(16);
        let nonce = generate_random(16);
        let (ciphertext, tag) = gzip_then_encrypt_data(&key, entry.to_string().as_bytes(), &nonce);
        let encrypted_key = nc_e2ee::keys::encrypt_string_asymmetric(&keys().certificate, &key)
            .expect("filedrop key");
        let mut map = serde_json::Map::new();
        map.insert(
            f.encrypted_filename.clone(),
            json!({
                "ciphertext": b64(&ciphertext),
                "nonce": b64(&nonce),
                "authenticationTag": b64(&tag),
                "users": [{"userId": ctx.dav_user, "encryptedFiledropKey": encrypted_key}],
            }),
        );
        root.set_file_drop(map);
        dropped = Some((f, body));
    }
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
    let mut nested = if root_back.is_version2_and_up() {
        FolderMetadata::from_existing(ctx, b"", &info, b"", FolderType::Nested)
    } else {
        // Before 2.0 every folder has a metadata key of its own.
        FolderMetadata::new_empty(ctx, FolderType::Root)
    };
    assert!(nested.add_encrypted_file(b.clone()));
    let nested_json = nested.encrypted_metadata().expect("nested metadata");
    let nested_sig = nested.metadata_signature().to_owned();

    let sub_path = format!("Enc/{}", sub.encrypted_filename);
    let a_path = format!("Enc/{}", a.encrypted_filename);
    let b_path = format!("{sub_path}/{}", b.encrypted_filename);
    let (a_len, b_len) = (a_body.len() as i64, b_body.len() as i64);
    let mut bodies = HashMap::from([(a_path.clone(), a_body), (b_path.clone(), b_body)]);
    {
        let mut remote = folder.remote_modifier();
        remote.mkdir("Enc");
        remote.set_e2ee("Enc", true);
        remote.insert(&a_path, a_len, b'x');
        remote.mkdir(&sub_path);
        remote.set_e2ee(&sub_path, true);
        remote.insert(&b_path, b_len, b'x');
    }
    if let Some((f, body)) = dropped {
        let p = format!("Enc/{}", f.encrypted_filename);
        folder.remote_modifier().insert(&p, body.len() as i64, b'x');
        bodies.insert(p, body);
    }
    EncryptedTree {
        bodies,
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

/// The server side of the write path: folder metadata by numeric file id,
/// locks, encrypted bodies, and what the client sent.
#[derive(Default)]
struct E2eeServer {
    /// (metadata JSON, signature) by numeric folder id.
    metadata: HashMap<String, (String, String)>,
    /// Encrypted bodies by server path.
    bodies: HashMap<String, Vec<u8>>,
    /// Lock token by folder id.
    locks: HashMap<String, String>,
    /// Counter sent with each lock.
    counters: Vec<(String, u64)>,
    /// Writes under `Enc` without the token of a held lock.
    writes_without_token: Vec<String>,
    /// Folder ids flagged encrypted through OCS.
    flagged: Vec<String>,
    next_token: u32,
}

/// `(int)$id` of the server app: the leading digits, without zeros.
fn normalized_id(id: &str) -> String {
    let digits: String = id.chars().take_while(char::is_ascii_digit).collect();
    digits.trim_start_matches('0').to_owned()
}

fn find_by_numeric_id(info: &FileInfo, id: &str, path: &str) -> Option<String> {
    if normalized_id(&info.numeric_file_id()) == id {
        return Some(path.to_owned());
    }
    info.children.values().find_map(|c| {
        let p = if path.is_empty() {
            c.name.clone()
        } else {
            format!("{path}/{}", c.name)
        };
        find_by_numeric_id(c, id, &p)
    })
}

fn form_value(body: &[u8], key: &str) -> String {
    let body = String::from_utf8_lossy(body).replace('+', " ");
    body.split('&')
        .find_map(|kv| kv.strip_prefix(&format!("{key}=")))
        .map(|v| {
            percent_encoding::percent_decode_str(v)
                .decode_utf8_lossy()
                .into_owned()
        })
        .unwrap_or_default()
}

/// Serves `tree` with the write endpoints of end_to_end_encryption.
fn serve_writable(folder: &FakeFolder, tree: EncryptedTree) -> Arc<Mutex<E2eeServer>> {
    let remote = folder.current_remote_state();
    let mut server = E2eeServer {
        bodies: tree.bodies,
        ..E2eeServer::default()
    };
    for (path, m) in tree.metadata {
        let id = remote
            .find(path.as_str())
            .expect("folder")
            .numeric_file_id();
        server.metadata.insert(id, m);
    }
    let server = Arc::new(Mutex::new(server));
    let shared = server.clone();
    folder.set_server_override(move |req, state| {
        let mut srv = shared.lock().unwrap();
        let path = req.uri().path().to_owned();
        let method = req.method().as_str().to_owned();
        let token = req
            .headers()
            .get("e2e-token")
            .map(|v| v.to_str().unwrap_or_default().to_owned())
            .unwrap_or_default();
        let ok = |data: serde_json::Value| {
            let body = json!({"ocs": {"meta": {"status": "ok", "statuscode": 200}, "data": data}});
            Some(FakeReply::Response(json_reply(200, &body.to_string())))
        };
        let api = "/owncloud/ocs/v2.php/apps/end_to_end_encryption/api/v2/";
        if let Some(rest) = path.strip_prefix(api) {
            let (kind, id) = rest.split_once('/').unwrap_or((rest, ""));
            // The server reads the id as an integer: "00000123oc…" is 123.
            let id = &normalized_id(id);
            match (kind, method.as_str()) {
                ("meta-data", "GET") => {
                    let Some((json, sig)) = srv.metadata.get(id) else {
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
                ("meta-data", "POST" | "PUT") => {
                    // A nested folder is written under the lock of its
                    // top-level folder.
                    assert!(
                        srv.locks.get(id) == Some(&token)
                            || (!token.is_empty() && srv.locks.values().any(|t| *t == token)),
                        "metadata of {id} sent without its lock"
                    );
                    assert_eq!(method == "POST", !srv.metadata.contains_key(id), "POST is for the first metadata");
                    let body = req.body().as_bytes().map(|b| b.to_vec()).unwrap_or_default();
                    let sig = req
                        .headers()
                        .get("X-NC-E2EE-SIGNATURE")
                        .map(|v| v.to_str().unwrap().to_owned())
                        .expect("v2 metadata is signed");
                    srv.metadata.insert(id.to_owned(), (form_value(&body, "metaData"), sig));
                    return ok(json!({}));
                }
                ("lock", "POST") => {
                    assert!(!srv.locks.contains_key(id), "{id} locked twice");
                    let counter: u64 = req
                        .headers()
                        .get("X-NC-E2EE-COUNTER")
                        .and_then(|v| v.to_str().ok()?.parse().ok())
                        .expect("v2 lock has a counter");
                    srv.counters.push((id.to_owned(), counter));
                    srv.next_token += 1;
                    let t = format!("token-{}", srv.next_token);
                    srv.locks.insert(id.to_owned(), t.clone());
                    return ok(json!({"e2e-token": t}));
                }
                ("lock", "DELETE") => {
                    assert_eq!(srv.locks.remove(id), Some(token), "unlock of {id} with the wrong token");
                    return ok(json!({}));
                }
                ("encrypted", "PUT") => {
                    let p = find_by_numeric_id(&state.remote_root, id, "").expect("folder of the id");
                    state.remote_root.set_e2ee(&p, true);
                    srv.flagged.push(id.to_owned());
                    return ok(json!({}));
                }
                _ => panic!("unexpected {method} {path}"),
            }
        }
        let file = nc_testutils::server::file_path_from_url(req.uri());
        if let Some(file) = file.clone().filter(|f| f.starts_with("Enc"))
            && !matches!(method.as_str(), "GET" | "PROPFIND" | "HEAD")
        {
            if !srv.locks.values().any(|t| *t == token) {
                srv.writes_without_token.push(format!("{method} {file}"));
            }
            if method == "PUT" {
                let body = req.body().as_bytes().map(|b| b.to_vec()).unwrap_or_default();
                srv.bodies.insert(file, body);
            }
            return None;
        }
        if method == "GET"
            && let Some(name) = file
            && let Some(body) = srv.bodies.get(&name)
        {
            return Some(FakeReply::Response(get_with_data_reply(
                &state.remote_root,
                body,
                req,
            )));
        }
        None
    });
    server
}

/// The metadata of the folder at `folder_path` (server path) as stored on
/// the fake server, read back.
fn read_metadata(folder: &FakeFolder, srv: &E2eeServer, folder_path: &str) -> FolderMetadata {
    let ctx = folder.account().e2e_context();
    let id = folder
        .current_remote_state()
        .find(folder_path)
        .expect("folder")
        .numeric_file_id();
    let (json, sig) = srv.metadata.get(&id).expect("metadata stored");
    let root_id = folder
        .current_remote_state()
        .find("Enc")
        .unwrap()
        .numeric_file_id();
    let (root_json, root_sig) = srv.metadata.get(&root_id).unwrap();
    let root = FolderMetadata::from_existing(
        ctx.clone(),
        &ocs_wrap(root_json),
        &RootEncryptedFolderInfo::make_default(),
        root_sig.as_bytes(),
        FolderType::Root,
    );
    assert!(root.is_valid());
    if folder_path == "Enc" {
        return root;
    }
    let mut info = RootEncryptedFolderInfo::new("Enc");
    info.apply_fetched_root(Some(&root), &ocs_wrap(json));
    let m = FolderMetadata::from_existing(
        ctx,
        &ocs_wrap(json),
        &info,
        sig.as_bytes(),
        FolderType::Nested,
    );
    assert!(m.is_valid(), "metadata of {folder_path}");
    m
}

/// The plain bytes of `name` in the folder at `folder_path` (server path)
/// on the fake server.
fn decrypt_on_server(
    folder: &FakeFolder,
    srv: &E2eeServer,
    folder_path: &str,
    name: &str,
) -> Option<Vec<u8>> {
    let m = read_metadata(folder, srv, folder_path);
    let f = m.files().iter().find(|f| f.original_filename == name)?;
    let body = srv
        .bodies
        .get(&format!("{folder_path}/{}", f.encrypted_filename))?;
    assert_eq!(
        &body[body.len() - 16..],
        &f.authentication_tag[..],
        "tag of {name}"
    );
    let mut out = Vec::new();
    nc_e2ee::helper::file_decryption(
        &f.encryption_key,
        &f.initialization_vector,
        &mut &body[..],
        body.len() as u64,
        &mut out,
    )
    .ok()?;
    Some(out)
}

/// The server path of an encrypted folder (`Enc/<mangled>/...`).
fn mangled_path(folder: &FakeFolder, srv: &E2eeServer, plain: &str) -> String {
    let mut parts = plain.split('/');
    let mut server = parts.next().unwrap().to_owned();
    for part in parts {
        let entry = read_metadata(folder, srv, &server)
            .files()
            .iter()
            .find(|f| f.original_filename == part)
            .cloned()
            .unwrap_or_else(|| {
                panic!(
                    "no {part} in {server}: {:?}",
                    read_metadata(folder, srv, &server)
                        .files()
                        .iter()
                        .map(|f| f.original_filename.clone())
                        .collect::<Vec<_>>()
                )
            });
        server = format!("{server}/{}", entry.encrypted_filename);
    }
    server
}

/// With the keys, local changes inside an encrypted folder are uploaded
/// encrypted, the metadata changed under the folder lock, every write
/// carrying the lock token; the next sync has nothing to do.
#[test]
fn rust_only_local_changes_in_encrypted_folder_are_uploaded_encrypted() {
    let mut folder = FakeFolder::with_options(FileInfo::A12_B12_C12_S12(), None, "", false);
    folder.set_capabilities(e2ee_capabilities());
    folder.account().set_e2e(Some(keys()));
    let tree = build_encrypted_tree(&folder);
    let srv = serve_writable(&folder, tree);
    assert!(folder.sync_once());

    folder.local_modifier().insert("Enc/new.txt", 10, b'n');
    folder.local_modifier().append_byte("Enc/a.txt");
    folder.local_modifier().remove("Enc/sub/b.txt");
    folder.local_modifier().mkdir("Enc/newdir");
    folder.local_modifier().insert("Enc/newdir/c.txt", 5, b'c');
    assert!(folder.sync_once());

    let s = srv.lock().unwrap();
    assert!(s.locks.is_empty(), "locks left: {:?}", s.locks);
    assert!(
        s.writes_without_token.is_empty(),
        "{:?}",
        s.writes_without_token
    );
    assert!(!s.flagged.is_empty(), "the new folder is flagged encrypted");
    // Plain names never reach the server.
    let remote = folder.current_remote_state();
    let enc = remote.find("Enc").unwrap();
    for plain in ["new.txt", "a.txt", "newdir"] {
        assert!(!enc.children.contains_key(plain), "{plain} on the server");
    }
    assert_eq!(
        decrypt_on_server(&folder, &s, "Enc", "new.txt"),
        Some(local_contents(&folder, "Enc/new.txt"))
    );
    assert_eq!(
        decrypt_on_server(&folder, &s, "Enc", "a.txt"),
        Some(local_contents(&folder, "Enc/a.txt"))
    );
    assert_eq!(
        decrypt_on_server(&folder, &s, "Enc", "a.txt")
            .unwrap()
            .len(),
        A_TXT.len() + 1
    );
    let sub = read_metadata(&folder, &s, &mangled_path(&folder, &s, "Enc/sub"));
    assert!(sub.files().iter().all(|f| f.original_filename != "b.txt"));
    let newdir = mangled_path(&folder, &s, "Enc/newdir");
    assert_eq!(
        decrypt_on_server(&folder, &s, &newdir, "c.txt"),
        Some(local_contents(&folder, "Enc/newdir/c.txt"))
    );
    // Each lock of a folder sends the next counter of its metadata.
    let mut last: HashMap<&str, u64> = HashMap::new();
    for (id, c) in &s.counters {
        if let Some(prev) = last.insert(id, *c) {
            assert!(*c > prev, "counter of {id} did not grow: {:?}", s.counters);
        }
    }
    drop(s);

    // The journal knows the mangled names; nothing to do on the next sync.
    let rec = folder
        .sync_journal_handle()
        .get_file_record(b"Enc/new.txt")
        .unwrap()
        .expect("record");
    assert!(rec.is_e2e_encrypted());
    assert!(String::from_utf8_lossy(&rec.e2e_mangled_name).starts_with("Enc/"));
    // The next sync transfers nothing (the new files only get the remote
    // permissions a PUT does not return, as for any upload).
    let spy = ItemCompletedSpy::new(&mut folder);
    assert!(folder.sync_once());
    assert!(
        spy.items()
            .iter()
            .all(|i| format!("{:?}", i.instruction) == "UpdateMetadata"),
        "{:?}",
        spy.items()
    );
    assert_eq!(local_contents(&folder, "Enc/newdir/c.txt").len(), 5);
    let spy = ItemCompletedSpy::new(&mut folder);
    assert!(folder.sync_once());
    assert!(spy.is_empty(), "{:?}", spy.items());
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

/// A second user's keys (certificate self-signed: only its public key
/// matters to the metadata).
fn other_user_keys(user: &str) -> Arc<E2eKeys> {
    let key = nc_e2ee::PrivateKey::generate().expect("key");
    let kp = rcgen::KeyPair::try_from(key.pkcs8_der()).expect("rcgen key");
    let cert = rcgen::CertificateParams::new(vec![user.to_owned()])
        .expect("params")
        .self_signed(&kp)
        .expect("certificate");
    let cert = nc_e2ee::Certificate::from_der(cert.der()).expect("certificate");
    Arc::new(
        e2e_keys_from_pem(MNEMONIC, cert.to_pem().as_bytes(), key.to_pem().as_bytes())
            .expect("keys"),
    )
}

/// The top-level folder's metadata as `user` reads it with `keys`.
fn read_root_as(
    folder: &FakeFolder,
    srv: &E2eeServer,
    user: &str,
    keys: &Arc<E2eKeys>,
) -> FolderMetadata {
    let mut ctx = folder.account().e2e_context();
    ctx.dav_user = user.to_owned();
    ctx.keys = Some(keys.clone());
    let id = folder
        .current_remote_state()
        .find("Enc")
        .unwrap()
        .numeric_file_id();
    let (json, sig) = srv.metadata.get(&id).unwrap();
    FolderMetadata::from_existing(
        ctx,
        &ocs_wrap(json),
        &RootEncryptedFolderInfo::make_default(),
        sig.as_bytes(),
        FolderType::Root,
    )
}

/// `UpdateE2eeFolderUsersMetadataJob`: adding a user gives the folder a new
/// metadata key encrypted for both users, and the nested folders are stored
/// again with it under the same lock; removing the user rotates the key
/// again and the removed user can no longer read the folder.
#[test]
fn rust_only_folder_users_are_added_and_removed() {
    let mut folder = FakeFolder::with_options(FileInfo::A12_B12_C12_S12(), None, "", false);
    folder.set_capabilities(e2ee_capabilities());
    folder.account().set_e2e(Some(keys()));
    let tree = build_encrypted_tree(&folder);
    let srv = serve_writable(&folder, tree);
    assert!(folder.sync_once());
    let sub_path = mangled_path(&folder, &srv.lock().unwrap(), "Enc/sub");
    let old_key = read_metadata(&folder, &srv.lock().unwrap(), "Enc")
        .binary_metadata_key_for_encryption()
        .to_vec();

    let bob = other_user_keys("bob");
    let account = folder.account().clone();
    let journal = folder.sync_journal_handle();
    let outcome = nc_testutils::folder::run_event_loop(update_folder_users_metadata(
        &account,
        &journal,
        "/",
        FolderUsersOperation::Add,
        "Enc",
        "bob",
        "Bob",
        Some(bob.certificate.clone()),
    ));
    assert_eq!(outcome.code, 200, "{outcome:?}");
    assert_eq!(outcome.sub_folders.len(), 1, "{outcome:?}");
    {
        let s = srv.lock().unwrap();
        assert!(s.locks.is_empty(), "locks left: {:?}", s.locks);
        let root = read_metadata(&folder, &s, "Enc");
        assert_ne!(root.binary_metadata_key_for_encryption(), &old_key[..]);
        let mut users = root.folder_user_ids();
        users.sort();
        assert_eq!(users, vec!["admin".to_owned(), "bob".to_owned()]);
        // Bob reads the folder and, with its key, the nested folder.
        let bob_root = read_root_as(&folder, &s, "bob", &bob);
        assert!(bob_root.is_valid());
        assert_eq!(
            bob_root.binary_metadata_key_for_decryption(),
            root.binary_metadata_key_for_encryption()
        );
        let nested = read_metadata(&folder, &s, &sub_path);
        assert!(
            nested
                .files()
                .iter()
                .any(|f| f.original_filename == "b.txt")
        );
        assert_eq!(
            decrypt_on_server(&folder, &s, &sub_path, "b.txt").as_deref(),
            Some(B_TXT)
        );
    }

    let outcome = nc_testutils::folder::run_event_loop(update_folder_users_metadata(
        &account,
        &journal,
        "/",
        FolderUsersOperation::Remove,
        "Enc",
        "bob",
        "Bob",
        None,
    ));
    assert_eq!(outcome.code, 200, "{outcome:?}");
    let s = srv.lock().unwrap();
    assert!(s.locks.is_empty());
    assert_eq!(
        read_metadata(&folder, &s, "Enc").folder_user_ids(),
        vec!["admin".to_owned()]
    );
    assert!(
        !read_root_as(&folder, &s, "bob", &bob).is_valid(),
        "bob still reads the folder"
    );
    assert_eq!(
        decrypt_on_server(&folder, &s, &sub_path, "b.txt").as_deref(),
        Some(B_TXT)
    );
    drop(s);
    // The local tree does not change.
    assert!(folder.sync_once());
    assert_eq!(local_contents(&folder, "Enc/sub/b.txt"), B_TXT);
}

/// A file dropped through a secure file drop link sits in the folder's
/// `filedrop` part: the sync moves it into the files under the folder lock
/// (`UpdateE2eeFolderMetadataJob`), and the next sync downloads it.
#[test]
fn rust_only_file_drop_is_moved_into_the_folder() {
    const DROPPED: &[u8] = b"Dropped through a file drop link\n";
    let mut folder = FakeFolder::with_options(FileInfo::A12_B12_C12_S12(), None, "", false);
    folder.set_capabilities(e2ee_capabilities());
    folder.account().set_e2e(Some(keys()));
    let ctx = folder.account().e2e_context();
    let tree = build_encrypted_tree_with(&folder, ctx, Some(("dropped.txt", DROPPED)));
    let srv = serve_writable(&folder, tree);
    assert!(folder.sync_once());
    {
        let s = srv.lock().unwrap();
        assert!(s.locks.is_empty(), "locks left: {:?}", s.locks);
        let root = read_metadata(&folder, &s, "Enc");
        assert!(!root.is_file_drop_present());
        assert!(
            root.files()
                .iter()
                .any(|f| f.original_filename == "dropped.txt")
        );
    }
    // another sync needed: the dropped file comes down under its name.
    for _ in 0..3 {
        if local_contents(&folder, "Enc/dropped.txt") == DROPPED {
            break;
        }
        assert!(folder.sync_once());
    }
    assert_eq!(local_contents(&folder, "Enc/dropped.txt"), DROPPED);
    assert_eq!(local_contents(&folder, "Enc/a.txt"), A_TXT);
    assert_eq!(local_contents(&folder, "Enc/sub/b.txt"), B_TXT);
}

/// A folder whose metadata is older than the server's version (1.2 on a
/// 2.0 server) is migrated once its files are downloaded
/// (`UpdateMigratedE2eeMetadataJob`): metadata 2.x with the user in it, the
/// nested folder stored again with the top-level key, the journal records
/// marked 2.0.
#[test]
fn rust_only_metadata_1_2_is_migrated_to_2() {
    let mut folder = FakeFolder::with_options(FileInfo::A12_B12_C12_S12(), None, "", false);
    folder.set_capabilities(e2ee_capabilities());
    folder.account().set_e2e(Some(keys()));
    let mut ctx = folder.account().e2e_context();
    ctx.api_version = 1.2;
    let tree = build_encrypted_tree_with(&folder, ctx, None);
    let srv = serve_writable(&folder, tree);
    {
        let s = srv.lock().unwrap();
        let id = folder
            .current_remote_state()
            .find("Enc")
            .unwrap()
            .numeric_file_id();
        // 1.x: a metadata key of its own, no users.
        assert!(
            s.metadata[&id].0.contains("\"metadataKey\""),
            "{}",
            s.metadata[&id].0
        );
    }
    for _ in 0..3 {
        assert!(folder.sync_once());
    }
    assert_eq!(local_contents(&folder, "Enc/a.txt"), A_TXT);
    assert_eq!(local_contents(&folder, "Enc/sub/b.txt"), B_TXT);
    let s = srv.lock().unwrap();
    assert!(s.locks.is_empty(), "locks left: {:?}", s.locks);
    let root = read_metadata(&folder, &s, "Enc");
    assert!(root.is_version2_and_up(), "not migrated");
    assert_eq!(root.folder_user_ids(), vec!["admin".to_owned()]);
    let sub_path = mangled_path(&folder, &s, "Enc/sub");
    let nested = read_metadata(&folder, &s, &sub_path);
    assert!(nested.is_version2_and_up(), "nested not migrated");
    assert_eq!(
        decrypt_on_server(&folder, &s, &sub_path, "b.txt").as_deref(),
        Some(B_TXT)
    );
    drop(s);
    let journal = folder.sync_journal_handle();
    for path in ["Enc", "Enc/sub"] {
        let rec = journal
            .get_file_record(path.as_bytes())
            .unwrap()
            .expect("record");
        assert_eq!(
            rec.e2e_encryption_status,
            JournalDbEncryptionStatus::EncryptedMigratedV2_0,
            "{path}"
        );
    }
    let spy = ItemCompletedSpy::new(&mut folder);
    assert!(folder.sync_once());
    assert!(spy.is_empty(), "{:?}", spy.items());
}

// ---------------------------------------------------------------------------
// End-to-end encryption with virtual files (docs/vfs-plan.md, "E2EE + VFS").
// Upstream has no test for it; these follow its code: discovery turns new
// encrypted files into placeholders without the tag (`postProcessServerNew`),
// a hydration fetches the metadata of the parent and decrypts
// (`PropagateDownloadEncrypted`, `HydrationJob::handleNewConnectionForEncryptedFile`).

/// `"path" APPLICATION_DOTVIRTUALFILE_SUFFIX`.
fn suffixed(path: &str) -> String {
    format!("{path}{}", nc_sync::vfs::APPLICATION_DOTVIRTUALFILE_SUFFIX)
}

fn record(folder: &FakeFolder, path: &str) -> nc_journal::journal::SyncJournalFileRecord {
    folder
        .sync_journal()
        .get_file_record(path.as_bytes())
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Sets the type of `path`'s record to `item_type` and schedules it, like
/// `triggerDownload` / `markForDehydration` in testsyncvirtualfiles.cpp.
fn set_record_type(folder: &FakeFolder, path: &str, item_type: nc_journal::csync::ItemType) {
    let journal = folder.sync_journal();
    let mut rec = record(folder, path);
    assert!(rec.is_valid(), "no record for {path}");
    rec.item_type = item_type;
    assert!(journal.set_file_record(&rec).is_ok());
    journal.schedule_path_for_remote_discovery(&rec.path);
}

/// Suffix mode: encrypted files arrive as placeholders whose size is the
/// plaintext size, a hydration downloads and decrypts them, a dehydration
/// turns them back into placeholders, and nothing is left to do after each
/// step.
#[test]
fn rust_only_encrypted_virtual_files_with_suffix() {
    use nc_journal::csync::ItemType;
    use nc_sync::vfs::{PinState, VfsMode, create_vfs_from_plugin};

    let mut folder = FakeFolder::with_options(FileInfo::default(), None, "", false);
    folder.set_capabilities(e2ee_capabilities());
    folder.account().set_e2e(Some(keys()));
    let vfs = create_vfs_from_plugin(VfsMode::WithSuffix).expect("the suffix plugin");
    folder.switch_to_vfs(vfs);
    folder
        .sync_journal()
        .internal_pin_states()
        .set_for_path(b"", PinState::Unspecified);
    let tree = build_encrypted_tree(&folder);
    let writes = serve(&folder, tree);

    assert!(folder.sync_once());
    for (plain, data) in [("Enc/a.txt", A_TXT), ("Enc/sub/b.txt", B_TXT)] {
        let placeholder = suffixed(plain);
        assert!(
            folder.local_dir().join(&placeholder).is_file(),
            "{placeholder}"
        );
        assert!(!folder.local_dir().join(plain).exists(), "{plain}");
        let rec = record(&folder, &placeholder);
        assert_eq!(rec.item_type, ItemType::VirtualFile, "{plain}");
        assert!(rec.is_e2e_encrypted(), "{plain}");
        assert!(!rec.e2e_mangled_name.is_empty(), "{plain}");
        // The placeholder size leaves the GCM tag out.
        assert_eq!(rec.file_size, data.len() as i64, "{plain}");
    }
    let spy = ItemCompletedSpy::new(&mut folder);
    assert!(folder.sync_once());
    assert!(spy.is_empty(), "{:?}", spy.items());

    // Explicit hydration: the file is downloaded and decrypted.
    set_record_type(
        &folder,
        &suffixed("Enc/a.txt"),
        ItemType::VirtualFileDownload,
    );
    spy.clear();
    assert!(folder.sync_once());
    assert_eq!(local_contents(&folder, "Enc/a.txt"), A_TXT);
    assert!(!folder.local_dir().join(suffixed("Enc/a.txt")).exists());
    let rec = record(&folder, "Enc/a.txt");
    assert_eq!(rec.item_type, ItemType::File);
    assert!(rec.is_e2e_encrypted());
    assert_eq!(rec.file_size, A_TXT.len() as i64);
    assert!(!record(&folder, &suffixed("Enc/a.txt")).is_valid());
    spy.clear();
    assert!(folder.sync_once());
    assert!(spy.is_empty(), "{:?}", spy.items());

    // Dehydration: back to a placeholder of the plaintext size.
    set_record_type(&folder, "Enc/a.txt", ItemType::VirtualFileDehydration);
    assert!(folder.sync_once());
    assert!(folder.local_dir().join(suffixed("Enc/a.txt")).is_file());
    assert!(!folder.local_dir().join("Enc/a.txt").exists());
    let rec = record(&folder, &suffixed("Enc/a.txt"));
    assert_eq!(rec.item_type, ItemType::VirtualFile);
    assert_eq!(rec.file_size, A_TXT.len() as i64);
    spy.clear();
    assert!(folder.sync_once());
    assert!(spy.is_empty(), "{:?}", spy.items());

    // "Always available locally" on the encrypted folder hydrates it all.
    folder
        .sync_journal()
        .internal_pin_states()
        .set_for_path(b"Enc", PinState::AlwaysLocal);
    folder
        .sync_journal()
        .schedule_path_for_remote_discovery(b"Enc");
    assert!(folder.sync_once());
    assert_eq!(local_contents(&folder, "Enc/a.txt"), A_TXT);
    assert_eq!(local_contents(&folder, "Enc/sub/b.txt"), B_TXT);
    assert!(!folder.local_dir().join(suffixed("Enc/sub/b.txt")).exists());
    spy.clear();
    assert!(folder.sync_once());
    assert!(spy.is_empty(), "{:?}", spy.items());

    // Nothing of this changed the server.
    assert!(
        writes.lock().unwrap().is_empty(),
        "{:?}",
        writes.lock().unwrap()
    );
}

/// Windows Cloud Files API: encrypted folders are never virtual folders,
/// their files are placeholders of the plaintext size, and a program
/// opening one hydrates it through the FETCH_DATA callback: the hydration
/// fetches the metadata, GETs the mangled path and decrypts on the fly
/// (`HydrationJob::handleNewConnectionForEncryptedFile`,
/// `GETEncryptedFileJob`); the journal then has a plain file of the
/// plaintext size and the next sync is empty.
#[cfg(windows)]
#[test]
fn rust_only_encrypted_virtual_file_hydrates_on_open() {
    use nc_journal::csync::ItemType;
    use nc_platform::cfapi::{self, SetPinRecurseMode};
    use nc_sync::vfs::{VfsMode, create_vfs_from_plugin};

    let mut folder = FakeFolder::with_options(FileInfo::default(), None, "", false);
    folder.set_capabilities(e2ee_capabilities());
    folder.account().set_e2e(Some(keys()));
    let vfs = create_vfs_from_plugin(VfsMode::WindowsCfApi).expect("the cfapi plugin");
    folder.switch_to_vfs(vfs);
    let root = folder.local_path();
    assert!(
        cfapi::set_pin_state(
            &root,
            cfapi::PinState::Unspecified,
            SetPinRecurseMode::NoRecurse
        )
        .is_ok()
    );
    assert!(
        cfapi::set_pin_state(
            &root,
            cfapi::PinState::Inherited,
            SetPinRecurseMode::ChildrenOnly
        )
        .is_ok()
    );
    let tree = build_encrypted_tree(&folder);
    let writes = serve(&folder, tree);

    assert!(folder.sync_once());
    let local = |p: &str| format!("{root}{p}");
    for dir in ["Enc", "Enc/sub"] {
        assert_eq!(record(&folder, dir).item_type, ItemType::Directory, "{dir}");
    }
    for (plain, data) in [("Enc/a.txt", A_TXT), ("Enc/sub/b.txt", B_TXT)] {
        let rec = record(&folder, plain);
        assert_eq!(rec.item_type, ItemType::VirtualFile, "{plain}");
        assert!(rec.is_e2e_encrypted(), "{plain}");
        assert_eq!(rec.file_size, data.len() as i64, "{plain}");
        assert!(cfapi::is_sparse_file(&local(plain)), "{plain}");
        assert_eq!(
            std::fs::metadata(local(plain))
                .map(|m| m.len())
                .unwrap_or(0),
            data.len() as u64,
            "{plain}"
        );
    }

    let read_from_child = |path: &str| -> Vec<u8> {
        std::process::Command::new("cmd")
            .args(["/c", "type", &path.replace('/', "\\")])
            .output()
            .map(|o| o.stdout)
            .unwrap_or_default()
    };
    for (plain, data) in [("Enc/a.txt", A_TXT), ("Enc/sub/b.txt", B_TXT)] {
        assert_eq!(read_from_child(&local(plain)), data, "{plain}");
        // finalizeHydrationJob runs once the transfer is complete
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while record(&folder, plain).item_type != ItemType::File
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let rec = record(&folder, plain);
        assert_eq!(rec.item_type, ItemType::File, "{plain}");
        assert_eq!(rec.file_size, data.len() as i64, "{plain}");
        assert!(!cfapi::is_sparse_file(&local(plain)), "{plain}");
    }

    let spy = ItemCompletedSpy::new(&mut folder);
    assert!(folder.sync_once());
    assert!(spy.is_empty(), "{:?}", spy.items());
    assert_eq!(local_contents(&folder, "Enc/a.txt"), A_TXT);
    assert!(
        writes.lock().unwrap().is_empty(),
        "{:?}",
        writes.lock().unwrap()
    );
}
