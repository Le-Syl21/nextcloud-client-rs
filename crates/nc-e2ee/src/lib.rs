// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! `nc-e2ee`: end-to-end encryption of the (unofficial) Rust port of the
//! Nextcloud desktop client, mirroring upstream `clientsideencryption.cpp`
//! and `foldermetadata.cpp` (nextcloud/desktop tag `v34.0.5`).
//!
//! Pure code: cryptography, key and certificate handling, the folder
//! metadata formats. The network calls live in `nc-dav`, the account
//! set-up in `nc-daemon`, the sync engine paths in `nc-sync`. See
//! `docs/e2ee-plan.md`.

#![forbid(unsafe_code)]

pub mod account;
pub mod cms;
pub mod gcm;
pub mod helper;
pub mod keys;
pub mod metadata;
pub mod qjson;
pub mod wordlist;

pub use keys::{Certificate, KeyError, PrivateKey};

/// `WordList::getRandomWords(12)` joined with spaces: twelve distinct words
/// drawn uniformly (`getRandomNumber`: 8 random bytes modulo 2 048).
pub fn generate_mnemonic() -> String {
    let mut words: Vec<&str> = Vec::with_capacity(12);
    while words.len() < 12 {
        let r = helper::generate_random(8);
        let n = u64::from_be_bytes(r.try_into().expect("8 bytes"));
        let word = wordlist::WORDS[(n % wordlist::WORDS.len() as u64) as usize];
        if !words.contains(&word) {
            words.push(word);
        }
    }
    words.join(" ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn mnemonic_has_twelve_distinct_list_words() {
        let m = super::generate_mnemonic();
        let words: Vec<&str> = m.split(' ').collect();
        assert_eq!(words.len(), 12);
        for w in &words {
            assert!(super::wordlist::WORDS.contains(w));
            assert_eq!(words.iter().filter(|x| *x == w).count(), 1);
        }
    }

    /// The list is upstream's (BIP-39 English), in order.
    #[test]
    fn word_list_is_bip39_english() {
        use super::wordlist::WORDS;
        assert_eq!(WORDS[0], "abandon");
        assert_eq!(WORDS[2047], "zoo");
        let mut sorted = WORDS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), 2048);
        assert_eq!(sorted, WORDS.to_vec());
    }
}
