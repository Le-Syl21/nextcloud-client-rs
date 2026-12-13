// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Port of `test/testclientsideencryption.cpp` (all 10 functions) and
//! checks of the formats against fixed vectors.

use super::*;

/// `convertToOldStorageFormat` of the upstream test: `|` → `fA==`.
fn convert_to_old_storage_format(cipher: &str) -> Vec<u8> {
    cipher.replace('|', "fA==").into_bytes()
}

/// `initTestCase`: logging setup only.
#[test]
fn init_test_case() {}

#[test]
fn should_encrypt_private_keys() {
    let cipher = encrypt_private_key(b"foo", b"bar", b"baz");
    let parts: Vec<&str> = cipher.split('|').collect();
    assert_eq!(parts.len(), 3);
    let encrypted_key = from_b64(parts[0].as_bytes());
    let iv = from_b64(parts[1].as_bytes());
    let salt = from_b64(parts[2].as_bytes());
    assert!(!encrypted_key.is_empty());
    assert_ne!(encrypted_key, b"bar");
    assert!(!iv.is_empty());
    assert_eq!(salt, b"baz");
}

#[test]
fn should_decrypt_private_keys() {
    let cipher = encrypt_private_key(b"foo", b"bar", b"baz");
    assert_eq!(
        decrypt_private_key(b"foo", cipher.as_bytes()).unwrap(),
        b"bar"
    );
    assert_eq!(extract_private_key_salt(cipher.as_bytes()), b"baz");
}

#[test]
fn should_decrypt_private_keys_in_old_storage_format() {
    let cipher = convert_to_old_storage_format(&encrypt_private_key(b"foo", b"bar", b"baz"));
    assert_eq!(decrypt_private_key(b"foo", &cipher).unwrap(), b"bar");
    assert_eq!(extract_private_key_salt(&cipher), b"baz");
}

#[test]
fn should_symmetric_encrypt_strings() {
    let cipher = encrypt_string_symmetric(b"foo", b"bar");
    let parts: Vec<&str> = cipher.split('|').collect();
    assert_eq!(parts.len(), 2);
    let encrypted = from_b64(parts[0].as_bytes());
    let iv = from_b64(parts[1].as_bytes());
    assert!(!encrypted.is_empty());
    assert_ne!(encrypted, b"bar");
    assert_eq!(iv.len(), 16);
}

#[test]
fn should_symmetric_decrypt_strings() {
    let cipher = encrypt_string_symmetric(b"foo", b"bar");
    assert_eq!(
        decrypt_string_symmetric(b"foo", cipher.as_bytes()).unwrap(),
        b"bar"
    );
}

#[test]
fn should_symmetric_decrypt_strings_in_old_storage_format() {
    let cipher = convert_to_old_storage_format(&encrypt_string_symmetric(b"foo", b"bar"));
    assert_eq!(decrypt_string_symmetric(b"foo", &cipher).unwrap(), b"bar");
}

/// `testStreamingDecryptor` with its four data rows: file encryption,
/// file decryption, then the streaming decryptor fed in pieces of
/// `bytesToRead`, the trailing bytes shorter than a tag merged into the
/// last piece like the upstream test does.
#[test]
fn test_streaming_decryptor() {
    for (total_bytes, bytes_to_read) in [(64usize, 2usize), (32, 8), (76, 64), (272, 256)] {
        let contents = generate_random(total_bytes);
        let key = generate_random(16);
        let iv = generate_random(16);
        let mut encrypted = Vec::new();
        let tag = file_encryption(&key, &iv, &mut &contents[..], &mut encrypted).unwrap();
        assert_eq!(&encrypted[encrypted.len() - 16..], &tag);

        let mut decrypted = Vec::new();
        file_decryption(
            &key,
            &iv,
            &mut &encrypted[..],
            encrypted.len() as u64,
            &mut decrypted,
        )
        .unwrap();
        assert_eq!(decrypted, contents);

        let mut d = StreamingDecryptor::new(&key, &iv, encrypted.len() as u64).unwrap();
        let mut out = Vec::new();
        let mut pos = 0;
        let mut pending = Vec::new();
        while pos < encrypted.len() {
            let remaining = encrypted.len() - pos;
            let to_read = remaining.min(bytes_to_read);
            if remaining - to_read != 0 && remaining - to_read < 16 {
                pending.extend_from_slice(&encrypted[pos..]);
                break;
            }
            out.extend(d.chunk_decryption(&encrypted[pos..pos + to_read]).unwrap());
            pos += to_read;
        }
        if !pending.is_empty() {
            out.extend(d.chunk_decryption(&pending).unwrap());
        }
        assert!(d.is_finished());
        assert_eq!(out, contents, "row {total_bytes}/{bytes_to_read}");
    }
}

#[test]
fn test_gzip_then_encrypt_data_and_back() {
    let key = generate_random(16);
    let iv = generate_random(16);
    let input = b"sample text for encryption test";
    let (encrypted, _tag) = gzip_then_encrypt_data(&key, input, &iv);
    assert!(!encrypted.is_empty());
    assert_eq!(
        decrypt_then_ungzip_data(&key, &encrypted, &iv).unwrap(),
        input
    );
}

/// rust_only: any split of the stream works, and a corrupted stream fails
/// at the end instead of producing a file.
#[test]
fn streaming_decryptor_any_split_and_bad_tag() {
    let contents = generate_random(5000);
    let key = generate_random(16);
    let iv = generate_random(16);
    let mut enc = Vec::new();
    file_encryption(&key, &iv, &mut &contents[..], &mut enc).unwrap();
    for piece in [1usize, 3, 15, 16, 17, 1000, 5016] {
        let mut d = StreamingDecryptor::new(&key, &iv, enc.len() as u64).unwrap();
        let mut out = Vec::new();
        for c in enc.chunks(piece) {
            out.extend(d.chunk_decryption(c).unwrap());
        }
        assert_eq!(out, contents);
    }
    let mut bad = enc.clone();
    bad[100] ^= 0x80;
    let mut sink = Vec::new();
    assert!(file_decryption(&key, &iv, &mut &bad[..], bad.len() as u64, &mut sink).is_err());
}

/// rust_only: PBKDF2 vectors (RFC 6070 for SHA-1; SHA-256 from
/// `openssl kdf`), and the three derivations of `decryptPrivateKey`.
#[test]
fn pbkdf2_vectors() {
    let mut out = [0u8; 20];
    pbkdf2::pbkdf2_hmac::<Sha1>(b"password", b"salt", 4096, &mut out);
    assert_eq!(to_hex(&out), "4b007901b765489abead49d926f721d065a429c1");
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(b"password", b"salt", 1, &mut out);
    assert_eq!(
        to_hex(&out),
        "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
    );
    let k = deprecated_generate_password("abc", b"salt");
    let k2 = deprecated_sha1_generate_password("abc", b"salt");
    let k3 = generate_password("abc", b"salt");
    assert!(k != k2 && k2 != k3);
}

/// rust_only: Qt's base64 decoder skips foreign characters and padding.
#[test]
fn from_b64_is_lenient_like_qt() {
    assert_eq!(from_b64(b"Zm9v"), b"foo");
    assert_eq!(from_b64(b"Zm9vYg=="), b"foob");
    assert_eq!(from_b64(b"Zm9v\nYg"), b"foob");
    assert_eq!(from_b64(b"Zm=9v"), b"foo");
    assert_eq!(from_b64(b""), b"");
}

#[test]
fn random_filename_is_a_uuid_v4_in_hex() {
    let n = generate_random_filename();
    assert_eq!(n.len(), 32);
    assert!(
        n.chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
    assert_eq!(&n[12..13], "4");
    assert!(matches!(&n[16..17], "8" | "9" | "a" | "b"));
}

#[test]
fn mnemonic_passphrase_strips_spaces_and_lowercases() {
    assert_eq!(mnemonic_passphrase("Abandon  Zoo able"), "abandonzooable");
}
