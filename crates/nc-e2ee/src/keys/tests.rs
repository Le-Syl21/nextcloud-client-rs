// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

pub(crate) const CERT: &[u8] = include_bytes!("../../testdata/e2etestsfakecert.pem");
pub(crate) const KEY: &[u8] = include_bytes!("../../testdata/e2etestsfakecertprivatekey.pem");
pub(crate) const PUBKEY: &[u8] = include_bytes!("../../testdata/e2etestsfakecertpublickey.pem");

#[test]
fn fixture_key_matches_fixture_certificate() {
    let cert = Certificate::from_pem(CERT).unwrap();
    let key = PrivateKey::from_pem(KEY).unwrap();
    assert!(key.matches(&cert));
    assert_eq!(key.public_key_pem().unwrap().as_bytes(), PUBKEY);
    // PEM written back byte for byte like OpenSSL / Qt.
    assert_eq!(key.to_pem().as_bytes(), KEY);
    assert_eq!(cert.to_pem().as_bytes(), CERT);
}

#[test]
fn oaep_round_trip_like_check_encryption_is_working() {
    let cert = Certificate::from_pem(CERT).unwrap();
    let key = PrivateKey::from_pem(KEY).unwrap();
    let data = crate::helper::generate_random(64);
    let enc = encrypt_string_asymmetric(&cert, &data).unwrap();
    let dec = decrypt_string_asymmetric(&key, enc.as_bytes()).unwrap();
    assert_eq!(from_b64(dec.as_bytes()), data);
}

#[test]
fn generated_key_and_csr() {
    let key = PrivateKey::generate().unwrap();
    let pem = key.to_pem();
    let back = PrivateKey::from_pem(pem.as_bytes()).unwrap();
    assert_eq!(back.pkcs8_der(), key.pkcs8_der());
    let csr = key
        .certificate_signing_request("alice@example.com")
        .unwrap();
    assert!(csr.starts_with("-----BEGIN CERTIFICATE REQUEST-----\n"));
    let (_, der) = pem_decode(csr.as_bytes()).unwrap();
    let req = CertReq::from_der(&der).unwrap();
    assert_eq!(
        req.info.subject.common_name().unwrap().unwrap().value(),
        "alice@example.com"
    );
    assert!(verify_rsa(
        OID_SHA256_WITH_RSA,
        &key.public_key_der().unwrap(),
        &req.info.to_der().unwrap(),
        req.signature.raw_bytes()
    ));
}

#[test]
fn pkcs1_private_key_is_accepted() {
    let key = PrivateKey::from_pem(KEY).unwrap();
    // The PKCS#8 wrapper ends with the PKCS#1 key as an OCTET STRING.
    #[derive(der::Sequence)]
    struct Info {
        version: u8,
        algorithm: AlgorithmIdentifierOwned,
        private_key: OctetString,
    }
    let info = Info::from_der(key.pkcs8_der()).unwrap();
    let pkcs1 = pem_encode("RSA PRIVATE KEY", info.private_key.as_bytes());
    let again = PrivateKey::from_pem(pkcs1.as_bytes()).unwrap();
    assert!(again.matches(&Certificate::from_pem(CERT).unwrap()));
    assert!(PrivateKey::from_pem(info.private_key.as_bytes()).is_ok());
}

#[test]
fn fingerprint_is_base64_sha256_of_der() {
    let cert = Certificate::from_pem(CERT).unwrap();
    let fp = cert.sha256_fingerprint();
    assert_eq!(from_b64(fp.as_bytes()).len(), 32);
}
