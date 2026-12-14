// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! rust_only: what we produce is accepted by the OpenSSL command line, the
//! library upstream uses (CMS, CSR, RSA-OAEP), and the other way round.
//! Skipped when `openssl` is not installed.

use std::path::Path;
use std::process::Command;

use nc_e2ee::helper::{b64, from_b64};
use nc_e2ee::keys::{decrypt_string_asymmetric, encrypt_string_asymmetric};
use nc_e2ee::{Certificate, PrivateKey, cms};

const CERT: &[u8] = include_bytes!("../testdata/e2etestsfakecert.pem");
const KEY: &[u8] = include_bytes!("../testdata/e2etestsfakecertprivatekey.pem");

fn openssl(args: &[&str]) -> Option<std::process::Output> {
    Command::new("openssl").args(args).output().ok()
}

fn have_openssl() -> bool {
    openssl(&["version"]).is_some_and(|o| o.status.success())
}

fn write(dir: &Path, name: &str, data: &[u8]) -> String {
    let p = dir.join(name);
    std::fs::write(&p, data).unwrap();
    p.to_str().unwrap().to_owned()
}

#[test]
fn openssl_verifies_our_cms_and_we_verify_openssl_cms() {
    if !have_openssl() {
        eprintln!("openssl not installed: skipped");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let cert = Certificate::from_pem(CERT).unwrap();
    let key = PrivateKey::from_pem(KEY).unwrap();
    let data = b"eyJtZXRhZGF0YSI6eyJjaXBoZXJ0ZXh0IjoiYWJjIn19";
    let sig = cms::sign(&cert, &key, data).unwrap();
    let sig_p = write(dir.path(), "sig.der", &sig);
    let data_p = write(dir.path(), "data", data);
    let cert_p = write(dir.path(), "cert.pem", CERT);
    let key_p = write(dir.path(), "key.pem", KEY);
    // CMS_verify(..., CMS_DETACHED | CMS_NO_SIGNER_CERT_VERIFY)
    let verified_p = dir.path().join("verified").to_string_lossy().into_owned();
    let out = openssl(&[
        "cms",
        "-verify",
        "-binary",
        "-inform",
        "DER",
        "-in",
        &sig_p,
        "-content",
        &data_p,
        "-noverify",
        "-out",
        &verified_p,
    ])
    .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // CMS_sign(cert, key, NULL, data, CMS_DETACHED) by OpenSSL, checked by us.
    let theirs_p = dir.path().join("theirs.der");
    let out = openssl(&[
        "cms",
        "-sign",
        "-binary",
        "-in",
        &data_p,
        "-signer",
        &cert_p,
        "-inkey",
        &key_p,
        "-outform",
        "DER",
        "-out",
        theirs_p.to_str().unwrap(),
    ])
    .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let theirs = std::fs::read(&theirs_p).unwrap();
    assert!(cms::verify(&theirs, data, &[CERT]));
    assert!(!cms::verify(&theirs, b"tampered", &[CERT]));
}

#[test]
fn openssl_accepts_our_csr_and_oaep() {
    if !have_openssl() {
        eprintln!("openssl not installed: skipped");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let key = PrivateKey::generate().unwrap();
    let csr = key.certificate_signing_request("bob").unwrap();
    let csr_p = write(dir.path(), "req.pem", csr.as_bytes());
    let out = openssl(&["req", "-in", &csr_p, "-noout", "-verify", "-subject"]).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let subject = String::from_utf8_lossy(&out.stdout);
    assert!(
        subject.contains("CN") && subject.contains("bob") && subject.contains("Nextcloud"),
        "{subject}"
    );

    // Our OAEP ciphertext decrypts with OpenSSL's SHA-256/MGF1-SHA-256 OAEP.
    let cert = Certificate::from_pem(CERT).unwrap();
    let secret = b"0123456789abcdef";
    let enc = encrypt_string_asymmetric(&cert, secret).unwrap();
    let enc_p = write(dir.path(), "enc.bin", &from_b64(enc.as_bytes()));
    let key_p = write(dir.path(), "key.pem", KEY);
    let out = openssl(&[
        "pkeyutl",
        "-decrypt",
        "-inkey",
        &key_p,
        "-in",
        &enc_p,
        "-pkeyopt",
        "rsa_padding_mode:oaep",
        "-pkeyopt",
        "rsa_oaep_md:sha256",
        "-pkeyopt",
        "rsa_mgf1_md:sha256",
    ])
    .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, secret);

    // And OpenSSL's ciphertext decrypts here.
    let cert_p = write(dir.path(), "cert.pem", CERT);
    let plain_p = write(dir.path(), "plain", secret);
    let out = openssl(&[
        "pkeyutl",
        "-encrypt",
        "-certin",
        "-inkey",
        &cert_p,
        "-in",
        &plain_p,
        "-pkeyopt",
        "rsa_padding_mode:oaep",
        "-pkeyopt",
        "rsa_oaep_md:sha256",
        "-pkeyopt",
        "rsa_mgf1_md:sha256",
    ])
    .unwrap();
    assert!(out.status.success());
    let key = PrivateKey::from_pem(KEY).unwrap();
    let dec = decrypt_string_asymmetric(&key, b64(&out.stdout).as_bytes()).unwrap();
    assert_eq!(from_b64(dec.as_bytes()), secret);
}
