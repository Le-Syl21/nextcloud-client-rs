// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::keys::tests::{CERT, KEY};

#[test]
fn sign_then_verify() {
    let cert = Certificate::from_pem(CERT).unwrap();
    let key = PrivateKey::from_pem(KEY).unwrap();
    let data = b"eyJtZXRhZGF0YSI6e319";
    let sig = sign(&cert, &key, data).unwrap();
    assert!(verify(&sig, data, &[CERT]));
    assert!(!verify(&sig, b"other", &[CERT]));
    // Valid signature, but the signer is not one of the folder users.
    let other = PrivateKey::generate().unwrap();
    let _ = other;
    assert!(!verify(&sig, data, &[]));
    let mut bad = sig.clone();
    let n = bad.len();
    bad[n - 5] ^= 1;
    assert!(!verify(&bad, data, &[CERT]));
}
