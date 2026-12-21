// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The server side of a mount: the WebDAV requests the filesystem needs,
//! behind a trait so that the core can be tested without a server.
//!
//! Paths are relative to the user's DAV root and start with `/`
//! (`/` itself is the root of the user's files).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use nc_dav::Account;
use nc_dav::jobs::{self, JobOptions, Target};
use nc_dav::reply::Reply;
use nc_dav::transport::{Body, method};

use crate::chunked::ChunkSizes;

/// A file or folder as the server lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteEntry {
    /// The last path segment (empty for the DAV root).
    pub name: String,
    pub is_dir: bool,
    /// Bytes (`getcontentlength` for a file, `oc:size` for a folder).
    pub size: u64,
    pub mtime: SystemTime,
    /// Without the surrounding quotes.
    pub etag: Option<String>,
    pub file_id: Option<u64>,
    /// `oc:permissions` (`W` writable, `C`/`K` create, `D` delete, …).
    pub permissions: String,
    /// `nc:is-encrypted` (end-to-end encrypted folder).
    pub encrypted: bool,
}

/// Why a request failed: the HTTP status (0 when no response came back).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteError {
    pub status: u16,
    pub message: String,
}

impl RemoteError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn from_reply(what: &str, path: &str, reply: &Reply) -> Self {
        Self::new(
            reply.http_status,
            format!("{what} {path}: {}", reply.error_string()),
        )
    }
}

impl std::fmt::Display for RemoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.status == 0 {
            write!(f, "{}", self.message)
        } else {
            write!(f, "{} (HTTP {})", self.message, self.status)
        }
    }
}

impl std::error::Error for RemoteError {}

/// The condition an upload is made under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Precondition {
    /// Replace the version with this etag only (`If-Match`).
    IfMatch(String),
    /// Create only, never replace (`If-None-Match: *`).
    IfNoneMatch,
    None,
}

/// What the server says about an upload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PutResult {
    pub etag: Option<String>,
    pub file_id: Option<u64>,
}

/// The quota of the user, for `statfs`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Quota {
    pub used: u64,
    /// `None` when the quota is unlimited or unknown.
    pub available: Option<u64>,
}

/// A download: the length if the server gave one, the etag of what is
/// sent, and the bytes.
pub struct Download {
    pub len: Option<u64>,
    pub etag: Option<String>,
    pub body: BoxStream<'static, Result<Bytes, RemoteError>>,
}

pub type RemoteResult<T> = Result<T, RemoteError>;

/// The requests of a mount.
pub trait Remote: Send + Sync + 'static {
    /// Depth-1 listing of a folder: the folder itself and its children.
    fn list(&self, path: &str) -> BoxFuture<'_, RemoteResult<(RemoteEntry, Vec<RemoteEntry>)>>;
    /// Depth-0 PROPFIND.
    fn stat(&self, path: &str) -> BoxFuture<'_, RemoteResult<RemoteEntry>>;
    fn get(&self, path: &str) -> BoxFuture<'_, RemoteResult<Download>>;
    /// Uploads the first `len` bytes of `file`, with `mtime` (seconds).
    fn put(
        &self,
        path: &str,
        file: PathBuf,
        len: u64,
        mtime: i64,
        precondition: Precondition,
    ) -> BoxFuture<'_, RemoteResult<PutResult>>;
    fn mkcol(&self, path: &str) -> BoxFuture<'_, RemoteResult<()>>;
    fn delete(&self, path: &str) -> BoxFuture<'_, RemoteResult<()>>;
    /// `overwrite`: replace an existing destination.
    fn move_(&self, from: &str, to: &str, overwrite: bool) -> BoxFuture<'_, RemoteResult<()>>;
    fn set_mtime(&self, path: &str, mtime: i64) -> BoxFuture<'_, RemoteResult<()>>;
    fn quota(&self) -> BoxFuture<'_, RemoteResult<Quota>>;
}

/// [`Remote`] over WebDAV with an [`Account`].
pub struct DavRemote {
    account: Arc<Account>,
    chunk_sizes: ChunkSizes,
}

const LIST_PROPERTIES: &[&str] = &[
    "resourcetype",
    "getlastmodified",
    "getcontentlength",
    "getetag",
    "http://owncloud.org/ns:size",
    "http://owncloud.org/ns:fileid",
    "http://owncloud.org/ns:permissions",
    "http://nextcloud.org/ns:is-encrypted",
];

impl DavRemote {
    pub fn new(account: Arc<Account>) -> Self {
        let chunk_sizes = ChunkSizes::for_account(&account);
        Self {
            account,
            chunk_sizes,
        }
    }

    /// The chunk sizes of uploads (from the capabilities by default).
    pub fn with_chunk_sizes(mut self, chunk_sizes: ChunkSizes) -> Self {
        self.chunk_sizes = chunk_sizes;
        self
    }

    pub fn chunk_sizes(&self) -> &ChunkSizes {
        &self.chunk_sizes
    }

    pub fn account(&self) -> &Arc<Account> {
        &self.account
    }

    fn opts() -> JobOptions {
        JobOptions::default()
    }

    /// The decoded absolute path of `path`, for `Destination`.
    fn absolute(&self, path: &str) -> String {
        Target::Dav(path.to_owned()).path(&self.account)
    }

    async fn propfind_entries(&self, path: &str, depth: &str) -> RemoteResult<Vec<RemoteEntry>> {
        let target = Target::Dav(path.to_owned());
        let expected = target.path(&self.account);
        let props: String = LIST_PROPERTIES
            .iter()
            .map(|p| match p.rsplit_once(':') {
                Some((ns, name)) => format!("<{name} xmlns=\"{ns}\"/>"),
                None => format!("<d:{p}/>"),
            })
            .collect();
        let body = format!(
            "<?xml version=\"1.0\"?><d:propfind xmlns:d=\"DAV:\"><d:prop>{props}</d:prop></d:propfind>"
        );
        let mut headers = http::HeaderMap::new();
        headers.insert("Depth", http::HeaderValue::from_str(depth).expect("depth"));
        headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/xml; charset=utf-8"),
        );
        let reply = jobs::send(
            &self.account,
            method::propfind(),
            &target,
            headers,
            Body::from(body),
            &Self::opts(),
        )
        .await;
        if reply.http_status != 207 {
            return Err(RemoteError::from_reply("PROPFIND", path, &reply));
        }
        let listing = nc_dav::xml::parse_lscol(&reply.body, &expected)
            .map_err(|e| RemoteError::new(0, format!("PROPFIND {path}: {}", e.message)))?;
        let subfolders: std::collections::HashSet<String> = listing
            .subfolders
            .iter()
            .map(|h| h.trim_end_matches('/').to_owned())
            .collect();
        Ok(listing
            .entries
            .iter()
            .map(|e| entry_from_properties(&e.href, subfolders.contains(&e.href), &e.properties))
            .collect())
    }
}

/// Builds a [`RemoteEntry`] from the properties of a PROPFIND response.
pub fn entry_from_properties(
    href: &str,
    is_dir: bool,
    props: &nc_dav::xml::PropertyMap,
) -> RemoteEntry {
    let get = |k: &str| props.get(k).map(|v| v.trim()).unwrap_or("");
    let size_prop = if is_dir { "size" } else { "getcontentlength" };
    let size = get(size_prop)
        .parse::<i64>()
        .ok()
        .or_else(|| get("size").parse::<i64>().ok())
        .unwrap_or(0)
        .max(0) as u64;
    let mtime = httpdate::parse_http_date(get("getlastmodified")).unwrap_or(SystemTime::UNIX_EPOCH);
    let etag = Some(unquote(get("getetag"))).filter(|e| !e.is_empty());
    let file_id = parse_file_id(get("fileid"));
    RemoteEntry {
        name: href.rsplit('/').next().unwrap_or("").to_owned(),
        is_dir,
        size,
        mtime,
        etag,
        file_id,
        permissions: get("permissions").to_owned(),
        encrypted: matches!(get("is-encrypted"), "1" | "true"),
    }
}

/// Strips the quotes of an etag (and a `W/` prefix).
pub fn unquote(etag: &str) -> String {
    let e = etag.trim();
    let e = e.strip_prefix("W/").unwrap_or(e);
    e.trim_matches('"').to_owned()
}

/// The numeric file id of `oc:fileid` (`123`) or of an `OC-FileId` header
/// (`00000123ocinstanceid`): the leading digits.
pub fn parse_file_id(s: &str) -> Option<u64> {
    let digits: String = s.trim().chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn status_ok(reply: &Reply, ok: &[u16]) -> bool {
    ok.contains(&reply.http_status)
}

impl Remote for DavRemote {
    fn list(&self, path: &str) -> BoxFuture<'_, RemoteResult<(RemoteEntry, Vec<RemoteEntry>)>> {
        let path = path.to_owned();
        Box::pin(async move {
            let mut entries = self.propfind_entries(&path, "1").await?;
            if entries.is_empty() {
                return Err(RemoteError::new(
                    0,
                    format!("PROPFIND {path}: empty listing"),
                ));
            }
            let me = entries.remove(0);
            Ok((me, entries))
        })
    }

    fn stat(&self, path: &str) -> BoxFuture<'_, RemoteResult<RemoteEntry>> {
        let path = path.to_owned();
        Box::pin(async move {
            self.propfind_entries(&path, "0")
                .await?
                .into_iter()
                .next()
                .ok_or_else(|| RemoteError::new(404, format!("PROPFIND {path}: no entry")))
        })
    }

    fn get(&self, path: &str) -> BoxFuture<'_, RemoteResult<Download>> {
        let path = path.to_owned();
        Box::pin(async move {
            // No overall timeout for the body: big files take long. The
            // stall timeout of `next_chunk` still applies per chunk.
            let opts = JobOptions {
                timeout: Duration::from_secs(300),
                ..Self::opts()
            };
            let reply = jobs::send_streaming(
                &self.account,
                http::Method::GET,
                &Target::Dav(path.clone()),
                http::HeaderMap::new(),
                Body::empty(),
                &opts,
            )
            .await
            .map_err(|r| RemoteError::from_reply("GET", &path, &r))?;
            if reply.reply.http_status != 200 {
                return Err(RemoteError::from_reply("GET", &path, &reply.reply));
            }
            let len = reply
                .reply
                .raw_header_str("Content-Length")
                .trim()
                .parse::<u64>()
                .ok();
            let etag = Some(unquote(&reply.reply.raw_header_str("ETag"))).filter(|e| !e.is_empty());
            let body = futures_util::stream::unfold(
                (reply.body, opts, path),
                |(mut body, opts, path)| async move {
                    match jobs::next_chunk(&mut body, &opts).await {
                        Ok(Some(b)) => Some((Ok(b), (body, opts, path))),
                        Ok(None) => None,
                        Err(e) => Some((
                            Err(RemoteError::new(0, format!("GET {path}: {e}"))),
                            (body, opts, path),
                        )),
                    }
                },
            );
            Ok(Download {
                len,
                etag,
                body: Box::pin(body),
            })
        })
    }

    fn put(
        &self,
        path: &str,
        file: PathBuf,
        len: u64,
        mtime: i64,
        precondition: Precondition,
    ) -> BoxFuture<'_, RemoteResult<PutResult>> {
        let path = path.to_owned();
        Box::pin(async move {
            use tokio::io::AsyncReadExt as _;
            if self.chunk_sizes.applies_to(len) {
                return crate::chunked::upload(
                    &self.account,
                    &self.chunk_sizes,
                    &path,
                    &file,
                    len,
                    mtime,
                    &precondition,
                    Duration::from_secs(300),
                )
                .await;
            }
            let f = tokio::fs::File::open(&file)
                .await
                .map_err(|e| RemoteError::new(0, format!("PUT {path}: {e}")))?;
            let stream = tokio_util::io::ReaderStream::new(f.take(len));
            let mut headers: Vec<(&str, Vec<u8>)> =
                vec![("X-OC-Mtime", mtime.to_string().into_bytes())];
            match &precondition {
                Precondition::IfMatch(etag) => {
                    headers.push(("If-Match", format!("\"{etag}\"").into_bytes()));
                }
                Precondition::IfNoneMatch => headers.push(("If-None-Match", b"*".to_vec())),
                Precondition::None => {}
            }
            let opts = JobOptions {
                timeout: Duration::from_secs(300),
                ..Self::opts()
            };
            let reply = jobs::put(
                &self.account,
                &Target::Dav(path.clone()),
                &headers,
                Body::from_stream(stream, Some(len)),
                &opts,
            )
            .await;
            if !status_ok(&reply, &[200, 201, 204]) {
                return Err(RemoteError::from_reply("PUT", &path, &reply));
            }
            let etag = [
                reply.raw_header_str("OC-ETag"),
                reply.raw_header_str("ETag"),
            ]
            .iter()
            .map(|e| unquote(e))
            .find(|e| !e.is_empty());
            Ok(PutResult {
                etag,
                file_id: parse_file_id(&reply.raw_header_str("OC-FileId")),
            })
        })
    }

    fn mkcol(&self, path: &str) -> BoxFuture<'_, RemoteResult<()>> {
        let path = path.to_owned();
        Box::pin(async move {
            let reply = jobs::mkcol(
                &self.account,
                &Target::Dav(path.clone()),
                &[],
                &Self::opts(),
            )
            .await;
            if status_ok(&reply, &[201]) {
                Ok(())
            } else {
                Err(RemoteError::from_reply("MKCOL", &path, &reply))
            }
        })
    }

    fn delete(&self, path: &str) -> BoxFuture<'_, RemoteResult<()>> {
        let path = path.to_owned();
        Box::pin(async move {
            let reply = jobs::delete(
                &self.account,
                &Target::Dav(path.clone()),
                &[],
                false,
                &Self::opts(),
            )
            .await;
            if status_ok(&reply, &[200, 204]) {
                Ok(())
            } else {
                Err(RemoteError::from_reply("DELETE", &path, &reply))
            }
        })
    }

    fn move_(&self, from: &str, to: &str, overwrite: bool) -> BoxFuture<'_, RemoteResult<()>> {
        let from = from.to_owned();
        let destination = self.absolute(to);
        Box::pin(async move {
            let overwrite: &[u8] = if overwrite { b"T" } else { b"F" };
            let reply = jobs::move_(
                &self.account,
                &Target::Dav(from.clone()),
                &destination,
                &[("Overwrite", overwrite.to_vec())],
                &Self::opts(),
            )
            .await;
            if status_ok(&reply, &[201, 204]) {
                Ok(())
            } else {
                Err(RemoteError::from_reply("MOVE", &from, &reply))
            }
        })
    }

    fn set_mtime(&self, path: &str, mtime: i64) -> BoxFuture<'_, RemoteResult<()>> {
        let path = path.to_owned();
        Box::pin(async move {
            let body = format!(
                "<?xml version=\"1.0\"?><d:propertyupdate xmlns:d=\"DAV:\"><d:set><d:prop><d:lastmodified>{mtime}</d:lastmodified></d:prop></d:set></d:propertyupdate>"
            );
            let mut headers = http::HeaderMap::new();
            headers.insert(
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static("application/xml; charset=utf-8"),
            );
            let reply = jobs::send(
                &self.account,
                method::proppatch(),
                &Target::Dav(path.clone()),
                headers,
                Body::from(body),
                &Self::opts(),
            )
            .await;
            if status_ok(&reply, &[207, 200]) {
                Ok(())
            } else {
                Err(RemoteError::from_reply("PROPPATCH", &path, &reply))
            }
        })
    }

    fn quota(&self) -> BoxFuture<'_, RemoteResult<Quota>> {
        Box::pin(async move {
            let target = Target::Dav("/".to_owned());
            let body = "<?xml version=\"1.0\"?><d:propfind xmlns:d=\"DAV:\"><d:prop><d:quota-available-bytes/><d:quota-used-bytes/></d:prop></d:propfind>";
            let mut headers = http::HeaderMap::new();
            headers.insert("Depth", http::HeaderValue::from_static("0"));
            let reply = jobs::send(
                &self.account,
                method::propfind(),
                &target,
                headers,
                Body::from(body),
                &Self::opts(),
            )
            .await;
            if reply.http_status != 207 {
                return Err(RemoteError::from_reply("PROPFIND", "/", &reply));
            }
            let expected = target.path(&self.account);
            let listing = nc_dav::xml::parse_lscol(&reply.body, &expected)
                .map_err(|e| RemoteError::new(0, e.message))?;
            let props = listing.entries.first().map(|e| &e.properties);
            let num = |k: &str| {
                props
                    .and_then(|p| p.get(k))
                    .and_then(|v| v.trim().parse::<i64>().ok())
            };
            Ok(Quota {
                used: num("quota-used-bytes").unwrap_or(0).max(0) as u64,
                available: num("quota-available-bytes")
                    .filter(|v| *v >= 0)
                    .map(|v| v as u64),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_ids_and_etags() {
        assert_eq!(parse_file_id("123"), Some(123));
        assert_eq!(parse_file_id("00000123ocabcdef"), Some(123));
        assert_eq!(parse_file_id(""), None);
        assert_eq!(unquote("\"abc\""), "abc");
        assert_eq!(unquote("W/\"abc\""), "abc");
    }

    #[test]
    fn entry_from_a_listing() {
        let mut p = nc_dav::xml::PropertyMap::new();
        p.insert("getcontentlength".into(), "42".into());
        p.insert("getetag".into(), "\"e1\"".into());
        p.insert("fileid".into(), "7".into());
        p.insert("permissions".into(), "RGDNVW".into());
        p.insert(
            "getlastmodified".into(),
            "Sun, 06 Nov 1994 08:49:37 GMT".into(),
        );
        let e = entry_from_properties("/remote.php/dav/files/u/a b.txt", false, &p);
        assert_eq!(e.name, "a b.txt");
        assert_eq!(e.size, 42);
        assert_eq!(e.etag.as_deref(), Some("e1"));
        assert_eq!(e.file_id, Some(7));
        assert_eq!(
            e.mtime,
            SystemTime::UNIX_EPOCH + Duration::from_secs(784_111_777)
        );
        assert!(!e.encrypted);
    }
}
