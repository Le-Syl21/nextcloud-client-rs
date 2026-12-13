// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Streaming AES-128-GCM with any IV length (NIST SP 800-38D).
//!
//! Upstream streams files through OpenSSL's `EVP_aes_128_gcm` with 16-byte
//! IVs (`fileEncryption`, `fileDecryption`, `StreamingDecryptor`). The
//! RustCrypto `aes-gcm` crate is one-shot only, and aws-lc-rs only takes
//! 12-byte nonces, so this is GCM written out over the RustCrypto `aes`
//! block cipher and `ghash`: `J0` from the IV, CTR32 from `inc32(J0)`, GHASH
//! over the ciphertext and the length block, tag = `E(K, J0) ^ S`. No
//! additional authenticated data (upstream never uses any). The tests check
//! it against `aes-gcm` for every length up to several blocks.

use aes::Aes128;
use aes::cipher::{BlockCipherEncrypt, KeyInit};
use ghash::GHash;
use ghash::universal_hash::UniversalHash;

/// Size of the GCM tag upstream uses (`OCC::Constants::e2EeTagSize`).
pub const TAG_SIZE: usize = 16;

type Block = [u8; 16];

/// One AES-128-GCM operation (encryption or decryption) fed in pieces.
pub struct GcmStream {
    cipher: Aes128,
    ghash: GHash,
    j0: Block,
    counter: Block,
    keystream: Block,
    keystream_used: usize,
    pending: Block,
    pending_len: usize,
    len: u64,
}

impl GcmStream {
    /// Starts an operation with a 16-byte key and an IV of any non-zero
    /// length (upstream uses 16 bytes for files and metadata).
    pub fn new(key: &[u8; 16], iv: &[u8]) -> Self {
        let cipher = Aes128::new(&(*key).into());
        let mut h = ghash::Block::default();
        cipher.encrypt_block(&mut h);
        let j0 = if iv.len() == 12 {
            let mut j0 = [0u8; 16];
            j0[..12].copy_from_slice(iv);
            j0[15] = 1;
            j0
        } else {
            let mut g = GHash::new(&h);
            g.update_padded(iv);
            let mut len_block = [0u8; 16];
            len_block[8..].copy_from_slice(&((iv.len() as u64) * 8).to_be_bytes());
            g.update(&[len_block.into()]);
            g.finalize().into()
        };
        let mut counter = j0;
        inc32(&mut counter);
        Self {
            cipher,
            ghash: GHash::new(&h),
            j0,
            counter,
            keystream: [0; 16],
            keystream_used: 16,
            pending: [0; 16],
            pending_len: 0,
            len: 0,
        }
    }

    /// Encrypts `data` in place.
    pub fn encrypt(&mut self, data: &mut [u8]) {
        self.apply_keystream(data);
        self.hash_ciphertext(data);
    }

    /// Decrypts `data` in place (the tag is checked by [`Self::verify`]).
    pub fn decrypt(&mut self, data: &mut [u8]) {
        self.hash_ciphertext(data);
        self.apply_keystream(data);
    }

    /// The tag of everything processed so far.
    pub fn tag(mut self) -> [u8; TAG_SIZE] {
        if self.pending_len > 0 {
            let pending = self.pending;
            self.ghash.update_padded(&pending[..self.pending_len]);
        }
        let mut len_block = [0u8; 16];
        len_block[8..].copy_from_slice(&(self.len * 8).to_be_bytes());
        self.ghash.update(&[len_block.into()]);
        let s: Block = self.ghash.finalize().into();
        let mut ek_j0: ghash::Block = self.j0.into();
        self.cipher.encrypt_block(&mut ek_j0);
        let mut tag = [0u8; TAG_SIZE];
        for (i, t) in tag.iter_mut().enumerate() {
            *t = s[i] ^ ek_j0[i];
        }
        tag
    }

    /// Checks `expected` against the tag in constant time.
    pub fn verify(self, expected: &[u8]) -> bool {
        let tag = self.tag();
        if expected.len() != TAG_SIZE {
            return false;
        }
        let mut diff = 0u8;
        for (a, b) in tag.iter().zip(expected) {
            diff |= a ^ b;
        }
        diff == 0
    }

    fn apply_keystream(&mut self, data: &mut [u8]) {
        for byte in data.iter_mut() {
            if self.keystream_used == 16 {
                let mut block: ghash::Block = self.counter.into();
                self.cipher.encrypt_block(&mut block);
                self.keystream = block.into();
                self.keystream_used = 0;
                inc32(&mut self.counter);
            }
            *byte ^= self.keystream[self.keystream_used];
            self.keystream_used += 1;
        }
    }

    fn hash_ciphertext(&mut self, mut data: &[u8]) {
        self.len += data.len() as u64;
        if self.pending_len > 0 {
            let take = (16 - self.pending_len).min(data.len());
            self.pending[self.pending_len..self.pending_len + take].copy_from_slice(&data[..take]);
            self.pending_len += take;
            data = &data[take..];
            if self.pending_len < 16 {
                return;
            }
            self.ghash.update(&[self.pending.into()]);
            self.pending_len = 0;
        }
        let full = data.len() / 16 * 16;
        let (blocks, rest) = data.split_at(full);
        for block in blocks.as_chunks::<16>().0 {
            self.ghash.update(&[(*block).into()]);
        }
        self.pending[..rest.len()].copy_from_slice(rest);
        self.pending_len = rest.len();
    }
}

fn inc32(block: &mut Block) {
    let c = u32::from_be_bytes([block[12], block[13], block[14], block[15]]).wrapping_add(1);
    block[12..].copy_from_slice(&c.to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes_gcm::aead::Aead;
    use aes_gcm::aead::consts::{U12, U16};
    use aes_gcm::{AesGcm, Nonce};

    fn reference(key: &[u8; 16], iv: &[u8], data: &[u8]) -> Vec<u8> {
        if iv.len() == 16 {
            let c = AesGcm::<Aes128, U16>::new(&(*key).into());
            c.encrypt(&Nonce::<U16>::try_from(iv).unwrap(), data)
                .unwrap()
        } else {
            let c = AesGcm::<Aes128, U12>::new(&(*key).into());
            c.encrypt(&Nonce::<U12>::try_from(iv).unwrap(), data)
                .unwrap()
        }
    }

    /// Every length from 0 to 100 bytes and a few big ones, fed in uneven
    /// pieces, equals aes-gcm's one-shot output; decryption round-trips and
    /// a flipped bit fails the tag.
    #[test]
    fn matches_aes_gcm_for_all_lengths_and_split_points() {
        let key: [u8; 16] = core::array::from_fn(|i| i as u8 * 7 + 1);
        for iv_len in [12usize, 16] {
            let iv: Vec<u8> = (0..iv_len as u8).map(|i| i.wrapping_mul(13)).collect();
            for len in (0..100).chain([255, 256, 1024, 1025, 4099]) {
                let data: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
                let expected = reference(&key, &iv, &data);
                for piece in [1usize, 5, 16, 17, 1000] {
                    let mut g = GcmStream::new(&key, &iv);
                    let mut out = data.clone();
                    for c in out.chunks_mut(piece) {
                        g.encrypt(c);
                    }
                    out.extend_from_slice(&g.tag());
                    assert_eq!(out, expected, "len {len} piece {piece} iv {iv_len}");

                    let mut d = GcmStream::new(&key, &iv);
                    let mut plain = expected[..len].to_vec();
                    for c in plain.chunks_mut(piece) {
                        d.decrypt(c);
                    }
                    assert_eq!(plain, data);
                    assert!(d.verify(&expected[len..]));
                }
                if len > 0 {
                    let mut bad = expected[..len].to_vec();
                    bad[0] ^= 1;
                    let mut d = GcmStream::new(&key, &iv);
                    d.decrypt(&mut bad);
                    assert!(!d.verify(&expected[len..]));
                }
            }
        }
    }

    /// NIST GCM test case 2 (AES-128, 96-bit IV, one zero block).
    #[test]
    fn nist_test_case_2() {
        let key = [0u8; 16];
        let iv = [0u8; 12];
        let mut data = [0u8; 16];
        let mut g = GcmStream::new(&key, &iv);
        g.encrypt(&mut data);
        assert_eq!(
            data,
            *b"\x03\x88\xda\xce\x60\xb6\xa3\x92\xf3\x28\xc2\xb9\x71\xb2\xfe\x78"
        );
        assert_eq!(
            g.tag(),
            *b"\xab\x6e\x47\xd4\x2c\xec\x13\xbd\xf5\x3a\x67\xb2\x12\x57\xbd\xdf"
        );
    }
}
