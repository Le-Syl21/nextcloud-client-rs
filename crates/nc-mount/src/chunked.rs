// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Chunked upload (Nextcloud chunking v2) of one file, for uploads larger
//! than the chunk size.
//!
//! The same requests as the sync engine's `PropagateUploadFileNG`
//! (`nc_sync::propagator::upload`), without its journal: a mount does not
//! resume an interrupted transfer, it starts again.
//!
//! 1. `MKCOL uploads/<user>/<transfer id>` with `Destination` and
//!    `OC-Total-Length`;
//! 2. `PUT <folder>/00001`, `00002`, … with `OC-Chunk-Offset`; the chunk
//!    size follows the time each chunk took, as upstream does;
//! 3. `MOVE <folder>/.file` to the file, with `X-OC-Mtime`,
//!    `OC-Total-Length` and the precondition (`If` on the destination's
//!    etag, or `Overwrite: F` for a file that must not exist yet).
//!
//! On failure the upload folder is deleted.

use std::path::Path;
use std::time::{Duration, Instant};

use nc_dav::Account;
use nc_dav::account::{concat_url_path, to_percent_encoding_keep_slash};
use nc_dav::jobs::{self, JobOptions, Target};
use nc_dav::reply::Reply;
use nc_dav::transport::Body;
use nc_sync::SyncOptions;
use nc_sync::options::CHUNK_V2_MIN_CHUNK_SIZE;

use crate::remote::{Precondition, PutResult, RemoteError, RemoteResult, parse_file_id, unquote};

const LOG: &str = "nc_mount::chunked";

/// `ConfigFile` defaults of the sync client (`chunkSize`, `minChunkSize`,
/// `maxChunkSize`).
const CONFIG_CHUNK_SIZE: i64 = 100 * 1024 * 1024;
const CONFIG_MIN_CHUNK_SIZE: i64 = 5 * 1024 * 1024;
const CONFIG_MAX_CHUNK_SIZE: i64 = 100 * 1024 * 1024;

/// The chunk sizes of an account, as `Folder::initializeSyncOptions`
/// computes them for a sync.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkSizes {
    /// Whether the server does chunking v2 (`dav.chunking` ≥ 1.0).
    pub enabled: bool,
    /// The first chunk size; a file larger than this is uploaded in chunks.
    pub initial: u64,
    pub min: u64,
    pub max: u64,
    /// The time a chunk should take (dynamic chunk sizing; zero disables it).
    pub target_duration: Duration,
}

impl ChunkSizes {
    /// From the account's capabilities, the client defaults and the
    /// `OWNCLOUD_CHUNK_SIZE`, `OWNCLOUD_MIN_CHUNK_SIZE`,
    /// `OWNCLOUD_MAX_CHUNK_SIZE`, `OWNCLOUD_TARGET_CHUNK_UPLOAD_DURATION`
    /// environment variables, like a sync.
    pub fn for_account(account: &Account) -> Self {
        let caps = account.capabilities();
        let mut opt = SyncOptions::default();
        opt.set_min_chunk_size(CONFIG_MIN_CHUNK_SIZE);
        let caps_max = caps.max_chunk_size();
        if caps_max > 0 {
            opt.set_max_chunk_size(caps_max);
            opt.initial_chunk_size = caps_max;
        } else {
            opt.set_max_chunk_size(CONFIG_MAX_CHUNK_SIZE);
            opt.initial_chunk_size = CONFIG_CHUNK_SIZE.clamp(
                CONFIG_MIN_CHUNK_SIZE,
                CONFIG_MAX_CHUNK_SIZE.max(CONFIG_MIN_CHUNK_SIZE),
            );
        }
        opt.fill_from_environment_variables();
        opt.verify_chunk_sizes();
        let positive = |v: i64| u64::try_from(v).unwrap_or(0).max(1);
        Self {
            enabled: caps.chunking_ng(),
            initial: positive(opt.initial_chunk_size),
            min: positive(opt.min_chunk_size()),
            max: positive(opt.max_chunk_size()),
            target_duration: opt.target_chunk_upload_duration,
        }
    }

    /// Whether a file of `len` bytes is uploaded in chunks.
    pub fn applies_to(&self, len: u64) -> bool {
        self.enabled && len > self.initial
    }

    /// The next chunk size after a chunk of `sent` bytes took `took`
    /// (`PropagateUploadFileNG::slotPutFinished`: an exponential moving
    /// average towards the size that would take the target duration).
    pub fn next_size(&self, current: u64, sent: u64, took: Duration) -> u64 {
        if self.target_duration.is_zero() {
            return current;
        }
        let upload_ms = took.as_millis() + 1; // add one to avoid div-by-zero
        let predicted = u128::from(sent) * self.target_duration.as_millis() / upload_ms;
        let predicted = u64::try_from(predicted).unwrap_or(u64::MAX);
        let target = current / 2 + predicted / 2;
        target.max(self.min).min(self.max.max(self.min))
    }
}

impl Default for ChunkSizes {
    fn default() -> Self {
        Self {
            enabled: false,
            initial: CONFIG_CHUNK_SIZE as u64,
            min: CHUNK_V2_MIN_CHUNK_SIZE as u64,
            max: CONFIG_MAX_CHUNK_SIZE as u64,
            target_duration: Duration::from_secs(60),
        }
    }
}

/// `adjustLastJobTimeout`: the final MOVE assembles the file on the
/// server, which takes longer for large files (3 min per GB, at most
/// 30 min, at least the usual timeout).
fn move_timeout(base: Duration, file_size: u64) -> Duration {
    const THREE_MINUTES_MS: f64 = 3.0 * 60.0 * 1000.0;
    const THIRTY_MINUTES_MS: u64 = 30 * 60 * 1000;
    let lo =
        (THIRTY_MINUTES_MS - 1).min((THREE_MINUTES_MS * file_size as f64 / 1e9).round() as u64);
    let base = u64::try_from(base.as_millis()).unwrap_or(u64::MAX);
    Duration::from_millis(lo.max(base.min(THIRTY_MINUTES_MS)))
}

/// A random number (`RandomState` is seeded randomly for each process and
/// each instance).
fn random_u32() -> u32 {
    use std::hash::{BuildHasher as _, Hasher as _};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default(),
    );
    h.finish() as u32
}

fn error(what: &str, path: &str, reply: &Reply) -> RemoteError {
    RemoteError::new(
        reply.http_status,
        format!("{what} {path}: {}", reply.error_string()),
    )
}

/// Uploads the first `len` bytes of `file` to `path` (relative to the DAV
/// root) in chunks.
#[allow(clippy::too_many_arguments)]
pub async fn upload(
    account: &Account,
    sizes: &ChunkSizes,
    path: &str,
    file: &Path,
    len: u64,
    mtime: i64,
    precondition: &Precondition,
    timeout: Duration,
) -> RemoteResult<PutResult> {
    let transfer_id = (random_u32() & 0x7fff_ffff) ^ ((len as u32) << 16) ^ (mtime as u32);
    let folder = account.account_path_for(&format!(
        "remote.php/dav/uploads/{}/{transfer_id}",
        account.dav_user()
    ));
    let result = upload_into(
        account,
        sizes,
        &folder,
        path,
        file,
        len,
        mtime,
        precondition,
        timeout,
    )
    .await;
    if result.is_err() {
        // The server keeps an abandoned upload folder (and its chunks) for
        // a day otherwise.
        let reply = jobs::delete(
            account,
            &Target::Absolute(folder.clone()),
            &[],
            false,
            &JobOptions::default(),
        )
        .await;
        if !matches!(reply.http_status, 200 | 204 | 404) {
            log::debug!(target: LOG, "Could not delete the upload folder {folder}: {}", reply.error_string());
        }
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn upload_into(
    account: &Account,
    sizes: &ChunkSizes,
    folder: &str,
    path: &str,
    file: &Path,
    len: u64,
    mtime: i64,
    precondition: &Precondition,
    timeout: Duration,
) -> RemoteResult<PutResult> {
    use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};

    // `destinationHeader()`: the file's full URL.
    let destination_url = format!(
        "{}/{}",
        account.dav_url_string().trim_end_matches('/'),
        to_percent_encoding_keep_slash(path.trim_start_matches('/'))
    )
    .into_bytes();
    let total = len.to_string().into_bytes();
    let opts = JobOptions {
        timeout,
        ..JobOptions::default()
    };

    let reply = jobs::mkcol(
        account,
        &Target::Absolute(folder.to_owned()),
        &[
            ("OC-Total-Length", total.clone()),
            ("Destination", destination_url.clone()),
        ],
        &opts,
    )
    .await;
    if reply.http_status != 201 {
        return Err(error("MKCOL", folder, &reply));
    }

    let mut chunk_size = sizes.initial;
    let mut sent = 0u64;
    let mut number = 1u32; // chunking v2 numbers chunks from 1 to 10000
    while sent < len {
        let size = chunk_size.min(len - sent);
        let mut f = tokio::fs::File::open(file)
            .await
            .map_err(|e| RemoteError::new(0, format!("PUT {path}: {e}")))?;
        f.seek(std::io::SeekFrom::Start(sent))
            .await
            .map_err(|e| RemoteError::new(0, format!("PUT {path}: {e}")))?;
        let body = Body::from_stream(tokio_util::io::ReaderStream::new(f.take(size)), Some(size));
        // Leading zeros: the server orders the chunks by name.
        let url = concat_url_path(folder, &format!("{number:05}"));
        let started = Instant::now();
        let reply = jobs::put(
            account,
            &Target::Absolute(url.clone()),
            &[
                ("OC-Chunk-Offset", sent.to_string().into_bytes()),
                ("Destination", destination_url.clone()),
                ("OC-Total-Length", total.clone()),
            ],
            body,
            &opts,
        )
        .await;
        if !matches!(reply.http_status, 200 | 201 | 204) {
            return Err(error("PUT", &url, &reply));
        }
        sent += size;
        number += 1;
        chunk_size = sizes.next_size(chunk_size, size, started.elapsed());
        log::debug!(target: LOG, "{path}: {sent}/{len} bytes sent, next chunk {chunk_size} bytes");
    }

    // finishUpload: assemble with a MOVE.
    let destination = account.dav_path_for(path);
    let mut headers: Vec<(&str, Vec<u8>)> = vec![
        ("X-OC-Mtime", mtime.to_string().into_bytes()),
        ("OC-Total-Length", total),
    ];
    match precondition {
        // "If-Match applies to the source, but we are interested in
        // comparing the etag of the destination".
        Precondition::IfMatch(etag) => headers.push((
            "If",
            format!(
                "<{}> ([\"{etag}\"])",
                to_percent_encoding_keep_slash(&destination)
            )
            .into_bytes(),
        )),
        Precondition::IfNoneMatch => headers.push(("Overwrite", b"F".to_vec())),
        Precondition::None => {}
    }
    let opts = JobOptions {
        timeout: move_timeout(timeout, len),
        ..JobOptions::default()
    };
    let reply = jobs::move_(
        account,
        &Target::Absolute(concat_url_path(folder, "/.file")),
        &destination,
        &headers,
        &opts,
    )
    .await;
    if !matches!(reply.http_status, 201 | 204) {
        return Err(error("MOVE", path, &reply));
    }
    let etag = [
        reply.raw_header_str("OC-ETag"),
        reply.raw_header_str("ETag"),
    ]
    .iter()
    .map(|e| unquote(e))
    .find(|e| !e.is_empty());
    log::info!(target: LOG, "Uploaded {path} in {} chunk(s)", number - 1);
    Ok(PutResult {
        etag,
        file_id: parse_file_id(&reply.raw_header_str("OC-FileId")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sizes() -> ChunkSizes {
        ChunkSizes {
            enabled: true,
            initial: 10_000_000,
            min: 5_000_000,
            max: 100_000_000,
            target_duration: Duration::from_secs(60),
        }
    }

    #[test]
    fn only_files_above_the_chunk_size_are_chunked() {
        let s = sizes();
        assert!(!s.applies_to(10_000_000));
        assert!(s.applies_to(10_000_001));
        let off = ChunkSizes {
            enabled: false,
            ..s
        };
        assert!(!off.applies_to(u64::MAX));
    }

    #[test]
    fn chunk_size_follows_the_upload_time() {
        let s = sizes();
        // 10 MB in 30 s: 20 MB would take a minute, the average is 15 MB.
        assert_eq!(
            s.next_size(10_000_000, 10_000_000, Duration::from_millis(29_999)),
            15_000_000
        );
        // Very slow: never below the minimum; very fast: never above the
        // maximum.
        assert_eq!(
            s.next_size(5_000_000, 5_000_000, Duration::from_secs(3600)),
            5_000_000
        );
        assert_eq!(
            s.next_size(10_000_000, 10_000_000, Duration::from_millis(1)),
            100_000_000
        );
        let fixed = ChunkSizes {
            target_duration: Duration::ZERO,
            ..s
        };
        assert_eq!(
            fixed.next_size(10_000_000, 1, Duration::from_secs(1)),
            10_000_000
        );
    }

    #[test]
    fn the_last_move_waits_longer_for_large_files() {
        let base = Duration::from_secs(300);
        assert_eq!(move_timeout(base, 1_000_000), base);
        // 20 GB: 60 min, capped to just under 30 min.
        assert_eq!(
            move_timeout(base, 20_000_000_000),
            Duration::from_millis(30 * 60 * 1000 - 1)
        );
    }
}
