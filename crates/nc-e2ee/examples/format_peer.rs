// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The nc-e2ee side of the format oracle (tools/e2ee/run-format-oracle.sh):
//! the same command line and environment as tools/e2ee/e2ee-oracle.cpp.
//!
//!   format_peer write OUTDIR [--user ID=CERT.pem]... NAME[=CONTENT_FILE]...
//!   format_peer read METADATA.json SIGNATURE_FILE [DATADIR OUTDIR]

use std::fs;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use nc_e2ee::Certificate;
use nc_e2ee::helper::{
    file_decryption, file_encryption, generate_random, generate_random_filename,
};
use nc_e2ee::metadata::{
    E2eContext, EncryptedFile, FolderMetadata, FolderType, RootEncryptedFolderInfo,
    e2e_keys_from_pem, ocs_wrap,
};
use serde_json::json;

fn read(path: &str) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|e| panic!("cannot read {path}: {e}"))
}

fn context() -> E2eContext {
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    let keys = e2e_keys_from_pem(
        &env("ORACLE_MNEMONIC"),
        &read(&env("ORACLE_CERT")),
        &read(&env("ORACLE_KEY")),
    )
    .expect("keys");
    E2eContext {
        dav_user: std::env::var("ORACLE_USER").unwrap_or_else(|_| "test".into()),
        api_version: std::env::var("ORACLE_API")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2.0),
        keys: Some(Arc::new(keys)),
        skip_checksum_validation: false,
    }
}

fn write(ctx: E2eContext, args: &[String]) -> ExitCode {
    let out_dir = Path::new(&args[0]);
    fs::create_dir_all(out_dir).expect("mkdir");
    let mut m = FolderMetadata::new_empty(ctx, FolderType::Root);
    if !m.is_valid() {
        eprintln!("new metadata invalid");
        return ExitCode::FAILURE;
    }
    let mut it = args[1..].iter();
    while let Some(arg) = it.next() {
        if arg == "--user" {
            let spec = it.next().expect("--user ID=CERT");
            let (id, cert) = spec.split_once('=').expect("ID=CERT");
            let cert = Certificate::from_pem(&read(cert)).expect("certificate");
            assert!(m.add_user(id, &cert), "addUser");
            continue;
        }
        let (name, content) = arg.split_once('=').unwrap_or((arg, ""));
        let mut f = EncryptedFile {
            encryption_key: generate_random(16),
            initialization_vector: generate_random(16),
            encrypted_filename: generate_random_filename(),
            original_filename: name.to_owned(),
            ..Default::default()
        };
        if content.is_empty() {
            f.mimetype = "httpd/unix-directory".into();
        } else {
            f.mimetype = "application/octet-stream".into();
            let mut input = fs::File::open(content).expect("content");
            let mut output = fs::File::create(out_dir.join(&f.encrypted_filename)).expect("output");
            f.authentication_tag = file_encryption(
                &f.encryption_key,
                &f.initialization_vector,
                &mut input,
                &mut output,
            )
            .expect("fileEncryption")
            .to_vec();
        }
        assert!(m.add_encrypted_file(f), "addEncryptedFile");
    }
    let Some(json) = m.encrypted_metadata() else {
        eprintln!("encryptedMetadata failed");
        return ExitCode::FAILURE;
    };
    fs::write(out_dir.join("metadata.json"), json).expect("write");
    fs::write(out_dir.join("signature"), m.metadata_signature()).expect("write");
    ExitCode::SUCCESS
}

fn read_cmd(ctx: E2eContext, args: &[String]) -> ExitCode {
    let json = String::from_utf8(read(&args[0])).expect("UTF-8");
    let signature = String::from_utf8(read(&args[1])).expect("UTF-8");
    let m = FolderMetadata::from_existing(
        ctx,
        &ocs_wrap(&json),
        &RootEncryptedFolderInfo::make_default(),
        signature.trim().as_bytes(),
        FolderType::Root,
    );
    let b = nc_e2ee::helper::b64;
    let mut files = Vec::new();
    for f in m.files() {
        files.push(json!({
            "name": f.original_filename, "encrypted": f.encrypted_filename, "mimetype": f.mimetype,
            "key": b(&f.encryption_key), "iv": b(&f.initialization_vector), "tag": b(&f.authentication_tag),
        }));
        if args.len() >= 4 && !f.is_directory() {
            let src = Path::new(&args[2]).join(&f.encrypted_filename);
            if let Ok(mut input) = fs::File::open(&src) {
                let size = input.metadata().expect("metadata").len();
                fs::create_dir_all(&args[3]).expect("mkdir");
                let mut out = fs::File::create(Path::new(&args[3]).join(&f.original_filename))
                    .expect("output");
                if file_decryption(
                    &f.encryption_key,
                    &f.initialization_vector,
                    &mut input,
                    size,
                    &mut out,
                )
                .is_err()
                {
                    eprintln!("fileDecryption failed for {}", f.original_filename);
                    return ExitCode::FAILURE;
                }
            }
        }
    }
    let result = json!({
        "valid": m.is_valid(),
        "version": m.existing_metadata_version() as i32,
        "counter": m.counter(),
        "users": m.folder_user_ids(),
        "files": files,
    });
    println!("{result}");
    if m.is_valid() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ctx = context();
    match args.first().map(String::as_str) {
        Some("write") => write(ctx, &args[1..]),
        Some("read") => read_cmd(ctx, &args[1..]),
        _ => {
            eprintln!("usage: format_peer write|read ...");
            ExitCode::from(2)
        }
    }
}
