// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The platform-neutral filesystem of a mount.
//!
//! Every backend (FUSE on Linux and macOS, WinFsp on Windows) turns its
//! requests into calls of [`MountFs`], which answers from the inode table
//! and the content cache, and talks to the server through [`Remote`].
//!
//! * Metadata: one Depth-1 PROPFIND per folder, reused for the listing
//!   TTL or until a push notification says files changed.
//! * Reads: a file is downloaded into the content cache the first time it
//!   is read; reads are answered as soon as their bytes have arrived.
//! * Writes: the first write (or truncation) of an open file makes a
//!   working copy of it; the copy is uploaded when the file is flushed
//!   (closed) or synced, with `If-Match` on the etag it started from. When
//!   the server has another version by then, the edit is uploaded as a
//!   conflict copy next to the file instead: the server's version is never
//!   overwritten. The copy's name is not the one of the sync's own conflict
//!   copies, which the sync clients skip, so that it reaches them too.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Seek as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use futures_util::StreamExt as _;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::cache::{self, ContentCache};
use crate::inode::{InodeTable, Kind, Node, ROOT};
use crate::pending::{self, PendingEdit};
use crate::remote::{Precondition, Quota, Remote, RemoteEntry, RemoteError};

const LOG: &str = "nc_mount::fs";

/// How long a backend may cache attributes and names.
pub const KERNEL_TTL: Duration = Duration::from_secs(1);
const QUOTA_TTL: Duration = Duration::from_secs(60);
const WORK_LOCK: &str = ".lock";
const RETRY_INTERVAL: Duration = Duration::from_secs(30);
/// How long an empty file waits for its content before it is uploaded
/// ([`MountOptions::macos`]).
const EMPTY_DELAY: Duration = Duration::from_secs(1);
const MAX_NAME_LEN: usize = 255;

/// What a mount shows and how.
#[derive(Clone, Debug)]
pub struct MountOptions {
    /// The remote folder shown at the mount point (`/` for all files).
    pub remote_root: String,
    pub read_only: bool,
    /// Holds `content/` (the cache) and `work/` (files being written).
    pub cache_dir: PathBuf,
    /// Bytes of `content/` kept (files in use are kept beyond it).
    pub cache_size: u64,
    /// How long a folder listing is reused without push notifications.
    pub dir_cache_ttl: Duration,
    /// What the NFS client of macOS needs (on by default there):
    ///
    /// * `.DS_Store` and `._*`, which Finder and copies create everywhere
    ///   (extended attributes go to `._*` files), stay on this computer
    ///   until the unmount: the sync client does not upload them either
    ///   (`sync-exclude.lst`);
    /// * a file is created or emptied, closed, then opened again to be
    ///   written: its empty version is uploaded only if nothing follows;
    /// * what a program writes arrives when it closes the file: the edit
    ///   started from the version it opened, not from the one the server
    ///   has by then;
    /// * a file deleted on the server is found gone by its inode, which
    ///   macOS asks about rather than looking its name up again;
    /// * accented names are found in both Unicode forms, and created in the
    ///   composed one (NFC), as the sync client does.
    pub macos: bool,
}

impl MountOptions {
    pub fn new(cache_dir: PathBuf) -> Self {
        Self {
            remote_root: "/".to_owned(),
            read_only: false,
            cache_dir,
            cache_size: 5 << 30,
            dir_cache_ttl: Duration::from_secs(10),
            macos: cfg!(target_os = "macos"),
        }
    }
}

/// A filesystem error, mapped to an errno or an NTSTATUS by the backends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsError {
    NotFound,
    Exists,
    NotEmpty,
    IsDir,
    NotDir,
    Access,
    ReadOnly,
    NoSpace,
    NameTooLong,
    Invalid,
    BadHandle,
    Io,
}

impl From<&RemoteError> for FsError {
    fn from(e: &RemoteError) -> Self {
        match e.status {
            404 | 409 => Self::NotFound,
            401 | 403 | 423 => Self::Access,
            405 | 412 => Self::Exists,
            400 | 415 => Self::Invalid,
            413 | 507 => Self::NoSpace,
            _ => Self::Io,
        }
    }
}

impl From<RemoteError> for FsError {
    fn from(e: RemoteError) -> Self {
        log::warn!(target: LOG, "{e}");
        Self::from(&e)
    }
}

impl From<std::io::Error> for FsError {
    fn from(e: std::io::Error) -> Self {
        log::warn!(target: LOG, "{e}");
        match e.kind() {
            std::io::ErrorKind::NotFound => Self::NotFound,
            std::io::ErrorKind::StorageFull => Self::NoSpace,
            _ => Self::Io,
        }
    }
}

pub type FsResult<T> = Result<T, FsError>;

/// The attributes a backend reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attr {
    pub ino: u64,
    pub kind: Kind,
    pub size: u64,
    pub mtime: SystemTime,
    /// When anything of it last changed, as far as the mount knows (the
    /// NFS client keeps what it cached until then).
    pub ctime: SystemTime,
    /// Permission bits (`0o644`, `0o555`, …).
    pub perm: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub ino: u64,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FsStats {
    pub used: u64,
    pub available: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Progress {
    received: u64,
    done: bool,
    failed: bool,
}

/// The local data of an open file: a cache entry (being downloaded or
/// complete) for reading, or a working copy once it is written.
struct OpenFile {
    file: Arc<std::fs::File>,
    data_path: PathBuf,
    progress: watch::Receiver<Progress>,
    /// The cache entry read (pinned while open).
    cache_key: Option<String>,
    /// A working copy, uploaded when dirty.
    working: bool,
    dirty: AtomicBool,
    /// Open handles on this data.
    handles: AtomicU64,
    upload_lock: tokio::sync::Mutex<()>,
    /// The server version the working copy started from.
    base_etag: Mutex<Option<String>>,
    /// Where uploads go: the file's inode, or its conflict copy's.
    target: AtomicU64,
    mtime: Mutex<Option<SystemTime>>,
    cancel: CancellationToken,
}

impl OpenFile {
    fn done(&self) -> bool {
        self.progress.borrow().done
    }
}

struct Handle {
    ino: u64,
    writable: bool,
    state: Option<Arc<OpenFile>>,
    /// The server version when it was opened, or since uploaded from here.
    opened: Option<String>,
}

pub struct MountFs {
    remote: Arc<dyn Remote>,
    opts: MountOptions,
    remote_root: String,
    table: Mutex<InodeTable>,
    cache: ContentCache,
    work_dir: PathBuf,
    /// The current data of each open (or not yet uploaded) file.
    open: Mutex<HashMap<u64, Arc<OpenFile>>>,
    handles: Mutex<HashMap<u64, Handle>>,
    next_fh: AtomicU64,
    next_work: AtomicU64,
    quota: Mutex<Option<(Instant, Quota)>>,
    /// Edits an earlier mount could not upload, found at start
    /// ([`MountFs::resend_pending`]).
    left_over: Mutex<Vec<PathBuf>>,
    /// Told of each change on the server ([`MountFs::server_changed`]).
    changed: tokio::sync::Notify,
    /// The lock on `work/` (released when the mount ends).
    _work_lock: std::fs::File,
}

/// What [`MountFs::resend_pending`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResendReport {
    /// Uploaded to the file they were made on.
    pub uploaded: Vec<String>,
    /// The file changed on the server meanwhile: saved as these conflict
    /// copies.
    pub conflicts: Vec<String>,
    /// Still failing: kept for the next mount.
    pub kept: Vec<String>,
}

/// The working copies an earlier mount left in `work/` with something to
/// upload. Copies already uploaded are removed; copies without a record
/// (from a mount before records existed) are kept and reported.
fn scan_work_dir(work_dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(work_dir) else {
        return Vec::new();
    };
    let paths: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    let mut left = Vec::new();
    let mut unknown = 0usize;
    for p in &paths {
        if p.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        {
            continue;
        }
        if pending::is_record(p) {
            // A record without its copy.
            let data = p.with_extension("");
            if !data.exists() {
                let _ = std::fs::remove_file(p);
            }
            continue;
        }
        if p.extension().is_some_and(|e| e == "tmp") {
            let _ = std::fs::remove_file(p);
            continue;
        }
        match pending::read(p) {
            Some(edit) if edit.pending => left.push(p.clone()),
            Some(_) => {
                // Its content is on the server already.
                pending::remove(p);
                let _ = std::fs::remove_file(p);
            }
            None => unknown += 1,
        }
    }
    if !left.is_empty() {
        log::info!(
            target: LOG,
            "{} edit(s) an earlier mount could not upload will be uploaded now",
            left.len()
        );
    }
    if unknown > 0 {
        log::warn!(
            target: LOG,
            "{unknown} file(s) an earlier mount could not upload are kept in {}",
            work_dir.display()
        );
    }
    left
}

fn normalize_root(root: &str) -> String {
    let trimmed = root.trim_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        format!("/{trimmed}")
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

fn unix_secs(t: SystemTime) -> i64 {
    match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

fn check_name(name: &str) -> FsResult<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') {
        return Err(FsError::Invalid);
    }
    if name.len() > MAX_NAME_LEN {
        return Err(FsError::NameTooLong);
    }
    Ok(())
}

#[cfg(unix)]
fn read_at(f: &std::fs::File, buf: &mut [u8], off: u64) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(f, buf, off)
}

#[cfg(windows)]
fn read_at(f: &std::fs::File, buf: &mut [u8], off: u64) -> std::io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(f, buf, off)
}

#[cfg(unix)]
fn write_at(f: &std::fs::File, buf: &[u8], off: u64) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::write_at(f, buf, off)
}

#[cfg(windows)]
fn write_at(f: &std::fs::File, buf: &[u8], off: u64) -> std::io::Result<usize> {
    std::os::windows::fs::FileExt::seek_write(f, buf, off)
}

fn write_all_at(f: &std::fs::File, mut buf: &[u8], mut off: u64) -> std::io::Result<()> {
    while !buf.is_empty() {
        let n = write_at(f, buf, off)?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}

fn rw_file(path: &Path, truncate: bool) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(truncate)
        .open(path)
}

/// See [`MountFs::listing_marks`]; `None` for what the server does not have.
fn mark(n: &Node) -> Option<u64> {
    use std::hash::{Hash as _, Hasher as _};
    if n.local_only {
        return None;
    }
    if n.kind == Kind::Dir {
        return Some(0); // its etag moves with all that is below it
    }
    let mut h = std::hash::DefaultHasher::new();
    (&n.etag, n.size).hash(&mut h);
    Some(h.finish())
}

/// The files macOS creates on its own: Finder's view of a folder and
/// AppleDouble files (extended attributes).
fn is_macos_metadata(name: &str) -> bool {
    name == ".DS_Store" || name.starts_with("._")
}

impl MountFs {
    /// Reads the remote root and opens the cache. Fails when the remote
    /// folder does not exist or is not a folder.
    pub async fn new(remote: Arc<dyn Remote>, opts: MountOptions) -> Result<Arc<Self>, String> {
        let remote_root = normalize_root(&opts.remote_root);
        let root = remote
            .stat(&remote_root)
            .await
            .map_err(|e| format!("Cannot open {remote_root}: {e}"))?;
        if !root.is_dir {
            return Err(format!("{remote_root} is not a folder"));
        }
        let cache = ContentCache::open(&opts.cache_dir.join("content"), opts.cache_size)
            .map_err(|e| format!("Cannot open the cache in {}: {e}", opts.cache_dir.display()))?;
        let work_dir = opts.cache_dir.join("work");
        std::fs::create_dir_all(&work_dir)
            .map_err(|e| format!("Cannot create {}: {e}", work_dir.display()))?;
        // Held while mounted: another mount of the same cache folder leaves
        // this one's working copies alone.
        let work_lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(work_dir.join(WORK_LOCK))
            .map_err(|e| format!("Cannot create {}: {e}", work_dir.display()))?;
        let left_over = match work_lock.try_lock() {
            Ok(()) => scan_work_dir(&work_dir),
            Err(e) => {
                log::warn!(
                    target: LOG,
                    "Another mount uses the cache folder {} ({e}): its edits are left to it",
                    opts.cache_dir.display()
                );
                Vec::new()
            }
        };
        Ok(Arc::new(Self {
            remote,
            remote_root,
            table: Mutex::new(InodeTable::new(&root)),
            cache,
            work_dir,
            open: Mutex::new(HashMap::new()),
            handles: Mutex::new(HashMap::new()),
            next_fh: AtomicU64::new(1),
            next_work: AtomicU64::new(1),
            quota: Mutex::new(None),
            left_over: Mutex::new(left_over),
            changed: tokio::sync::Notify::new(),
            _work_lock: work_lock,
            opts,
        }))
    }

    pub fn options(&self) -> &MountOptions {
        &self.opts
    }

    fn table(&self) -> std::sync::MutexGuard<'_, InodeTable> {
        self.table.lock().expect("inode table")
    }

    fn remote_path(&self, rel: &str) -> String {
        if rel.is_empty() {
            self.remote_root.clone()
        } else {
            join(&self.remote_root, rel)
        }
    }

    fn path_of(&self, ino: u64) -> FsResult<String> {
        let rel = self.table().rel_path(ino).ok_or(FsError::NotFound)?;
        Ok(self.remote_path(&rel))
    }

    fn current_state(&self, ino: u64) -> Option<Arc<OpenFile>> {
        self.open.lock().expect("open files").get(&ino).cloned()
    }

    fn perm(&self, node: &Node) -> u16 {
        let writable = !self.opts.read_only && node.writable();
        match (node.kind, writable) {
            (Kind::Dir, true) => 0o755,
            (Kind::Dir, false) => 0o555,
            (Kind::File, true) => 0o644,
            (Kind::File, false) => 0o444,
        }
    }

    fn attr_of(&self, node: &Node) -> Attr {
        let mut attr = Attr {
            ino: node.ino,
            kind: node.kind,
            size: node.size,
            mtime: node.mtime,
            ctime: node.ctime,
            perm: self.perm(node),
        };
        if let Some(state) = self.current_state(node.ino)
            && state.working
        {
            if let Ok(m) = state.file.metadata() {
                attr.size = m.len();
            }
            if let Some(t) = *state.mtime.lock().expect("mtime") {
                attr.mtime = t;
                attr.ctime = attr.ctime.max(t);
            }
        }
        attr
    }

    fn attr(&self, ino: u64) -> FsResult<Attr> {
        let node = self.table().get(ino).cloned().ok_or(FsError::NotFound)?;
        Ok(self.attr_of(&node))
    }

    /// Inodes whose local data must survive a listing that does not show
    /// them (created on the mount, not uploaded yet).
    fn pending_inodes(&self) -> HashSet<u64> {
        self.open
            .lock()
            .expect("open files")
            .iter()
            .filter(|(_, s)| s.working)
            .map(|(ino, _)| *ino)
            .collect()
    }

    /// Lists `dir` on the server unless its listing is fresh.
    async fn ensure_listing(&self, dir: u64) -> FsResult<()> {
        let ttl = self.opts.dir_cache_ttl;
        let (path, encrypted) = {
            let t = self.table();
            if t.listing_fresh(dir, ttl) {
                return Ok(());
            }
            let node = t.get(dir).ok_or(FsError::NotFound)?;
            if node.kind != Kind::Dir {
                return Err(FsError::NotDir);
            }
            let rel = t.rel_path(dir).ok_or(FsError::NotFound)?;
            (self.remote_path(&rel), node.encrypted)
        };
        if encrypted {
            // End-to-end encrypted folders are shown empty (not readable
            // without the keys; see the mount plan, D8).
            let mut t = self.table();
            let me = t.get(dir).cloned().ok_or(FsError::NotFound)?;
            let entry = RemoteEntry {
                name: me.name.clone(),
                is_dir: true,
                size: me.size,
                mtime: me.mtime,
                etag: me.etag.clone(),
                file_id: me.file_id,
                permissions: me.permissions.clone(),
                encrypted: true,
            };
            t.apply_listing(dir, &entry, &[], |_| false);
            return Ok(());
        }
        let result = self.remote.list(&path).await;
        let pending = self.pending_inodes();
        let mut t = self.table();
        match result {
            Ok((me, children)) => {
                if !me.is_dir {
                    return Err(FsError::NotDir);
                }
                t.apply_listing(dir, &me, &children, |n| {
                    n.local_only || pending.contains(&n.ino)
                });
                Ok(())
            }
            Err(e) if e.status == 404 && dir != ROOT => {
                t.detach(dir);
                Err(FsError::NotFound)
            }
            Err(e) => Err(e.into()),
        }
    }

    // ---------------------------------------------------------------- reads

    pub async fn lookup(&self, parent: u64, name: &str) -> FsResult<Attr> {
        if name.len() > MAX_NAME_LEN {
            return Err(FsError::NameTooLong);
        }
        self.ensure_listing(parent).await?;
        let name = &*self.listed_name(parent, name);
        let mut t = self.table();
        let ino = t.child(parent, name).ok_or(FsError::NotFound)?;
        t.add_lookup(ino);
        let node = t.get(ino).cloned().ok_or(FsError::NotFound)?;
        drop(t);
        Ok(self.attr_of(&node))
    }

    pub fn forget(&self, ino: u64, n: u64) {
        self.table().forget(ino, n);
    }

    pub async fn getattr(&self, ino: u64) -> FsResult<Attr> {
        let (stale, parent) = {
            let t = self.table();
            let n = t.get(ino).ok_or(FsError::NotFound)?;
            (
                !n.local_only && !t.attr_fresh(ino, self.opts.dir_cache_ttl),
                n.parent,
            )
        };
        let working = self.current_state(ino).is_some_and(|s| s.working);
        if stale && !working {
            if ino == ROOT {
                if let Ok(e) = self.remote.stat(&self.remote_root).await
                    && let Some(n) = self.table().get_mut(ROOT)
                {
                    n.mtime = e.mtime;
                    n.etag = e.etag;
                    n.size = e.size;
                    n.fetched = Instant::now();
                    n.changed();
                }
            } else if parent != 0 {
                // Refreshes the attributes of all siblings at once.
                let _ = self.ensure_listing(parent).await;
            }
        }
        if self.opts.macos && ino != ROOT && !self.in_use(ino) {
            // Not one deleted through the mount, which programs may still
            // have open.
            let gone = self
                .table()
                .get(ino)
                .is_none_or(|n| n.parent == 0 && !n.deleted_here);
            if gone {
                return Err(FsError::NotFound);
            }
        }
        self.attr(ino)
    }

    /// A handle is open on `ino`, or its data is not uploaded yet.
    fn in_use(&self, ino: u64) -> bool {
        self.current_state(ino).is_some()
            || self
                .handles
                .lock()
                .expect("handles")
                .values()
                .any(|h| h.ino == ino)
    }

    /// A file macOS made for itself, kept on this computer.
    fn stays_local(&self, node: &Node) -> bool {
        self.opts.macos && node.local_only && is_macos_metadata(&node.name)
    }

    /// Drops the data of a file kept on this computer, once deleted or
    /// replaced.
    fn drop_local_data(self: &Arc<Self>, ino: u64) {
        if let Some(s) = self.current_state(ino)
            && s.working
            && !s.dirty.load(Ordering::SeqCst)
        {
            self.release_if_unused(ino, &s);
        }
    }

    pub async fn readdir(&self, ino: u64) -> FsResult<Vec<DirEntry>> {
        self.ensure_listing(ino).await?;
        let t = self.table();
        let node = t.get(ino).ok_or(FsError::NotFound)?;
        let listing = node.listing.as_ref().ok_or(FsError::Io)?;
        Ok(listing
            .children
            .iter()
            .filter_map(|(name, child)| {
                t.get(*child).map(|c| DirEntry {
                    name: name.clone(),
                    ino: *child,
                    kind: c.kind,
                })
            })
            .collect())
    }

    pub async fn statfs(&self) -> FsStats {
        if let Some((at, q)) = *self.quota.lock().expect("quota")
            && at.elapsed() < QUOTA_TTL
        {
            return FsStats {
                used: q.used,
                available: q.available,
            };
        }
        match self.remote.quota().await {
            Ok(q) => {
                *self.quota.lock().expect("quota") = Some((Instant::now(), q));
                FsStats {
                    used: q.used,
                    available: q.available,
                }
            }
            Err(e) => {
                log::warn!(target: LOG, "Cannot read the quota: {e}");
                FsStats::default()
            }
        }
    }

    // ---------------------------------------------------------- open files

    fn new_handle(&self, ino: u64, writable: bool, state: Option<Arc<OpenFile>>) -> u64 {
        if let Some(s) = &state {
            s.handles.fetch_add(1, Ordering::SeqCst);
        }
        let opened = self.table().get(ino).and_then(|n| n.etag.clone());
        let fh = self.next_fh.fetch_add(1, Ordering::SeqCst);
        self.handles.lock().expect("handles").insert(
            fh,
            Handle {
                ino,
                writable,
                state,
                opened,
            },
        );
        fh
    }

    fn handle(&self, fh: u64) -> FsResult<(u64, bool, Option<Arc<OpenFile>>)> {
        let h = self.handles.lock().expect("handles");
        let h = h.get(&fh).ok_or(FsError::BadHandle)?;
        Ok((h.ino, h.writable, h.state.clone()))
    }

    /// Points handle `fh` at `state`, releasing what it pointed at.
    fn set_handle_state(self: &Arc<Self>, fh: u64, state: &Arc<OpenFile>) {
        let old = {
            let mut handles = self.handles.lock().expect("handles");
            let Some(h) = handles.get_mut(&fh) else {
                return;
            };
            if h.state.as_ref().is_some_and(|s| Arc::ptr_eq(s, state)) {
                return;
            }
            state.handles.fetch_add(1, Ordering::SeqCst);
            h.state.replace(state.clone())
        };
        if let Some(old) = old {
            let ino = old.target.load(Ordering::SeqCst);
            self.drop_handle_ref(ino, old);
        }
    }

    pub async fn open(self: &Arc<Self>, ino: u64, write: bool, truncate: bool) -> FsResult<u64> {
        let node = self.table().get(ino).cloned().ok_or(FsError::NotFound)?;
        if node.kind == Kind::Dir {
            return Err(FsError::IsDir);
        }
        if write || truncate {
            if self.opts.read_only {
                return Err(FsError::ReadOnly);
            }
            if !node.writable() {
                return Err(FsError::Access);
            }
        }
        if truncate {
            let state = self.working_state(ino, true).await?;
            return Ok(self.new_handle(ino, true, Some(state)));
        }
        // The data is attached on first use: opening a file to change its
        // time only (touch) downloads nothing.
        let state = self.current_state(ino);
        Ok(self.new_handle(ino, write, state))
    }

    /// The data to read `ino` from: what is open already, or a download.
    async fn read_state(self: &Arc<Self>, ino: u64) -> FsResult<Arc<OpenFile>> {
        if let Some(s) = self.current_state(ino) {
            return Ok(s);
        }
        let (stale, local_only) = {
            let t = self.table();
            let n = t.get(ino).ok_or(FsError::NotFound)?;
            (n.fetched.elapsed() >= self.opts.dir_cache_ttl, n.local_only)
        };
        if local_only {
            return self.working_state(ino, false).await;
        }
        let path = self.path_of(ino)?;
        if stale {
            let e = self.remote.stat(&path).await?;
            if let Some(n) = self.table().get_mut(ino) {
                n.size = e.size;
                n.mtime = e.mtime;
                n.etag = e.etag;
                n.file_id = e.file_id.or(n.file_id);
                n.permissions = e.permissions;
                n.fetched = Instant::now();
                n.changed();
            }
        }
        let (file_id, etag) = {
            let t = self.table();
            let n = t.get(ino).ok_or(FsError::NotFound)?;
            (n.file_id, n.etag.clone())
        };
        let key = file_id.zip(etag).map(|(id, e)| cache::key(id, &e));
        let state = if let Some(path) = key.as_deref().and_then(|k| self.cache.lookup(k)) {
            let key = key.expect("key");
            self.cache.pin(&key);
            let file = std::fs::File::open(&path)?;
            let (_tx, rx) = watch::channel(Progress {
                received: file.metadata()?.len(),
                done: true,
                failed: false,
            });
            OpenFile {
                file: Arc::new(file),
                data_path: path,
                progress: rx,
                cache_key: Some(key),
                working: false,
                dirty: AtomicBool::new(false),
                handles: AtomicU64::new(0),
                upload_lock: tokio::sync::Mutex::new(()),
                base_etag: Mutex::new(None),
                target: AtomicU64::new(ino),
                mtime: Mutex::new(None),
                cancel: CancellationToken::new(),
            }
        } else {
            let part = match &key {
                // Its own name: a cancelled download of the same version
                // still deletes its file when a new one starts.
                Some(k) => self.cache.part_path(&format!(
                    "{k}.{}",
                    self.next_work.fetch_add(1, Ordering::SeqCst)
                )),
                None => self.work_path(ino),
            };
            let file = Arc::new(rw_file(&part, true)?);
            let (tx, rx) = watch::channel(Progress::default());
            let cancel = CancellationToken::new();
            if let Some(k) = &key {
                self.cache.pin(k);
            }
            let this = self.clone();
            let task_file = file.clone();
            let task_key = key.clone();
            let task_part = part.clone();
            let task_cancel = cancel.clone();
            tokio::spawn(async move {
                this.download(ino, path, task_file, tx, task_key, task_part, task_cancel)
                    .await;
            });
            OpenFile {
                file,
                data_path: part,
                progress: rx,
                cache_key: key,
                working: false,
                dirty: AtomicBool::new(false),
                handles: AtomicU64::new(0),
                upload_lock: tokio::sync::Mutex::new(()),
                base_etag: Mutex::new(None),
                target: AtomicU64::new(ino),
                mtime: Mutex::new(None),
                cancel,
            }
        };
        let state = Arc::new(state);
        let mut open = self.open.lock().expect("open files");
        // Another open may have raced us: use its data.
        if let Some(existing) = open.get(&ino) {
            state.cancel.cancel();
            if let Some(k) = &state.cache_key {
                self.cache.unpin(k);
            }
            return Ok(existing.clone());
        }
        open.insert(ino, state.clone());
        Ok(state)
    }

    fn work_path(&self, ino: u64) -> PathBuf {
        let n = self.next_work.fetch_add(1, Ordering::SeqCst);
        self.work_dir
            .join(format!("{}-{ino:x}-{n}", std::process::id()))
    }

    #[allow(clippy::too_many_arguments)]
    async fn download(
        self: Arc<Self>,
        ino: u64,
        path: String,
        file: Arc<std::fs::File>,
        tx: watch::Sender<Progress>,
        key: Option<String>,
        part: PathBuf,
        cancel: CancellationToken,
    ) {
        let result: Result<(u64, Option<String>), String> = async {
            let mut d = self.remote.get(&path).await.map_err(|e| e.to_string())?;
            let mut received = 0u64;
            loop {
                let chunk = tokio::select! {
                    () = cancel.cancelled() => return Err("cancelled".to_owned()),
                    c = d.body.next() => c,
                };
                let Some(chunk) = chunk else {
                    break;
                };
                let chunk = chunk.map_err(|e| e.to_string())?;
                write_all_at(&file, &chunk, received).map_err(|e| e.to_string())?;
                received += chunk.len() as u64;
                tx.send_modify(|p| p.received = received);
            }
            if let Some(len) = d.len
                && len != received
            {
                return Err(format!("GET {path}: got {received} of {len} bytes"));
            }
            Ok((received, d.etag))
        }
        .await;
        match result {
            Ok((size, etag)) => {
                // The server may have sent a newer version than the one
                // listed: keep what was received under its own etag.
                let mut final_key = key.clone();
                if let Some(n) = self.table().get_mut(ino) {
                    if n.size != size {
                        n.size = size;
                        n.changed();
                    }
                    if let (Some(e), Some(id)) = (etag, n.file_id)
                        && n.etag.as_deref() != Some(e.as_str())
                    {
                        final_key = Some(cache::key(id, &e));
                        n.etag = Some(e);
                        n.changed();
                    }
                }
                if let (Some(_), Some(fk)) = (&key, &final_key) {
                    // The reader keeps `k` pinned until it closes; the entry
                    // is used through the open file descriptor anyway.
                    match std::fs::rename(&part, self.cache.path(fk)) {
                        Ok(()) => self.cache.insert(fk, size),
                        Err(e) => log::warn!(target: LOG, "Cannot keep {path} in the cache: {e}"),
                    }
                }
                tx.send_modify(|p| {
                    p.received = size;
                    p.done = true;
                });
            }
            Err(e) => {
                if e != "cancelled" {
                    log::warn!(target: LOG, "Download of {path} failed: {e}");
                }
                let _ = std::fs::remove_file(&part);
                tx.send_modify(|p| p.failed = true);
            }
        }
    }

    /// Waits until `[offset, offset + size)` has arrived (or the file is
    /// complete).
    async fn wait_for(state: &OpenFile, offset: u64, size: u64) -> FsResult<()> {
        let mut rx = state.progress.clone();
        loop {
            let p = *rx.borrow_and_update();
            if p.failed {
                return Err(FsError::Io);
            }
            if p.done || p.received >= offset.saturating_add(size) {
                return Ok(());
            }
            if rx.changed().await.is_err() {
                let p = *rx.borrow();
                return if p.done { Ok(()) } else { Err(FsError::Io) };
            }
        }
    }

    pub async fn read(self: &Arc<Self>, fh: u64, offset: u64, size: u32) -> FsResult<Vec<u8>> {
        let (ino, _, state) = self.handle(fh)?;
        let state = match state {
            Some(s) => s,
            None => {
                let s = self.read_state(ino).await?;
                self.set_handle_state(fh, &s);
                s
            }
        };
        Self::wait_for(&state, offset, u64::from(size)).await?;
        let mut buf = vec![0u8; size as usize];
        let mut filled = 0;
        while filled < buf.len() {
            let n = read_at(&state.file, &mut buf[filled..], offset + filled as u64)?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        buf.truncate(filled);
        Ok(buf)
    }

    // -------------------------------------------------------------- writes

    /// The working copy of `ino`, made from its content (or empty with
    /// `truncate`).
    async fn working_state(self: &Arc<Self>, ino: u64, truncate: bool) -> FsResult<Arc<OpenFile>> {
        self.working_state_from(ino, truncate, None).await
    }

    /// [`Self::working_state`] of the version `opened`, when the program
    /// that writes had that one before it. Its content is still in the cache
    /// unless little of the file was read; the upload conflicts either way.
    async fn working_state_from(
        self: &Arc<Self>,
        ino: u64,
        truncate: bool,
        opened: Option<String>,
    ) -> FsResult<Arc<OpenFile>> {
        let current = self.current_state(ino);
        if let Some(s) = &current
            && s.working
        {
            if truncate {
                s.file.set_len(0)?;
                *s.mtime.lock().expect("mtime") = Some(SystemTime::now());
                self.mark_dirty(s);
            }
            return Ok(s.clone());
        }
        let (local_only, size, etag, file_id) = {
            let t = self.table();
            let n = t.get(ino).ok_or(FsError::NotFound)?;
            (n.local_only, n.size, n.etag.clone(), n.file_id)
        };
        let opened = opened.filter(|_| !local_only);
        let old_content = opened
            .as_ref()
            .filter(|o| etag.as_ref() != Some(*o))
            .zip(file_id)
            .and_then(|(o, id)| self.cache.lookup(&cache::key(id, o)));
        let path = self.work_path(ino);
        let file = rw_file(&path, true)?;
        let mut base_etag = etag;
        if let Some(old) = old_content.filter(|_| !truncate) {
            std::io::copy(&mut std::fs::File::open(old)?, &mut file.try_clone()?)?;
        } else if !truncate && !local_only && size > 0 {
            // The current content, from the data being read or a download.
            let source = match current {
                Some(s) => s,
                None => Box::pin(self.read_state(ino)).await?,
            };
            Self::wait_for(&source, 0, u64::MAX).await?;
            let mut src =
                std::fs::File::open(&source.data_path).or_else(|_| source.file.try_clone())?;
            // A cloned handle shares its position, and on Windows positional
            // writes move it (`seek_write`): copy from the start.
            src.seek(std::io::SeekFrom::Start(0))?;
            let mut dst = file.try_clone()?;
            std::io::copy(&mut src, &mut dst)?;
            if let Some(n) = self.table().get(ino) {
                base_etag = n.etag.clone();
            }
            self.release_if_unused(ino, &source);
        }
        if opened.is_some() {
            // Also when the download above brought a newer version.
            base_etag = opened;
        }
        let (_tx, rx) = watch::channel(Progress {
            received: 0,
            done: true,
            failed: false,
        });
        let state = Arc::new(OpenFile {
            file: Arc::new(file),
            data_path: path,
            progress: rx,
            cache_key: None,
            working: true,
            dirty: AtomicBool::new(truncate || local_only),
            handles: AtomicU64::new(0),
            upload_lock: tokio::sync::Mutex::new(()),
            base_etag: Mutex::new(base_etag),
            target: AtomicU64::new(ino),
            mtime: Mutex::new(truncate.then(SystemTime::now)),
            cancel: CancellationToken::new(),
        });
        self.open
            .lock()
            .expect("open files")
            .insert(ino, state.clone());
        self.record(&state, state.dirty.load(Ordering::SeqCst));
        Ok(state)
    }

    /// Marks a working copy as changed; the first change since its last
    /// upload is recorded on disk, for the next mount if this one cannot
    /// upload it.
    fn mark_dirty(&self, state: &Arc<OpenFile>) {
        if !state.dirty.swap(true, Ordering::SeqCst) {
            self.record(state, true);
        }
    }

    /// Writes the record of a working copy (see [`pending`]): the file it
    /// goes to now, the version it started from, and whether something is
    /// left to upload.
    fn record(&self, state: &Arc<OpenFile>, pending: bool) {
        let target = state.target.load(Ordering::SeqCst);
        let (rel, node) = {
            let t = self.table();
            match (t.rel_path(target), t.get(target)) {
                (Some(rel), Some(n)) => (rel, n.clone()),
                // Deleted while open: nowhere to upload it to.
                _ => {
                    pending::remove(&state.data_path);
                    return;
                }
            }
        };
        let new = node.local_only || node.file_id.is_none();
        let pending = pending && !self.stays_local(&node);
        let edit = PendingEdit {
            path: self.remote_path(&rel),
            base_etag: if new {
                None
            } else {
                state.base_etag.lock().expect("base etag").clone()
            },
            new,
            mtime: unix_secs(state.mtime.lock().expect("mtime").unwrap_or(node.mtime)),
            pending,
        };
        if let Err(e) = pending::write(&state.data_path, &edit) {
            log::warn!(
                target: LOG,
                "Cannot record the edit of {} in {}: {e}",
                edit.path,
                state.data_path.display()
            );
        }
    }

    pub async fn write(self: &Arc<Self>, fh: u64, offset: u64, data: &[u8]) -> FsResult<u32> {
        let (ino, writable, state) = self.handle(fh)?;
        if !writable {
            return Err(FsError::BadHandle);
        }
        let state = match state {
            Some(s) if s.working => s,
            _ => {
                let opened = self
                    .handles
                    .lock()
                    .expect("handles")
                    .get(&fh)
                    .and_then(|h| h.opened.clone())
                    .filter(|_| self.opts.macos);
                let s = self.working_state_from(ino, false, opened).await?;
                self.set_handle_state(fh, &s);
                s
            }
        };
        write_all_at(&state.file, data, offset)?;
        *state.mtime.lock().expect("mtime") = Some(SystemTime::now());
        self.mark_dirty(&state);
        Ok(data.len() as u32)
    }

    /// Uploads the working copy of `fh` if it changed (each close of a
    /// descriptor of the open file).
    ///
    /// An empty working copy is left to the release: a shell redirection
    /// (`echo x > f`) closes a duplicate of the descriptor before writing,
    /// and uploading then would put an empty version on the server first.
    pub async fn flush(self: &Arc<Self>, fh: u64) -> FsResult<()> {
        let (_, writable, state) = self.handle(fh)?;
        match state {
            Some(s) if writable && s.working => {
                if s.file.metadata()?.len() == 0 {
                    return Ok(());
                }
                self.upload(&s).await
            }
            _ => Ok(()),
        }
    }

    /// Uploads the working copy of `fh` if it changed (fsync).
    pub async fn fsync(self: &Arc<Self>, fh: u64) -> FsResult<()> {
        let (_, writable, state) = self.handle(fh)?;
        match state {
            Some(s) if writable && s.working => self.upload(&s).await,
            _ => Ok(()),
        }
    }

    pub async fn release(self: &Arc<Self>, fh: u64) -> FsResult<()> {
        let h = self.handles.lock().expect("handles").remove(&fh);
        let Some(h) = h else {
            return Err(FsError::BadHandle);
        };
        let Some(state) = h.state else {
            return Ok(());
        };
        let result = if h.writable && state.working && !self.may_get_content(&state) {
            self.upload(&state).await
        } else {
            Ok(())
        };
        self.drop_handle_ref(h.ino, state);
        result
    }

    /// macOS creates (or empties) a file, closes it and opens it again to
    /// write it: the upload of an empty file waits [`EMPTY_DELAY`].
    fn may_get_content(&self, state: &OpenFile) -> bool {
        self.opts.macos && state.file.metadata().is_ok_and(|m| m.len() == 0)
    }

    fn drop_handle_ref(self: &Arc<Self>, ino: u64, state: Arc<OpenFile>) {
        state.handles.fetch_sub(1, Ordering::SeqCst);
        self.release_if_unused(ino, &state);
    }

    /// Forgets the data of `ino` once no handle uses it and nothing is
    /// left to upload (a failed upload is retried in the background).
    fn release_if_unused(self: &Arc<Self>, ino: u64, state: &Arc<OpenFile>) {
        if state.handles.load(Ordering::SeqCst) > 0 {
            return;
        }
        if state.working && state.dirty.load(Ordering::SeqCst) {
            let delay = if self.may_get_content(state) {
                EMPTY_DELAY
            } else {
                RETRY_INTERVAL
            };
            self.schedule_upload(ino, state.clone(), delay);
            return;
        }
        if state.working {
            let target = state.target.load(Ordering::SeqCst);
            let t = self.table();
            if t.get(target)
                .is_some_and(|n| n.parent != 0 && self.stays_local(n))
            {
                return; // this is the only copy
            }
        }
        {
            // A working copy may have moved to its conflict copy's inode.
            let map_ino = if state.working {
                state.target.load(Ordering::SeqCst)
            } else {
                ino
            };
            let mut open = self.open.lock().expect("open files");
            if open.get(&map_ino).is_some_and(|s| Arc::ptr_eq(s, state)) {
                open.remove(&map_ino);
            }
        }
        if state.working {
            pending::remove(&state.data_path);
            let target = state.target.load(Ordering::SeqCst);
            let key = {
                let t = self.table();
                t.get(target)
                    .and_then(|n| n.file_id.zip(n.etag.clone()))
                    .map(|(id, e)| cache::key(id, &e))
            };
            let kept = key.is_some_and(|k| self.cache.adopt(&state.data_path, &k).is_ok());
            if !kept {
                let _ = std::fs::remove_file(&state.data_path);
            }
        } else {
            if !state.done() {
                state.cancel.cancel();
            }
            if let Some(k) = &state.cache_key {
                self.cache.unpin(k);
            } else if state.done() {
                let _ = std::fs::remove_file(&state.data_path);
            }
        }
    }

    /// Uploads a working copy no handle uses after `delay`, then every
    /// [`RETRY_INTERVAL`] until it succeeds.
    fn schedule_upload(self: &Arc<Self>, ino: u64, state: Arc<OpenFile>, mut delay: Duration) {
        // Weak: the retries end with the mount (its edits stay in work/
        // for the next one).
        let this = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(delay).await;
                delay = RETRY_INTERVAL;
                if state.handles.load(Ordering::SeqCst) > 0 {
                    return; // the next close uploads it
                }
                if !state.dirty.load(Ordering::SeqCst) {
                    return; // opened, written and uploaded meanwhile
                }
                let Some(this) = this.upgrade() else {
                    return;
                };
                match this.upload(&state).await {
                    Ok(()) => {
                        this.release_if_unused(ino, &state);
                        return;
                    }
                    Err(e) => log::warn!(
                        target: LOG,
                        "Upload of {} still failing ({e:?}); retrying",
                        state.data_path.display()
                    ),
                }
            }
        });
    }

    /// Uploads a dirty working copy.
    async fn upload(&self, state: &Arc<OpenFile>) -> FsResult<()> {
        let _guard = state.upload_lock.lock().await;
        if !state.dirty.swap(false, Ordering::SeqCst) {
            return Ok(());
        }
        let result = self.upload_now(state).await;
        if result.is_err() {
            state.dirty.store(true, Ordering::SeqCst);
        }
        // Written during the upload: still pending.
        self.record(state, state.dirty.load(Ordering::SeqCst));
        result
    }

    async fn upload_now(&self, state: &Arc<OpenFile>) -> FsResult<()> {
        let target = state.target.load(Ordering::SeqCst);
        let (rel, node) = {
            let t = self.table();
            let Some(node) = t.get(target).cloned() else {
                return Ok(());
            };
            match t.rel_path(target) {
                Some(rel) => (rel, node),
                // Deleted (or replaced) while open: nothing to upload to.
                None => return Ok(()),
            }
        };
        if self.stays_local(&node) {
            return Ok(());
        }
        let path = self.remote_path(&rel);
        let base = state.base_etag.lock().expect("base etag").clone();
        let precondition = if node.local_only || node.file_id.is_none() {
            Precondition::IfNoneMatch
        } else {
            match base {
                Some(e) => Precondition::IfMatch(e),
                None => Precondition::None,
            }
        };
        let mtime = state.mtime.lock().expect("mtime").unwrap_or(node.mtime);
        let len = state.file.metadata()?.len();
        match self
            .remote
            .put(
                &path,
                state.data_path.clone(),
                len,
                unix_secs(mtime),
                precondition,
            )
            .await
        {
            Ok(r) => {
                let base = std::mem::replace(
                    &mut *state.base_etag.lock().expect("base etag"),
                    r.etag.clone(),
                );
                for h in self.handles.lock().expect("handles").values_mut() {
                    if h.ino == target && h.opened == base {
                        h.opened.clone_from(&r.etag);
                    }
                }
                if let Some(n) = self.table().get_mut(target) {
                    n.etag = r.etag;
                    n.file_id = r.file_id.or(n.file_id);
                    n.size = len;
                    n.mtime = mtime;
                    n.local_only = false;
                    n.fetched = Instant::now();
                    n.changed();
                }
                log::info!(target: LOG, "Uploaded {path} ({len} bytes)");
                Ok(())
            }
            Err(e) if e.status == 412 => {
                self.upload_conflict_copy(state, target, &node, len, mtime)
                    .await
            }
            Err(e) => {
                log::warn!(target: LOG, "Upload of {path} failed: {e}");
                Err(FsError::from(&e))
            }
        }
    }

    /// The server has another version than the one the edit started
    /// from: the edit goes to a conflict copy next to the file.
    async fn upload_conflict_copy(
        &self,
        state: &Arc<OpenFile>,
        target: u64,
        node: &Node,
        len: u64,
        mtime: SystemTime,
    ) -> FsResult<()> {
        let parent = node.parent;
        let parent_rel = self.table().rel_path(parent).ok_or(FsError::NotFound)?;
        let name = nc_sync::utility::make_conflicting_edit_file_name(
            &node.name,
            unix_secs(SystemTime::now()),
        );
        let parent_path = self.remote_path(&parent_rel);
        let path = join(&parent_path, &name);
        let r = self
            .remote
            .put(
                &path,
                state.data_path.clone(),
                len,
                unix_secs(mtime),
                Precondition::IfNoneMatch,
            )
            .await?;
        log::warn!(
            target: LOG,
            "{} changed on the server while it was edited here: the edit was saved as {path}",
            join(&parent_path, &node.name)
        );
        let entry = RemoteEntry {
            name,
            is_dir: false,
            size: len,
            mtime,
            etag: r.etag.clone(),
            file_id: r.file_id,
            permissions: node.permissions.clone(),
            encrypted: false,
        };
        let mut t = self.table();
        let conflict = t.node_for(parent, &entry);
        let conflict_ino = t.insert_child(parent, conflict);
        if let Some(n) = t.get_mut(target) {
            // Show the server's version again (read at the next access).
            n.local_only = false;
            n.fetched = Instant::now()
                .checked_sub(self.opts.dir_cache_ttl * 2)
                .unwrap_or_else(Instant::now);
        }
        t.invalidate_all();
        drop(t);
        state.target.store(conflict_ino, Ordering::SeqCst);
        *state.base_etag.lock().expect("base etag") = r.etag;
        // The working copy now belongs to the conflict copy's inode.
        let mut open = self.open.lock().expect("open files");
        if open.get(&target).is_some_and(|s| Arc::ptr_eq(s, state)) {
            open.remove(&target);
            open.insert(conflict_ino, state.clone());
        }
        Ok(())
    }

    pub async fn create(self: &Arc<Self>, parent: u64, name: &str) -> FsResult<(Attr, u64)> {
        check_name(name)?;
        self.check_dir_writable(parent).await?;
        let name = &*self.listed_name(parent, name);
        if self.table().child(parent, name).is_some() {
            return Err(FsError::Exists);
        }
        let ino = {
            let mut t = self.table();
            let ino = t.alloc_local();
            let entry = RemoteEntry {
                name: name.to_owned(),
                is_dir: false,
                size: 0,
                mtime: SystemTime::now(),
                etag: None,
                file_id: None,
                permissions: String::new(),
                encrypted: false,
            };
            let mut node = t.node_for(parent, &entry);
            node.ino = ino;
            node.local_only = true;
            t.insert_child(parent, node);
            t.add_lookup(ino);
            ino
        };
        let state = self.working_state(ino, true).await?;
        let fh = self.new_handle(ino, true, Some(state));
        Ok((self.attr(ino)?, fh))
    }

    async fn check_dir_writable(&self, dir: u64) -> FsResult<()> {
        if self.opts.read_only {
            return Err(FsError::ReadOnly);
        }
        self.ensure_listing(dir).await?;
        let t = self.table();
        let n = t.get(dir).ok_or(FsError::NotFound)?;
        if n.kind != Kind::Dir {
            return Err(FsError::NotDir);
        }
        if !n.writable() {
            return Err(FsError::Access);
        }
        Ok(())
    }

    pub async fn mkdir(&self, parent: u64, name: &str) -> FsResult<Attr> {
        check_name(name)?;
        self.check_dir_writable(parent).await?;
        let name = &*self.listed_name(parent, name);
        if self.table().child(parent, name).is_some() {
            return Err(FsError::Exists);
        }
        let path = join(&self.path_of(parent)?, name);
        self.remote.mkcol(&path).await?;
        let entry = match self.remote.stat(&path).await {
            Ok(e) => e,
            Err(_) => RemoteEntry {
                name: name.to_owned(),
                is_dir: true,
                size: 0,
                mtime: SystemTime::now(),
                etag: None,
                file_id: None,
                permissions: String::new(),
                encrypted: false,
            },
        };
        let mut t = self.table();
        let mut node = t.node_for(parent, &entry);
        node.name = name.to_owned();
        let ino = t.insert_child(parent, node);
        t.add_lookup(ino);
        let node = t.get(ino).cloned().ok_or(FsError::Io)?;
        drop(t);
        Ok(self.attr_of(&node))
    }

    fn child_node(&self, parent: u64, name: &str) -> FsResult<Node> {
        let t = self.table();
        let ino = t.child(parent, name).ok_or(FsError::NotFound)?;
        t.get(ino).cloned().ok_or(FsError::NotFound)
    }

    /// Gets the content of a file about to be deleted (or replaced) for the
    /// programs that have it open and did not read it yet.
    async fn keep_for_open_handles(self: &Arc<Self>, ino: u64) {
        let unread: Vec<u64> = self
            .handles
            .lock()
            .expect("handles")
            .iter()
            .filter(|(_, h)| h.ino == ino && h.state.is_none())
            .map(|(fh, _)| *fh)
            .collect();
        if unread.is_empty() {
            return;
        }
        if let Ok(state) = self.read_state(ino).await {
            for fh in unread {
                self.set_handle_state(fh, &state);
            }
            let _ = Self::wait_for(&state, 0, u64::MAX).await;
        }
    }

    pub async fn unlink(self: &Arc<Self>, parent: u64, name: &str) -> FsResult<()> {
        self.check_dir_writable(parent).await?;
        let name = &*self.listed_name(parent, name);
        let node = self.child_node(parent, name)?;
        if node.kind == Kind::Dir {
            return Err(FsError::IsDir);
        }
        self.keep_for_open_handles(node.ino).await;
        if !node.local_only {
            let path = self.path_of(node.ino)?;
            match self.remote.delete(&path).await {
                Ok(()) => {}
                Err(e) if e.status == 404 => {}
                Err(e) => return Err(e.into()),
            }
        }
        self.table().delete(node.ino);
        if node.local_only {
            self.drop_local_data(node.ino);
        }
        Ok(())
    }

    pub async fn rmdir(&self, parent: u64, name: &str) -> FsResult<()> {
        self.check_dir_writable(parent).await?;
        let name = &*self.listed_name(parent, name);
        let node = self.child_node(parent, name)?;
        if node.kind != Kind::Dir {
            return Err(FsError::NotDir);
        }
        self.require_empty(node.ino).await?;
        let path = self.path_of(node.ino)?;
        match self.remote.delete(&path).await {
            Ok(()) => {}
            Err(e) if e.status == 404 => {}
            Err(e) => return Err(e.into()),
        }
        self.table().delete(node.ino);
        Ok(())
    }

    /// A DELETE of a folder deletes its content: refuse unless the server
    /// lists it empty right now.
    async fn require_empty(&self, dir: u64) -> FsResult<()> {
        self.table().invalidate_all();
        self.ensure_listing(dir).await?;
        let t = self.table();
        let empty = t
            .get(dir)
            .and_then(|n| n.listing.as_ref())
            .is_none_or(|l| l.children.is_empty());
        if empty {
            Ok(())
        } else {
            Err(FsError::NotEmpty)
        }
    }

    pub async fn rename(
        self: &Arc<Self>,
        parent: u64,
        name: &str,
        new_parent: u64,
        new_name: &str,
        no_replace: bool,
    ) -> FsResult<()> {
        check_name(new_name)?;
        self.check_dir_writable(parent).await?;
        if new_parent != parent {
            self.check_dir_writable(new_parent).await?;
        }
        let name = &*self.listed_name(parent, name);
        let new_name = &*self.listed_name(new_parent, new_name);
        let src = self.child_node(parent, name)?;
        let dst = self.child_node(new_parent, new_name).ok();
        if let Some(dst) = &dst {
            if dst.ino == src.ino {
                return Ok(());
            }
            if no_replace {
                return Err(FsError::Exists);
            }
            match (src.kind, dst.kind) {
                (Kind::Dir, Kind::File) => return Err(FsError::NotDir),
                (Kind::File, Kind::Dir) => return Err(FsError::IsDir),
                (Kind::Dir, Kind::Dir) => self.require_empty(dst.ino).await?,
                (Kind::File, Kind::File) => {}
            }
        }
        if src.kind == Kind::Dir {
            // A folder cannot go into itself.
            let mut cur = new_parent;
            let t = self.table();
            while cur != ROOT && cur != 0 {
                if cur == src.ino {
                    return Err(FsError::Invalid);
                }
                cur = t.get(cur).map_or(0, |n| n.parent);
            }
        }
        if let Some(dst) = dst.as_ref().filter(|d| d.kind == Kind::File) {
            self.keep_for_open_handles(dst.ino).await;
        }
        let to = join(&self.path_of(new_parent)?, new_name);
        if src.local_only {
            // Not on the server yet: its upload goes to the new name.
            if let Some(dst) = &dst
                && !dst.local_only
            {
                match self.remote.delete(&to).await {
                    Ok(()) => {}
                    Err(e) if e.status == 404 => {}
                    Err(e) => return Err(e.into()),
                }
            }
        } else {
            let from = self.path_of(src.ino)?;
            self.remote.move_(&from, &to, true).await?;
        }
        self.table().rename(src.ino, new_parent, new_name);
        if let Some(dst) = dst.filter(|d| d.local_only) {
            self.drop_local_data(dst.ino);
        }
        if self.stays_local(&src)
            && !is_macos_metadata(new_name)
            && let Some(state) = self.current_state(src.ino).filter(|s| s.working)
        {
            // No longer one of macOS's own files: it goes to the server.
            self.mark_dirty(&state);
            if state.handles.load(Ordering::SeqCst) == 0 {
                let r = self.upload(&state).await;
                self.release_if_unused(src.ino, &state);
                return r;
            }
        }
        Ok(())
    }

    /// Changes the size and/or the modification time.
    pub async fn setattr(
        self: &Arc<Self>,
        ino: u64,
        fh: Option<u64>,
        size: Option<u64>,
        mtime: Option<SystemTime>,
    ) -> FsResult<Attr> {
        let node = self.table().get(ino).cloned().ok_or(FsError::NotFound)?;
        if size.is_some() || mtime.is_some() {
            if self.opts.read_only {
                return Err(FsError::ReadOnly);
            }
            if node.kind == Kind::File && !node.writable() {
                return Err(FsError::Access);
            }
        }
        if let Some(size) = size {
            if node.kind == Kind::Dir {
                return Err(FsError::IsDir);
            }
            let state = self.working_state(ino, size == 0).await?;
            state.file.set_len(size)?;
            *state.mtime.lock().expect("mtime") = Some(mtime.unwrap_or_else(SystemTime::now));
            self.mark_dirty(&state);
            match fh {
                Some(fh) if self.handle(fh).is_ok_and(|(_, w, _)| w) => {
                    self.set_handle_state(fh, &state);
                }
                // About to be opened and written.
                _ if self.may_get_content(&state) => self.release_if_unused(ino, &state),
                // No open file to close: upload now.
                _ => {
                    let r = self.upload(&state).await;
                    self.release_if_unused(ino, &state);
                    r?;
                }
            }
            return self.attr(ino);
        }
        if let Some(t) = mtime {
            let state = self.current_state(ino).filter(|s| s.working);
            match state {
                Some(s) => {
                    *s.mtime.lock().expect("mtime") = Some(t);
                    if !s.dirty.load(Ordering::SeqCst) && !node.local_only {
                        let path = self.path_of(ino)?;
                        self.remote.set_mtime(&path, unix_secs(t)).await?;
                    }
                }
                None if node.local_only => {}
                None => {
                    let path = self.path_of(ino)?;
                    self.remote.set_mtime(&path, unix_secs(t)).await?;
                }
            }
            if let Some(n) = self.table().get_mut(ino) {
                n.mtime = t;
                n.changed();
            }
        }
        self.attr(ino)
    }

    /// Listings and attributes are asked from the server again.
    pub fn invalidate_all(&self) {
        self.table().invalidate_all();
    }

    /// Push notification: files changed on the server.
    pub fn server_changed(&self) {
        self.invalidate_all();
        self.changed.notify_one();
    }

    /// Waits for the next [`Self::server_changed`] (one waiter).
    pub async fn next_server_change(&self) {
        self.changed.notified().await;
    }

    /// What the last listing of `dir` showed of the server: each name, with
    /// a mark that changes with the content of a file. `None` if it was
    /// never listed.
    pub fn listing_marks(&self, dir: u64) -> Option<BTreeMap<String, u64>> {
        let t = self.table();
        let listing = t.get(dir)?.listing.as_ref()?;
        Some(
            listing
                .children
                .iter()
                .filter_map(|(name, ino)| Some((name.clone(), mark(t.get(*ino)?)?)))
                .collect(),
        )
    }

    /// The mark of `name` in `dir` ([`Self::listing_marks`]).
    pub fn mark_of(&self, dir: u64, name: &str) -> Option<u64> {
        let t = self.table();
        mark(t.get(t.child(dir, name)?)?)
    }

    /// The folder and the name of `ino`.
    pub fn place(&self, ino: u64) -> Option<(u64, String)> {
        let t = self.table();
        let n = t.get(ino)?;
        (n.parent != 0).then(|| (n.parent, n.name.clone()))
    }

    /// The path of `ino` below the mount point.
    pub fn rel_path(&self, ino: u64) -> Option<String> {
        self.table().rel_path(ino)
    }

    /// The name `parent` lists `name` under: macOS programs write accents
    /// composed or decomposed, for the same file. A name not found is given
    /// composed (NFC).
    pub(crate) fn listed_name<'a>(&self, parent: u64, name: &'a str) -> std::borrow::Cow<'a, str> {
        use unicode_normalization::UnicodeNormalization as _;
        if !self.opts.macos || name.is_ascii() || self.table().child(parent, name).is_some() {
            return name.into();
        }
        let nfc: String = name.nfc().collect();
        let nfd: String = name.nfd().collect();
        if self.table().child(parent, &nfc).is_none() && self.table().child(parent, &nfd).is_some()
        {
            nfd.into()
        } else {
            nfc.into()
        }
    }

    /// Uploads every edit not sent yet (before unmounting). Returns the
    /// working copies that could not be uploaded (kept on disk).
    pub async fn flush_all(&self) -> Vec<PathBuf> {
        let states: Vec<Arc<OpenFile>> = self
            .open
            .lock()
            .expect("open files")
            .values()
            .filter(|s| s.working)
            .cloned()
            .collect();
        let mut failed = Vec::new();
        for s in states {
            if self.upload(&s).await.is_err() {
                failed.push(s.data_path.clone());
                continue;
            }
            let target = s.target.load(Ordering::SeqCst);
            let local = self.table().get(target).is_none_or(|n| self.stays_local(n));
            if local {
                pending::remove(&s.data_path);
                let _ = std::fs::remove_file(&s.data_path);
            }
        }
        failed
    }

    /// Uploads the edits an earlier mount of this cache folder could not
    /// upload (found when this one started), with the same rules as a
    /// close: `If-Match` on the version the edit started from, a conflict
    /// copy next to the file when the server has another version by now.
    /// What still fails is kept for the next mount.
    pub async fn resend_pending(&self) -> ResendReport {
        let left: Vec<PathBuf> = std::mem::take(&mut *self.left_over.lock().expect("left over"));
        let mut report = ResendReport::default();
        for data in left {
            let Some(edit) = pending::read(&data) else {
                continue;
            };
            let len = match std::fs::metadata(&data) {
                Ok(m) => m.len(),
                Err(_) => {
                    pending::remove(&data);
                    continue;
                }
            };
            let precondition = match (&edit.base_etag, edit.new) {
                (_, true) => Precondition::IfNoneMatch,
                (Some(e), false) => Precondition::IfMatch(e.clone()),
                (None, false) => Precondition::None,
            };
            let mut result = self
                .remote
                .put(&edit.path, data.clone(), len, edit.mtime, precondition)
                .await
                .map(|_| edit.path.clone());
            let mut conflict = false;
            if result.as_ref().is_err_and(|e| e.status == 412) {
                conflict = true;
                let (parent, name) = edit.path.rsplit_once('/').unwrap_or(("", &edit.path));
                let name = nc_sync::utility::make_conflicting_edit_file_name(
                    name,
                    unix_secs(SystemTime::now()),
                );
                let path = join(if parent.is_empty() { "/" } else { parent }, &name);
                result = self
                    .remote
                    .put(
                        &path,
                        data.clone(),
                        len,
                        edit.mtime,
                        Precondition::IfNoneMatch,
                    )
                    .await
                    .map(|_| path);
            }
            match result {
                Ok(path) if conflict => {
                    log::warn!(
                        target: LOG,
                        "{} changed on the server since an earlier mount edited it: that edit was saved as {path}",
                        edit.path
                    );
                    report.conflicts.push(path);
                }
                Ok(path) => {
                    log::info!(target: LOG, "Uploaded {path}, edited during an earlier mount");
                    report.uploaded.push(path);
                }
                Err(e) => {
                    log::warn!(
                        target: LOG,
                        "The edit of {} made during an earlier mount still cannot be uploaded ({e}); it is kept in {}",
                        edit.path,
                        data.display()
                    );
                    report.kept.push(edit.path);
                    continue;
                }
            }
            pending::remove(&data);
            let _ = std::fs::remove_file(&data);
        }
        if !report.uploaded.is_empty() || !report.conflicts.is_empty() {
            self.invalidate_all();
        }
        report
    }

    /// Number of inodes known (tests, diagnostics).
    pub fn known_inodes(&self) -> usize {
        self.table().len()
    }
}

#[cfg(test)]
pub(crate) mod tests;
