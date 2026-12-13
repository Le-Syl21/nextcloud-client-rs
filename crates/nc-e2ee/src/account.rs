// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The offline steps of `ClientSideEncryption`'s key setup: the private key
//! the server keeps, encrypted with the mnemonic (`encryptPrivateKey`,
//! `decryptPrivateKey`), and `checkEncryptionIsWorking`. The requests are
//! in `nc_dav::e2ee_jobs`, the flow in `nc_daemon::e2ee`.

use log::{info, warn};
use zeroize::Zeroizing;

use crate::helper::{
    decrypt_private_key, deprecated_generate_password, deprecated_sha1_generate_password,
    encrypt_private_key, extract_private_key_salt, generate_password, generate_random,
    mnemonic_passphrase,
};
use crate::keys::{Certificate, PrivateKey, decrypt_string_asymmetric, encrypt_string_asymmetric};

const LOG: &str = "nextcloud.sync.clientsideencryption";

/// `encryptPrivateKey()` (the part before the request): the value of
/// `privateKey=` for `POST private-key`.
pub fn encrypt_private_key_for_server(mnemonic: &str, key: &PrivateKey) -> String {
    let passphrase = Zeroizing::new(mnemonic_passphrase(mnemonic));
    let salt = generate_random(40);
    let secret = Zeroizing::new(generate_password(&passphrase, &salt));
    encrypt_private_key(&secret[..], key.to_pem().as_bytes(), &salt)
}

/// `decryptPrivateKey(key)` once the mnemonic is known: the current
/// derivation, then the two deprecated ones. `None` when none decrypts.
pub fn decrypt_private_key_from_server(mnemonic: &str, data: &[u8]) -> Option<PrivateKey> {
    let passphrase = Zeroizing::new(mnemonic_passphrase(mnemonic));
    let salt = extract_private_key_salt(data);
    type Derive = fn(&str, &[u8]) -> [u8; 32];
    let attempts: [Derive; 3] = [
        generate_password,
        deprecated_sha1_generate_password,
        deprecated_generate_password,
    ];
    for derive in attempts {
        let secret = Zeroizing::new(derive(&passphrase, &salt));
        if let Some(pem) = decrypt_private_key(&secret[..], data).map(Zeroizing::new) {
            match PrivateKey::from_pem(&pem) {
                Ok(k) => return Some(k),
                Err(e) => warn!(target: LOG, "decrypted private key does not parse: {e}"),
            }
        }
    }
    info!(target: LOG, "Could not decrypt the private key with this mnemonic");
    None
}

/// `checkEncryptionIsWorking`: 64 random bytes encrypted with the
/// certificate and decrypted with the key.
pub fn check_encryption_is_working(key: &PrivateKey, certificate: &Certificate) -> bool {
    let data = generate_random(64);
    let Some(encrypted) = encrypt_string_asymmetric(certificate, &data) else {
        return false;
    };
    decrypt_string_asymmetric(key, encrypted.as_bytes())
        .is_some_and(|b64| crate::helper::from_b64(b64.as_bytes()) == data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::tests::{CERT, KEY};

    #[test]
    fn private_key_round_trip_through_the_server_format() {
        let key = PrivateKey::from_pem(KEY).unwrap();
        let cert = Certificate::from_pem(CERT).unwrap();
        let mnemonic =
            "Abandon Ability able about above absent absorb abstract absurd abuse access accident";
        let blob = encrypt_private_key_for_server(mnemonic, &key);
        assert_eq!(blob.split('|').count(), 3);
        // Spaces and case do not matter (the passphrase drops both).
        let back = decrypt_private_key_from_server(
            &mnemonic.to_lowercase().replace(' ', ""),
            blob.as_bytes(),
        )
        .unwrap();
        assert!(check_encryption_is_working(&back, &cert));
        assert!(decrypt_private_key_from_server("wrong words", blob.as_bytes()).is_none());
    }

    #[test]
    fn deprecated_derivations_are_tried() {
        let key = PrivateKey::from_pem(KEY).unwrap();
        let salt = generate_random(40);
        let secret = deprecated_generate_password("abc", &salt);
        let blob = encrypt_private_key(&secret, key.to_pem().as_bytes(), &salt);
        assert!(decrypt_private_key_from_server("a b c", blob.as_bytes()).is_some());
    }
}
