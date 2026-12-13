// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! `EncryptionHelper` (`clientsideencryption.cpp`): symmetric encryption of
//! strings and of the private key, PBKDF2, file and buffer encryption, gzip
//! of the v2 metadata, and the streaming decryptor of downloads.
//!
//! Formats (see docs/e2ee-plan.md §3):
//! - strings: AES-128-GCM, 16-byte IV, plaintext `base64(data)`, output
//!   `base64(ct||tag)|base64(iv)`;
//! - private key: AES-256-GCM, 12-byte IV, plaintext `base64(pem)`, output
//!   `base64(ct||tag)|base64(iv)|base64(salt)`;
//! - files and buffers: AES-128-GCM, raw, tag appended.
//!
//! Upstream returns an empty `QByteArray` on failure; these return `None`.
//! Upstream hands OpenSSL whatever key buffer it gets (OpenSSL reads the
//! cipher's key length from it); keys of another length are zero-padded or
//! truncated here, which only matters for the upstream tests that use the
//! 3-byte key "foo".

use std::io::{self, Read, Write};

use aes::{Aes128, Aes256};
use aes_gcm::aead::consts::{U12, U16};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{AesGcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use log::{info, warn};
use sha1::Sha1;
use sha2::Sha256;

use crate::gcm::{GcmStream, TAG_SIZE};

const LOG: &str = "nextcloud.sync.clientsideencryption";

/// Block size of upstream's streaming loops (`blockSize`).
pub const BLOCK_SIZE: usize = 1024;

/// `generateRandom(size)`: bytes from the CSPRNG.
pub fn generate_random(size: usize) -> Vec<u8> {
    let mut out = vec![0u8; size];
    aws_lc_rs::rand::fill(&mut out).expect("system random generator");
    out
}

/// `generateRandomFilename()`: `QUuid::createUuid().toRfc4122().toHex()`,
/// a version 4 UUID as 32 lowercase hex digits.
pub fn generate_random_filename() -> String {
    let mut b = generate_random(16);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    to_hex(&b)
}

/// Lowercase hex, like `QByteArray::toHex()`.
pub fn to_hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

/// `QByteArray::toBase64()`.
pub fn b64(data: &[u8]) -> String {
    STANDARD.encode(data)
}

/// `QByteArray::fromBase64()`: never fails; every character outside the
/// base64 alphabet (padding included) is skipped and the bits left over at
/// the end are dropped, like Qt's decoder.
pub fn from_b64(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    let (mut buf, mut nbits) = (0u32, 0u32);
    for &c in data {
        let d = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        buf = (buf << 6) | u32::from(d);
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            out.push((buf >> nbits) as u8);
            buf &= (1 << nbits) - 1;
        }
    }
    out
}

fn fit_key<const N: usize>(key: &[u8]) -> [u8; N] {
    let mut out = [0u8; N];
    let n = key.len().min(N);
    out[..n].copy_from_slice(&key[..n]);
    if key.len() != N {
        warn!(target: LOG, "key of {} bytes used where {N} are expected", key.len());
    }
    out
}

/// PBKDF2 of the mnemonic (`generatePassword`): HMAC-SHA256, 600 000
/// iterations, 32 bytes. The passphrase is the mnemonic without spaces,
/// lower-cased, encoded like `toLocal8Bit()` (UTF-8).
pub fn generate_password(passphrase: &str, salt: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(passphrase.as_bytes(), salt, 600_000, &mut out);
    out
}

/// `deprecatedSha1GeneratePassword`: HMAC-SHA1, 600 000 iterations.
pub fn deprecated_sha1_generate_password(passphrase: &str, salt: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha1>(passphrase.as_bytes(), salt, 600_000, &mut out);
    out
}

/// `deprecatedGeneratePassword`: HMAC-SHA1, 1 024 iterations.
pub fn deprecated_generate_password(passphrase: &str, salt: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha1>(passphrase.as_bytes(), salt, 1024, &mut out);
    out
}

/// The passphrase upstream derives from a mnemonic: spaces removed and
/// lower-cased (`encryptPrivateKey`, `decryptPrivateKey`).
pub fn mnemonic_passphrase(mnemonic: &str) -> String {
    mnemonic.split(' ').collect::<String>().to_lowercase()
}

/// `splitCipherParts`: `a|b|c`, or the old format separated by `fA==`
/// (base64 of `|`) when there is no `|`.
pub fn split_cipher_parts(data: &[u8]) -> Vec<Vec<u8>> {
    if data.contains(&b'|') {
        return data.split(|&c| c == b'|').map(<[u8]>::to_vec).collect();
    }
    let sep = b"fA==";
    let mut parts = Vec::new();
    let mut rest = data;
    while let Some(i) = rest.windows(sep.len()).position(|w| w == sep) {
        parts.push(rest[..i].to_vec());
        rest = &rest[i + sep.len()..];
    }
    parts.push(rest.to_vec());
    parts
}

/// `encryptPrivateKey(key, privateKey, salt)`: AES-256-GCM of
/// `base64(privateKey)` with a 12-byte IV.
pub fn encrypt_private_key(key: &[u8], private_key: &[u8], salt: &[u8]) -> String {
    let iv = generate_random(12);
    let cipher = AesGcm::<Aes256, U12>::new(&fit_key::<32>(key).into());
    let ct = cipher
        .encrypt(
            &Nonce::<U12>::try_from(&iv[..]).expect("12-byte IV"),
            b64(private_key).as_bytes(),
        )
        .expect("AES-GCM encryption");
    format!("{}|{}|{}", b64(&ct), b64(&iv), b64(salt))
}

/// `decryptPrivateKey(key, data)`: `None` when the tag does not match.
pub fn decrypt_private_key(key: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    let parts = split_cipher_parts(data);
    if parts.len() < 2 {
        info!(target: LOG, "Not enough parts found");
        return None;
    }
    let ct = from_b64(&parts[0]);
    let iv = from_b64(&parts[1]);
    let plain = gcm_decrypt_256(&fit_key::<32>(key), &iv, &ct)?;
    Some(from_b64(&plain))
}

/// `extractPrivateKeySalt(data)`.
pub fn extract_private_key_salt(data: &[u8]) -> Vec<u8> {
    let parts = split_cipher_parts(data);
    if parts.len() < 3 {
        info!(target: LOG, "Not enough parts found");
        return Vec::new();
    }
    from_b64(&parts[2])
}

/// `encryptStringSymmetric(key, data)`: AES-128-GCM of `base64(data)` with
/// a 16-byte IV.
pub fn encrypt_string_symmetric(key: &[u8], data: &[u8]) -> String {
    let iv = generate_random(16);
    let cipher = AesGcm::<Aes128, U16>::new(&fit_key::<16>(key).into());
    let ct = cipher
        .encrypt(
            &Nonce::<U16>::try_from(&iv[..]).expect("16-byte IV"),
            b64(data).as_bytes(),
        )
        .expect("AES-GCM encryption");
    format!("{}|{}", b64(&ct), b64(&iv))
}

/// `decryptStringSymmetric(key, data)`.
pub fn decrypt_string_symmetric(key: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    let parts = split_cipher_parts(data);
    if parts.len() < 2 {
        info!(target: LOG, "Not enough parts found");
        return None;
    }
    let ct = from_b64(&parts[0]);
    let iv = from_b64(&parts[1]);
    let plain = gcm_decrypt_128(&fit_key::<16>(key), &iv, &ct)?;
    Some(from_b64(&plain))
}

/// AES-256-GCM decryption of `ct||tag` with an IV of any length.
fn gcm_decrypt_256(key: &[u8; 32], iv: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < TAG_SIZE {
        return None;
    }
    let r = match iv.len() {
        12 => AesGcm::<Aes256, U12>::new(&(*key).into())
            .decrypt(&Nonce::<U12>::try_from(iv).ok()?, data),
        16 => AesGcm::<Aes256, U16>::new(&(*key).into())
            .decrypt(&Nonce::<U16>::try_from(iv).ok()?, data),
        _ => {
            warn!(target: LOG, "unsupported IV length {}", iv.len());
            return None;
        }
    };
    r.map_err(|_| info!(target: LOG, "Tag did not match!")).ok()
}

/// AES-128-GCM decryption of `ct||tag` with an IV of any length.
fn gcm_decrypt_128(key: &[u8; 16], iv: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < TAG_SIZE || iv.is_empty() {
        return None;
    }
    let (ct, tag) = data.split_at(data.len() - TAG_SIZE);
    let mut g = GcmStream::new(key, iv);
    let mut plain = ct.to_vec();
    g.decrypt(&mut plain);
    if g.verify(tag) {
        Some(plain)
    } else {
        info!(target: LOG, "Tag did not match!");
        None
    }
}

/// `dataEncryption(key, iv, input)`: `ct||tag` and the tag.
pub fn data_encryption(key: &[u8], iv: &[u8], input: &[u8]) -> (Vec<u8>, [u8; TAG_SIZE]) {
    let mut g = GcmStream::new(&fit_key::<16>(key), iv);
    let mut out = input.to_vec();
    g.encrypt(&mut out);
    let tag = g.tag();
    out.extend_from_slice(&tag);
    (out, tag)
}

/// `dataDecryption(key, iv, input)` (`input` is `ct||tag`).
pub fn data_decryption(key: &[u8], iv: &[u8], input: &[u8]) -> Option<Vec<u8>> {
    gcm_decrypt_128(&fit_key::<16>(key), iv, input)
}

/// `gzipThenEncryptData(key, data, iv)`: gzip, then [`data_encryption`].
pub fn gzip_then_encrypt_data(key: &[u8], data: &[u8], iv: &[u8]) -> (Vec<u8>, [u8; TAG_SIZE]) {
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(data).expect("gzip to memory");
    let zipped = gz.finish().expect("gzip to memory");
    data_encryption(key, iv, &zipped)
}

/// `decryptThenUnGzipData(key, data, iv)`.
pub fn decrypt_then_ungzip_data(key: &[u8], data: &[u8], iv: &[u8]) -> Option<Vec<u8>> {
    let zipped = data_decryption(key, iv, data)?;
    let mut out = Vec::new();
    GzDecoder::new(&zipped[..]).read_to_end(&mut out).ok()?;
    Some(out)
}

/// `fileEncryption(key, iv, input, output)`: streams `input` into
/// `output` as `ct||tag` and returns the tag.
pub fn file_encryption(
    key: &[u8],
    iv: &[u8],
    input: &mut impl Read,
    output: &mut impl Write,
) -> io::Result<[u8; TAG_SIZE]> {
    let mut g = GcmStream::new(&fit_key::<16>(key), iv);
    let mut buf = vec![0u8; 64 * BLOCK_SIZE];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        g.encrypt(&mut buf[..n]);
        output.write_all(&buf[..n])?;
    }
    let tag = g.tag();
    output.write_all(&tag)?;
    output.flush()?;
    Ok(tag)
}

/// `fileDecryption(key, iv, input, output)`: `input` holds `size` bytes
/// (`ct||tag`). Fails, after writing the unauthenticated plaintext, when
/// the tag does not match: callers write to a temporary file and drop it.
pub fn file_decryption(
    key: &[u8],
    iv: &[u8],
    input: &mut impl Read,
    size: u64,
    output: &mut impl Write,
) -> io::Result<()> {
    if size < TAG_SIZE as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "encrypted file shorter than its tag",
        ));
    }
    let mut d = StreamingDecryptor::new(key, iv, size)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid key or IV"))?;
    let mut buf = vec![0u8; 64 * BLOCK_SIZE];
    let mut done = 0u64;
    while done < size {
        let n = input.read(&mut buf)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let n = n.min((size - done) as usize);
        let plain = d.chunk_decryption(&buf[..n])?;
        output.write_all(&plain)?;
        done += n as u64;
    }
    output.flush()
}

/// `StreamingDecryptor`: decrypts a download as it arrives, in pieces of
/// any size; the last [`TAG_SIZE`] bytes of the stream are the tag.
///
/// Unlike upstream, which needs the caller to keep the tag in the last
/// piece, this holds back the trailing bytes itself, so any split works.
pub struct StreamingDecryptor {
    gcm: Option<GcmStream>,
    total: u64,
    seen: u64,
    tail: Vec<u8>,
    finished: bool,
}

impl StreamingDecryptor {
    /// `None` like upstream's `isInitialized() == false` (empty key or IV,
    /// or a stream too short to hold a tag).
    pub fn new(key: &[u8], iv: &[u8], total_size: u64) -> Option<Self> {
        if key.is_empty() || iv.is_empty() || total_size < TAG_SIZE as u64 {
            return None;
        }
        Some(Self {
            gcm: Some(GcmStream::new(&fit_key::<16>(key), iv)),
            total: total_size,
            seen: 0,
            tail: Vec::with_capacity(TAG_SIZE),
            finished: false,
        })
    }

    /// `chunkDecryption`: the plaintext available so far. The last call
    /// checks the tag and fails if it does not match.
    pub fn chunk_decryption(&mut self, input: &[u8]) -> io::Result<Vec<u8>> {
        if self.finished || self.seen + input.len() as u64 > self.total {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Chunk is out of range!",
            ));
        }
        self.seen += input.len() as u64;
        let mut data = std::mem::take(&mut self.tail);
        data.extend_from_slice(input);
        let keep = TAG_SIZE.min(data.len());
        let tail = data.split_off(data.len() - keep);
        self.tail = tail;
        let gcm = self.gcm.as_mut().expect("decryptor in use");
        gcm.decrypt(&mut data);
        if self.seen == self.total {
            self.finished = true;
            let gcm = self.gcm.take().expect("decryptor in use");
            if !gcm.verify(&self.tail) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Could finalize decryption",
                ));
            }
        }
        Ok(data)
    }

    /// `isFinished()`.
    pub fn is_finished(&self) -> bool {
        self.finished
    }
}

#[cfg(test)]
mod tests;
