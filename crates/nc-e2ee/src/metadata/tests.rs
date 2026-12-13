// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Port of test/testclientsideencryptionv2.cpp and test/testsecurefiledrop.cpp
//! (v34.0.5), plus rust_only tests of the 1.x formats.

use super::*;
use crate::helper::{generate_random, generate_random_filename};
use crate::keys::tests::{CERT, KEY};

const MNEMONIC: &str =
    "abandon ability able about above absent absorb abstract absurd abuse access accident";

fn keys() -> Arc<E2eKeys> {
    Arc::new(e2e_keys_from_pem(MNEMONIC, CERT, KEY).expect("fixture keys"))
}

/// `initTestCase`: the account "test" and the second account "sharee"
/// share the fixture certificate and key, capability api-version 2.0.
fn init_test_case(user: &str, api_version: f64) -> E2eContext {
    E2eContext {
        dav_user: user.to_owned(),
        api_version,
        keys: Some(keys()),
        skip_checksum_validation: false,
    }
}

fn account() -> E2eContext {
    init_test_case("test", 2.0)
}

fn second_account() -> E2eContext {
    init_test_case("sharee", 2.0)
}

fn new_file(name: &str) -> EncryptedFile {
    EncryptedFile {
        encryption_key: generate_random(16),
        encrypted_filename: generate_random_filename(),
        original_filename: name.to_owned(),
        mimetype: "application/octet-stream".to_owned(),
        initialization_vector: generate_random(16),
        ..Default::default()
    }
}

fn new_root(ctx: E2eContext) -> FolderMetadata {
    let m = FolderMetadata::new_empty(ctx, FolderType::Root);
    assert!(m.is_valid());
    m
}

fn reparse(ctx: E2eContext, json: &str, signature: &str) -> FolderMetadata {
    FolderMetadata::from_existing(
        ctx,
        &ocs_wrap(json),
        &RootEncryptedFolderInfo::make_default(),
        signature.as_bytes(),
        FolderType::Root,
    )
}

/// What the upstream tests do by hand: find `user` in `users`, decrypt the
/// metadata key with the private key, decrypt the cipher text, return the
/// original names in `files`.
fn decrypt_by_hand(metadata: &mut FolderMetadata, json: &str, user: &str) -> Option<Vec<String>> {
    let doc: Value = serde_json::from_str(json).ok()?;
    let users = doc["users"].as_array()?;
    assert!(!users.is_empty());
    let u = users.iter().find(|u| u["userId"] == user)?;
    // Upstream uses decryptDataWithPrivateKey's base64 result as the key
    // (hence its QEXPECT_FAIL); the port decodes it.
    let key = metadata.decrypt_metadata_key_for_tests(s(u, "encryptedMetadataKey").as_bytes());
    if key.is_empty() {
        return None;
    }
    let md = &doc["metadata"];
    let cipher = s(md, "ciphertext")
        .split('|')
        .next()
        .unwrap_or("")
        .to_owned();
    let nonce = from_b64(s(md, "nonce").as_bytes());
    let plain = decrypt_then_ungzip_data(&key, &from_b64(cipher.as_bytes()), &nonce)?;
    let cipher_doc: Value = serde_json::from_slice(&plain).ok()?;
    let files = cipher_doc["files"].as_object()?;
    Some(
        files
            .iter()
            .map(|(k, v)| {
                metadata
                    .parse_encrypted_file_from_json(k, v)
                    .original_filename
            })
            .collect(),
    )
}

#[test]
fn test_initialize_new_root_folder_metadata_then_encrypt_and_decrypt() {
    let mut metadata = new_root(account());
    assert!(metadata.add_encrypted_file(new_file("fakefile.txt")));
    let encrypted = metadata.encrypted_metadata().expect("metadata");
    assert!(!encrypted.is_empty());
    let signature = metadata.metadata_signature().to_owned();
    assert!(!signature.is_empty());
    // Upstream: QEXPECT_FAIL (see decrypt_by_hand); passes here.
    assert_eq!(
        decrypt_by_hand(&mut metadata, &encrypted, "test"),
        Some(vec!["fakefile.txt".to_owned()])
    );
    // Upstream: QEXPECT_FAIL (its hand-made OCS document escapes quotes
    // but not the newlines of the indented JSON); passes here.
    let from_json = reparse(account(), &encrypted, &signature);
    assert!(from_json.is_valid());
    assert_eq!(from_json.files().len(), 1);
    assert_eq!(from_json.files()[0].original_filename, "fakefile.txt");
}

#[test]
fn test_folder_metadata_with_empty_signature_decrypt_fails() {
    let mut metadata = new_root(account());
    let encrypted = metadata.encrypted_metadata().expect("metadata");
    assert!(!metadata.metadata_signature().is_empty());
    let from_json = reparse(account(), &encrypted, "");
    assert!(from_json.metadata_signature().is_empty());
    assert!(from_json.binary_metadata_key_for_decryption().is_empty());
    assert!(!from_json.is_valid());
}

/// `testOriginalFilenameValidation_data`.
fn filename_rows() -> Vec<(&'static str, String, bool)> {
    vec![
        ("plain file", "document.txt".into(), true),
        ("plain folder", "Documents".into(), true),
        ("hidden file", ".hidden".into(), true),
        ("empty", String::new(), false),
        ("current directory", ".".into(), false),
        ("parent directory", "..".into(), false),
        ("relative traversal", "../../poc_dir".into(), false),
        ("embedded slash", "folder/file.txt".into(), false),
        ("absolute path", "/tmp/poc".into(), false),
        ("backslash", "folder\\file.txt".into(), false),
        ("null byte", "file\0name".into(), false),
    ]
}

#[test]
fn test_original_filename_validation() {
    for (row, name, valid) in filename_rows() {
        assert_eq!(
            FolderMetadata::is_original_filename_valid(&name),
            valid,
            "{row}"
        );
    }
}

#[test]
fn test_parse_encrypted_file_from_json_rejects_unsafe_original_filename() {
    for (row, name, valid) in filename_rows() {
        let mut metadata = new_root(account());
        let file = json!({
            "filename": name,
            "key": b64(b"key"),
            "mimetype": "application/octet-stream",
            "nonce": b64(b"nonce"),
            "authenticationTag": b64(b"tag"),
        });
        let parsed = metadata.parse_encrypted_file_from_json("encrypted-name", &file);
        assert_eq!(!parsed.original_filename.is_empty(), valid, "{row}");
        if valid {
            assert_eq!(parsed.original_filename, name, "{row}");
        }
    }
}

#[test]
fn test_add_encrypted_file_rejects_unsafe_original_filename() {
    let mut metadata = new_root(account());
    assert!(!metadata.add_encrypted_file(new_file("folder\\file.txt")));
    assert!(metadata.files().is_empty());
}

#[test]
fn test_setup_existing_metadata_rejects_unsafe_original_filename() {
    let mut metadata = new_root(account());
    let initial = metadata.encrypted_metadata().expect("metadata");
    let file = json!({
        "filename": "folder\\file.txt",
        "key": b64(&generate_random(16)),
        "mimetype": "application/octet-stream",
        "nonce": b64(&generate_random(16)),
        "authenticationTag": b64(&generate_random(16)),
    });
    let key_checksums: Vec<Value> = metadata
        .key_checksums()
        .iter()
        .map(|k| Value::String(k.clone()))
        .collect();
    let cipher_text = json!({
        "counter": metadata.new_counter(),
        "files": {"encrypted-name": file},
        "folders": {},
        "keyChecksums": key_checksums,
    });
    let nonce = generate_random(16);
    let (ct, tag) = gzip_then_encrypt_data(
        metadata.binary_metadata_key_for_encryption(),
        qjson::to_compact(&cipher_text).as_bytes(),
        &nonce,
    );
    let mut doc: Value = serde_json::from_str(&initial).expect("JSON");
    doc["metadata"]["ciphertext"] = format!("{}|{}", b64(&ct), b64(&nonce)).into();
    doc["metadata"]["nonce"] = b64(&nonce).into();
    doc["metadata"]["authenticationTag"] = b64(&tag).into();
    let k = keys();
    let for_signature = FolderMetadata::prepare_metadata_for_signature(&doc);
    let signature = b64(&cms::sign(
        &k.certificate,
        &k.private_key,
        b64(for_signature.as_bytes()).as_bytes(),
    )
    .expect("sign"));
    let from_json = reparse(account(), &qjson::to_compact(&doc), &signature);
    assert!(!from_json.is_valid());
    assert!(from_json.files().is_empty());
}

#[test]
fn test_e2ee_folder_metadata_sharing() {
    let mut metadata = new_root(account());
    let mut file = new_file("fakefile.txt");
    assert!(metadata.add_encrypted_file(file.clone()));
    let sharee_cert = second_account().keys.expect("keys").certificate.clone();
    assert!(metadata.add_user("sharee", &sharee_cert));
    assert!(metadata.remove_user("sharee"));
    assert!(metadata.add_user("sharee", &sharee_cert));
    let encrypted = metadata.encrypted_metadata().expect("metadata");
    let signature = metadata.metadata_signature().to_owned();
    assert!(!signature.is_empty());
    // Upstream: QEXPECT_FAIL(Abort) here, so the rest never ran upstream.
    assert_eq!(
        decrypt_by_hand(&mut metadata, &encrypted, "sharee"),
        Some(vec!["fakefile.txt".to_owned()])
    );

    let mut for_second_user = reparse(second_account(), &encrypted, &signature);
    assert!(for_second_user.is_valid());
    file = new_file("fakefileFromSecondUser.txt");
    assert!(for_second_user.add_encrypted_file(file));
    let encrypted_from_second = for_second_user.encrypted_metadata().expect("metadata");
    let signature_after = for_second_user.metadata_signature().to_owned();
    assert!(!signature_after.is_empty());

    let mut cross = reparse(account(), &encrypted_from_second, &signature_after);
    assert!(cross.is_valid());
    let encrypted_cross = cross.encrypted_metadata().expect("metadata");
    let names =
        decrypt_by_hand(&mut cross, &encrypted_cross, "sharee").expect("sharee can decrypt");
    assert!(names.iter().any(|n| n == "fakefileFromSecondUser.txt"));
    assert!(names.iter().any(|n| n == "fakefile.txt"));
    let mut users = cross.folder_user_ids();
    users.sort();
    assert_eq!(users, ["sharee", "test"]);
}

const FAKE_FILES: [&str; 3] = ["fakefile.txt", "fakefile1.txt", "fakefile2.txt"];
const FAKE_FILES_FILE_DROP: [&str; 2] = ["fakefiledrop.txt", "fakefiledrop1.txt"];

/// testsecurefiledrop.cpp `initTestCase`: a root folder with three files
/// and two file-drop entries, reparsed.
fn secure_file_drop_fixture() -> FolderMetadata {
    let mut metadata = new_root(account());
    for name in FAKE_FILES {
        assert!(metadata.add_encrypted_file(new_file(name)));
    }
    // encryptedMetadata() first so the users carry their encrypted key.
    metadata.encrypted_metadata().expect("metadata");
    let users: Vec<Value> = metadata
        .folder_users
        .values()
        .map(|u| json!({"userId": u.user_id, "encryptedFiledropKey": u.encrypted_metadata_key}))
        .collect();
    let mut file_drop = Map::new();
    for name in FAKE_FILES_FILE_DROP {
        let f = new_file(name);
        let entry = json!({
            "filename": f.original_filename,
            "mimetype": f.mimetype,
            "nonce": b64(&f.initialization_vector),
            "key": b64(&f.encryption_key),
            "authenticationTag": b64(b"123"),
        });
        let iv = generate_random(16);
        let (ct, tag) = gzip_then_encrypt_data(
            metadata.binary_metadata_key_for_encryption(),
            qjson::to_compact(&entry).as_bytes(),
            &iv,
        );
        file_drop.insert(
            f.encrypted_filename,
            json!({"ciphertext": b64(&ct), "nonce": b64(&iv), "authenticationTag": b64(&tag), "users": users}),
        );
    }
    metadata.set_file_drop(file_drop);
    let encrypted = metadata.encrypted_metadata().expect("metadata");
    let signature = metadata.metadata_signature().to_owned();
    let parsed = reparse(account(), &encrypted, &signature);
    // Upstream: QEXPECT_FAIL(Abort) (the hand-made OCS document again).
    assert!(parsed.is_valid());
    assert_eq!(parsed.file_drop_entries.len(), FAKE_FILES_FILE_DROP.len());
    parsed
}

#[test]
fn securefiledrop_init_test_case() {
    secure_file_drop_fixture();
}

#[test]
fn test_move_file_drop_metadata() {
    let mut parsed = secure_file_drop_fixture();
    assert!(parsed.is_file_drop_present());
    assert!(parsed.move_from_file_drop_to_files());
    let encrypted = parsed.encrypted_metadata().expect("metadata");
    assert!(!encrypted.contains("filedrop"));
    let signature = parsed.metadata_signature().to_owned();
    let after = reparse(account(), &encrypted, &signature);
    assert!(after.is_valid());
    for name in FAKE_FILES_FILE_DROP.iter().chain(FAKE_FILES.iter()) {
        assert!(
            after.files().iter().any(|f| f.original_filename == *name),
            "{name}"
        );
    }
}

#[test]
fn rust_only_upstream_filedrop_fixture_is_legacy_1_x() {
    // fakefiledrope2eefoldermetadata.json: 1.x metadata with a filedrop.
    let json = include_bytes!("../../testdata/fakefiledrope2eefoldermetadata.json");
    assert!(
        FolderMetadata::setup_version_from_existing_metadata(json) < MetadataVersion::Version2_0
    );
}

#[test]
fn rust_only_legacy_1_2_round_trip() {
    let ctx = init_test_case("test", 1.2);
    let mut m = FolderMetadata::new_empty(ctx.clone(), FolderType::Root);
    assert!(m.is_valid());
    assert!(m.add_encrypted_file(new_file("a.txt")));
    let mut dir = new_file("sub");
    dir.mimetype = "httpd/unix-directory".to_owned();
    assert!(m.add_encrypted_file(dir));
    let json = m.encrypted_metadata().expect("metadata");
    assert!(m.metadata_signature().is_empty());
    assert_eq!(m.encrypted_metadata_encryption_status(), 2);
    let doc: Value = serde_json::from_str(&json).expect("JSON");
    assert_eq!(doc["metadata"]["version"], json!(1.2));
    let back = FolderMetadata::from_existing(
        ctx.clone(),
        &ocs_wrap(&json),
        &RootEncryptedFolderInfo::make_default(),
        b"",
        FolderType::Root,
    );
    assert_eq!(
        back.existing_metadata_version(),
        MetadataVersion::Version1_2
    );
    assert!(back.is_valid());
    let mut names: Vec<_> = back
        .files()
        .iter()
        .map(|f| f.original_filename.as_str())
        .collect();
    names.sort();
    assert_eq!(names, ["a.txt", "sub"]);
    assert_eq!(
        back.binary_metadata_key_for_decryption(),
        m.binary_metadata_key_for_encryption()
    );

    // A 1.x metadata with a signature header is refused.
    let signed = FolderMetadata::from_existing(
        ctx.clone(),
        &ocs_wrap(&json),
        &RootEncryptedFolderInfo::make_default(),
        b"x",
        FolderType::Root,
    );
    assert!(!signed.is_valid());

    // A wrong checksum is refused unless the account skips the check.
    let mut bad = doc.clone();
    bad["metadata"]["checksum"] = "00".into();
    let bad = qjson::to_compact(&bad);
    let r = FolderMetadata::from_existing(
        ctx.clone(),
        &ocs_wrap(&bad),
        &RootEncryptedFolderInfo::make_default(),
        b"",
        FolderType::Root,
    );
    assert!(!r.is_valid());
    let mut skip = ctx;
    skip.skip_checksum_validation = true;
    let r = FolderMetadata::from_existing(
        skip,
        &ocs_wrap(&bad),
        &RootEncryptedFolderInfo::make_default(),
        b"",
        FolderType::Root,
    );
    assert!(r.is_valid());
}

#[test]
fn rust_only_v1_2_migrates_to_v2() {
    let ctx12 = init_test_case("test", 1.2);
    let mut m = FolderMetadata::new_empty(ctx12, FolderType::Root);
    assert!(m.add_encrypted_file(new_file("a.txt")));
    let json12 = m.encrypted_metadata().expect("metadata");
    let mut on_v2 = FolderMetadata::from_existing(
        account(),
        &ocs_wrap(&json12),
        &RootEncryptedFolderInfo::make_default(),
        b"",
        FolderType::Root,
    );
    assert!(on_v2.is_valid());
    assert!(on_v2.encrypted_metadata_need_update());
    // Without users the v2 document cannot be written…
    assert!(on_v2.clone().encrypted_metadata().is_none());
    // …so the migration (UpdateMigratedE2eeMetadataJob) adds the account's
    // own user first.
    let me = keys().certificate.clone();
    assert!(on_v2.add_user("test", &me));
    let json2 = on_v2.encrypted_metadata().expect("metadata");
    let back = reparse(account(), &json2, on_v2.metadata_signature());
    assert!(back.is_valid());
    assert_eq!(
        back.existing_metadata_version(),
        MetadataVersion::Version2_0
    );
    assert_eq!(back.files()[0].original_filename, "a.txt");
    assert_eq!(back.counter(), 1);
}

#[test]
fn rust_only_nested_folder_uses_root_keys() {
    let mut root = new_root(account());
    let root_json = root.encrypted_metadata().expect("metadata");
    let root_sig = root.metadata_signature().to_owned();
    let mut nested = FolderMetadata::new_empty(account(), FolderType::Nested);
    assert!(nested.is_valid());
    // A nested folder takes its key from the root.
    let mut info = RootEncryptedFolderInfo::new("/top");
    assert!(info.needs_root_fetch(FolderType::Nested));
    let root_back = reparse(account(), &root_json, &root_sig);
    info.apply_fetched_root(Some(&root_back), b"");
    assert!(
        !info.keys_set(),
        "a new nested folder only gets the encryption key"
    );
    nested.binary_metadata_key_for_encryption =
        Zeroizing::new(info.binary_key_for_encryption.clone());
    assert!(nested.add_encrypted_file(new_file("n.txt")));
    let nested_json = nested.encrypted_metadata().expect("metadata");
    let nested_doc: Value = serde_json::from_str(&nested_json).expect("JSON");
    assert!(nested_doc.get("users").is_none());
    let mut info = RootEncryptedFolderInfo::new("/top");
    info.apply_fetched_root(Some(&root_back), &ocs_wrap(&nested_json));
    assert!(info.keys_set());
    let back = FolderMetadata::from_existing(
        account(),
        &ocs_wrap(&nested_json),
        &info,
        nested.metadata_signature().as_bytes(),
        FolderType::Nested,
    );
    assert!(back.is_valid());
    assert_eq!(back.files()[0].original_filename, "n.txt");
}

#[test]
fn rust_only_tampered_v2_signature_is_refused() {
    let mut m = new_root(account());
    assert!(m.add_encrypted_file(new_file("a.txt")));
    let json = m.encrypted_metadata().expect("metadata");
    let sig = m.metadata_signature().to_owned();
    let mut doc: Value = serde_json::from_str(&json).expect("JSON");
    doc["version"] = "2.1".into();
    let r = reparse(account(), &qjson::to_compact(&doc), &sig);
    assert!(!r.is_valid());
    assert!(r.error_reported());
}

#[test]
fn rust_only_version_parsing() {
    let v = |md: Value| {
        FolderMetadata::setup_version_from_existing_metadata(&ocs_wrap(&qjson::to_compact(&md)))
    };
    assert_eq!(
        v(json!({"metadata": {"version": 1.2}})),
        MetadataVersion::Version1_2
    );
    assert_eq!(
        v(json!({"metadata": {"version": 1}})),
        MetadataVersion::Version1
    );
    assert_eq!(
        v(json!({"metadata": {"version": "1.1"}})),
        MetadataVersion::Version1
    );
    assert_eq!(v(json!({"version": "2.0"})), MetadataVersion::Version2_0);
    assert_eq!(v(json!({"version": "2"})), MetadataVersion::Version2_0);
    assert_eq!(v(json!({"version": "2.1"})), MetadataVersion::Version2_1);
    assert_eq!(
        v(json!({"version": "3.0"})),
        MetadataVersion::VersionUndefined
    );
    assert_eq!(v(json!({})), MetadataVersion::VersionUndefined);
    assert_eq!(
        MetadataVersion::from_api_version(2.1),
        MetadataVersion::Version2_0
    );
    assert_eq!(RootEncryptedFolderInfo::create_root_path("/a", "a"), "/");
    assert_eq!(
        RootEncryptedFolderInfo::create_root_path("/a/b", "/a"),
        "/a"
    );
}

#[test]
fn rust_only_reads_upstream_34_own_1_2_metadata_key() {
    // Upstream 34.0.5 writes base64(base64(RSA(key))) (plan D12).
    let ctx = init_test_case("test", 1.2);
    let mut m = FolderMetadata::new_empty(ctx.clone(), FolderType::Root);
    assert!(m.add_encrypted_file(new_file("a.txt")));
    let json = m.encrypted_metadata().expect("metadata");
    let key = m.binary_metadata_key_for_encryption().to_vec();
    let cert = keys().certificate.clone();
    let upstream_form = b64(encrypt_string_asymmetric(&cert, &key)
        .expect("RSA")
        .as_bytes());
    let mut doc: Value = serde_json::from_str(&json).expect("JSON");
    doc["metadata"]["metadataKey"] = upstream_form.clone().into();
    doc["metadata"]["checksum"] = m
        .compute_metadata_key_checksum(upstream_form.as_bytes())
        .into();
    let back = FolderMetadata::from_existing(
        ctx,
        &ocs_wrap(&qjson::to_indented(&doc)),
        &RootEncryptedFolderInfo::make_default(),
        b"",
        FolderType::Root,
    );
    assert!(back.is_valid());
    assert_eq!(back.binary_metadata_key_for_decryption(), &key[..]);
    assert_eq!(back.files()[0].original_filename, "a.txt");
}
