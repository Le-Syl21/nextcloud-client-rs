// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

use std::collections::BTreeMap;
use std::sync::atomic::AtomicUsize;

use futures_util::future::BoxFuture;

use super::*;
use crate::remote::{Download, PutResult, RemoteResult};

#[derive(Clone, Debug)]
struct FakeNode {
    dir: bool,
    data: Vec<u8>,
    etag: u64,
    file_id: u64,
    mtime: i64,
    /// Shared without the right to change it (no `W`).
    read_only: bool,
}

/// An in-memory server (also used by the backends' tests).
#[derive(Default)]
pub(crate) struct FakeRemote {
    tree: Mutex<BTreeMap<String, FakeNode>>,
    next: AtomicU64,
    gets: AtomicUsize,
    pub(crate) puts: Mutex<Vec<(String, Precondition)>>,
    lists: AtomicUsize,
    proppatches: AtomicUsize,
    /// Uploads fail (server unreachable).
    fail_puts: AtomicBool,
}

fn parent_of(path: &str) -> String {
    match path.rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(i) => path[..i].to_owned(),
    }
}

impl FakeRemote {
    pub(crate) fn new() -> Arc<Self> {
        let r = Self::default();
        r.next.store(100, Ordering::SeqCst);
        r.add("/", true, b"");
        Arc::new(r)
    }

    pub(crate) fn add(&self, path: &str, dir: bool, data: &[u8]) {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        self.tree.lock().unwrap().insert(
            path.to_owned(),
            FakeNode {
                dir,
                data: data.to_vec(),
                etag: id,
                file_id: id,
                mtime: 1_000_000,
                read_only: false,
            },
        );
    }

    /// A change made on the server by someone else.
    fn modify(&self, path: &str, data: &[u8]) {
        let e = self.next.fetch_add(1, Ordering::SeqCst);
        let mut t = self.tree.lock().unwrap();
        let n = t.get_mut(path).unwrap();
        n.data = data.to_vec();
        n.etag = e;
    }

    pub(crate) fn data(&self, path: &str) -> Option<Vec<u8>> {
        self.tree.lock().unwrap().get(path).map(|n| n.data.clone())
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn set_read_only(&self, path: &str) {
        self.tree.lock().unwrap().get_mut(path).unwrap().read_only = true;
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn is_dir(&self, path: &str) -> bool {
        self.tree.lock().unwrap().get(path).is_some_and(|n| n.dir)
    }

    fn entry(path: &str, n: &FakeNode) -> RemoteEntry {
        RemoteEntry {
            name: path.rsplit('/').next().unwrap_or("").to_owned(),
            is_dir: n.dir,
            size: n.data.len() as u64,
            mtime: SystemTime::UNIX_EPOCH + Duration::from_secs(n.mtime as u64),
            etag: Some(format!("e{}", n.etag)),
            file_id: Some(n.file_id),
            permissions: match (n.dir, n.read_only) {
                (true, _) => "RGDNVCK",
                (false, true) => "RGDNV",
                (false, false) => "RGDNVW",
            }
            .to_owned(),
            encrypted: false,
        }
    }

    fn err<T>(status: u16) -> RemoteResult<T> {
        Err(RemoteError::new(status, "fake"))
    }
}

impl Remote for FakeRemote {
    fn list(&self, path: &str) -> BoxFuture<'_, RemoteResult<(RemoteEntry, Vec<RemoteEntry>)>> {
        let path = path.to_owned();
        Box::pin(async move {
            self.lists.fetch_add(1, Ordering::SeqCst);
            let t = self.tree.lock().unwrap();
            let Some(me) = t.get(&path) else {
                return Self::err(404);
            };
            let children = t
                .iter()
                .filter(|(p, _)| p.as_str() != "/" && parent_of(p) == path)
                .map(|(p, n)| Self::entry(p, n))
                .collect();
            Ok((Self::entry(&path, me), children))
        })
    }

    fn stat(&self, path: &str) -> BoxFuture<'_, RemoteResult<RemoteEntry>> {
        let path = path.to_owned();
        Box::pin(async move {
            let t = self.tree.lock().unwrap();
            match t.get(&path) {
                Some(n) => Ok(Self::entry(&path, n)),
                None => Self::err(404),
            }
        })
    }

    fn get(&self, path: &str) -> BoxFuture<'_, RemoteResult<Download>> {
        let path = path.to_owned();
        Box::pin(async move {
            self.gets.fetch_add(1, Ordering::SeqCst);
            let n = self.tree.lock().unwrap().get(&path).cloned();
            let Some(n) = n else {
                return Self::err(404);
            };
            // Two chunks, to exercise partial progress.
            let (a, b) = n.data.split_at(n.data.len() / 2);
            let chunks = vec![
                Ok(bytes::Bytes::copy_from_slice(a)),
                Ok(bytes::Bytes::copy_from_slice(b)),
            ];
            Ok(Download {
                len: Some(n.data.len() as u64),
                etag: Some(format!("e{}", n.etag)),
                body: Box::pin(futures_util::stream::iter(chunks)),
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
            self.puts
                .lock()
                .unwrap()
                .push((path.clone(), precondition.clone()));
            if self.fail_puts.load(Ordering::SeqCst) {
                return Self::err(503);
            }
            let mut data = std::fs::read(&file).unwrap();
            data.truncate(len as usize);
            let e = self.next.fetch_add(1, Ordering::SeqCst);
            let mut t = self.tree.lock().unwrap();
            if !t.contains_key(&parent_of(&path)) {
                return Self::err(409);
            }
            match (&precondition, t.get(&path)) {
                (Precondition::IfMatch(want), Some(n)) if *want != format!("e{}", n.etag) => {
                    return Self::err(412);
                }
                (Precondition::IfMatch(_), None) => return Self::err(412),
                (Precondition::IfNoneMatch, Some(_)) => return Self::err(412),
                _ => {}
            }
            let file_id = t.get(&path).map_or(e, |n| n.file_id);
            t.insert(
                path,
                FakeNode {
                    dir: false,
                    data,
                    etag: e,
                    file_id,
                    mtime,
                    read_only: false,
                },
            );
            Ok(PutResult {
                etag: Some(format!("e{e}")),
                file_id: Some(file_id),
            })
        })
    }

    fn mkcol(&self, path: &str) -> BoxFuture<'_, RemoteResult<()>> {
        let path = path.to_owned();
        Box::pin(async move {
            if self.tree.lock().unwrap().contains_key(&path) {
                return Self::err(405);
            }
            self.add(&path, true, b"");
            Ok(())
        })
    }

    fn delete(&self, path: &str) -> BoxFuture<'_, RemoteResult<()>> {
        let path = path.to_owned();
        Box::pin(async move {
            let mut t = self.tree.lock().unwrap();
            if t.remove(&path).is_none() {
                return Self::err(404);
            }
            let prefix = format!("{path}/");
            t.retain(|p, _| !p.starts_with(&prefix));
            Ok(())
        })
    }

    fn move_(&self, from: &str, to: &str, overwrite: bool) -> BoxFuture<'_, RemoteResult<()>> {
        let (from, to) = (from.to_owned(), to.to_owned());
        Box::pin(async move {
            let mut t = self.tree.lock().unwrap();
            if t.contains_key(&to) && !overwrite {
                return Self::err(412);
            }
            let Some(n) = t.remove(&from) else {
                return Self::err(404);
            };
            t.insert(to.clone(), n);
            let prefix = format!("{from}/");
            let moved: Vec<String> = t
                .keys()
                .filter(|p| p.starts_with(&prefix))
                .cloned()
                .collect();
            for p in moved {
                let n = t.remove(&p).unwrap();
                t.insert(format!("{to}/{}", &p[prefix.len()..]), n);
            }
            Ok(())
        })
    }

    fn set_mtime(&self, path: &str, mtime: i64) -> BoxFuture<'_, RemoteResult<()>> {
        let path = path.to_owned();
        Box::pin(async move {
            self.proppatches.fetch_add(1, Ordering::SeqCst);
            match self.tree.lock().unwrap().get_mut(&path) {
                Some(n) => {
                    n.mtime = mtime;
                    Ok(())
                }
                None => Self::err(404),
            }
        })
    }

    fn quota(&self) -> BoxFuture<'_, RemoteResult<Quota>> {
        Box::pin(async move {
            Ok(Quota {
                used: 10,
                available: Some(1000),
            })
        })
    }
}

struct Setup {
    remote: Arc<FakeRemote>,
    fs: Arc<MountFs>,
    _dir: tempfile::TempDir,
}

async fn setup(remote: Arc<FakeRemote>, root: &str) -> Setup {
    setup_in(remote, root, tempfile::tempdir().unwrap()).await
}

/// A mount using the cache folder `dir` (a later mount after an earlier
/// one).
async fn setup_in(remote: Arc<FakeRemote>, root: &str, dir: tempfile::TempDir) -> Setup {
    setup_with(remote, root, dir, false).await
}

/// A mount as on macOS, on any system.
async fn setup_macos(remote: Arc<FakeRemote>) -> Setup {
    setup_with(remote, "/", tempfile::tempdir().unwrap(), true).await
}

async fn setup_with(
    remote: Arc<FakeRemote>,
    root: &str,
    dir: tempfile::TempDir,
    macos: bool,
) -> Setup {
    let mut opts = MountOptions::new(dir.path().to_owned());
    opts.macos = macos;
    opts.remote_root = root.to_owned();
    opts.dir_cache_ttl = Duration::from_secs(3600);
    let fs = MountFs::new(remote.clone(), opts).await.unwrap();
    Setup {
        remote,
        fs,
        _dir: dir,
    }
}

async fn read_all(fs: &Arc<MountFs>, ino: u64) -> Vec<u8> {
    let fh = fs.open(ino, false, false).await.unwrap();
    let mut out = Vec::new();
    loop {
        let chunk = fs.read(fh, out.len() as u64, 3).await.unwrap();
        if chunk.is_empty() {
            break;
        }
        out.extend(chunk);
    }
    fs.release(fh).await.unwrap();
    out
}

async fn write_file(fs: &Arc<MountFs>, ino: u64, data: &[u8]) -> FsResult<()> {
    let fh = fs.open(ino, true, true).await?;
    fs.write(fh, 0, data).await?;
    let r = fs.flush(fh).await;
    fs.release(fh).await?;
    r
}

#[tokio::test]
async fn browse_and_read_through_the_cache() {
    let remote = FakeRemote::new();
    remote.add("/Photos", true, b"");
    remote.add("/Photos/a.png", false, b"0123456789");
    remote.add("/notes.txt", false, b"hi");
    let s = setup(remote, "/").await;
    let names: Vec<String> =
        s.fs.readdir(ROOT)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
    assert_eq!(names, ["Photos", "notes.txt"]);
    let photos = s.fs.lookup(ROOT, "Photos").await.unwrap();
    assert_eq!(photos.kind, Kind::Dir);
    let a = s.fs.lookup(photos.ino, "a.png").await.unwrap();
    assert_eq!(a.size, 10);
    assert_eq!(a.perm, 0o644);
    assert_eq!(read_all(&s.fs, a.ino).await, b"0123456789");
    assert_eq!(read_all(&s.fs, a.ino).await, b"0123456789");
    assert_eq!(
        s.remote.gets.load(Ordering::SeqCst),
        1,
        "second read from the cache"
    );
    assert_eq!(s.fs.lookup(ROOT, "missing").await, Err(FsError::NotFound));
}

#[tokio::test]
async fn a_subfolder_as_the_root() {
    let remote = FakeRemote::new();
    remote.add("/Photos", true, b"");
    remote.add("/Photos/a.png", false, b"x");
    let s = setup(remote, "Photos/").await;
    let names: Vec<String> =
        s.fs.readdir(ROOT)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
    assert_eq!(names, ["a.png"]);
    let dir = tempfile::tempdir().unwrap();
    let mut opts = MountOptions::new(dir.path().to_owned());
    opts.remote_root = "/nope".into();
    assert!(MountFs::new(s.remote.clone(), opts).await.is_err());
}

#[tokio::test]
async fn a_new_file_is_uploaded_when_closed() {
    let s = setup(FakeRemote::new(), "/").await;
    let (attr, fh) = s.fs.create(ROOT, "new.txt").await.unwrap();
    s.fs.write(fh, 0, b"hello").await.unwrap();
    // A listing before the upload keeps the file.
    s.fs.invalidate_all();
    assert!(s.fs.lookup(ROOT, "new.txt").await.is_ok());
    assert_eq!(s.remote.data("/new.txt"), None);
    s.fs.flush(fh).await.unwrap();
    s.fs.release(fh).await.unwrap();
    assert_eq!(s.remote.data("/new.txt").unwrap(), b"hello");
    assert_eq!(
        s.remote.puts.lock().unwrap()[0],
        ("/new.txt".to_owned(), Precondition::IfNoneMatch)
    );
    // Its content is now in the cache: no download.
    assert_eq!(read_all(&s.fs, attr.ino).await, b"hello");
    assert_eq!(s.remote.gets.load(Ordering::SeqCst), 0);
    assert_eq!(s.fs.getattr(attr.ino).await.unwrap().size, 5);
}

#[tokio::test]
async fn an_edit_replaces_the_version_it_started_from() {
    let remote = FakeRemote::new();
    remote.add("/f.txt", false, b"abcdef");
    let s = setup(remote, "/").await;
    let f = s.fs.lookup(ROOT, "f.txt").await.unwrap();
    // Write in the middle: the working copy starts from the content.
    let fh = s.fs.open(f.ino, true, false).await.unwrap();
    s.fs.write(fh, 2, b"XY").await.unwrap();
    assert_eq!(s.fs.getattr(f.ino).await.unwrap().size, 6);
    s.fs.flush(fh).await.unwrap();
    s.fs.release(fh).await.unwrap();
    assert_eq!(s.remote.data("/f.txt").unwrap(), b"abXYef");
    let puts = s.remote.puts.lock().unwrap().clone();
    assert!(matches!(&puts[0].1, Precondition::IfMatch(_)));
    // Closing a file opened for writing without writing uploads nothing.
    let fh = s.fs.open(f.ino, true, false).await.unwrap();
    s.fs.release(fh).await.unwrap();
    assert_eq!(s.remote.puts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_racing_server_change_makes_a_conflict_copy() {
    let remote = FakeRemote::new();
    remote.add("/f.txt", false, b"base");
    let s = setup(remote, "/").await;
    let f = s.fs.lookup(ROOT, "f.txt").await.unwrap();
    let fh = s.fs.open(f.ino, true, false).await.unwrap();
    s.fs.write(fh, 0, b"mine").await.unwrap();
    s.remote.modify("/f.txt", b"theirs");
    s.fs.flush(fh).await.unwrap();
    s.fs.release(fh).await.unwrap();
    assert_eq!(
        s.remote.data("/f.txt").unwrap(),
        b"theirs",
        "never overwritten"
    );
    let copies: Vec<String> = s
        .remote
        .tree
        .lock()
        .unwrap()
        .keys()
        .filter(|p| p.starts_with("/f (conflicting edit "))
        .cloned()
        .collect();
    assert_eq!(copies.len(), 1, "{copies:?}");
    assert!(copies[0].ends_with(").txt"));
    assert_eq!(s.remote.data(&copies[0]).unwrap(), b"mine");
    // The mount shows both.
    let names: Vec<String> =
        s.fs.readdir(ROOT)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
    assert_eq!(names.len(), 2);
    let f = s.fs.lookup(ROOT, "f.txt").await.unwrap();
    assert_eq!(read_all(&s.fs, f.ino).await, b"theirs");
}

#[tokio::test]
async fn truncate_and_touch() {
    let remote = FakeRemote::new();
    remote.add("/f.txt", false, b"abcdef");
    let s = setup(remote, "/").await;
    let f = s.fs.lookup(ROOT, "f.txt").await.unwrap();
    // touch: open for writing, set the time, close: no transfer.
    let fh = s.fs.open(f.ino, true, false).await.unwrap();
    let t = SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000);
    s.fs.setattr(f.ino, Some(fh), None, Some(t)).await.unwrap();
    s.fs.release(fh).await.unwrap();
    assert_eq!(s.remote.gets.load(Ordering::SeqCst), 0);
    assert!(s.remote.puts.lock().unwrap().is_empty());
    assert_eq!(s.remote.proppatches.load(Ordering::SeqCst), 1);
    assert_eq!(s.fs.getattr(f.ino).await.unwrap().mtime, t);
    // truncate(2) on a closed file uploads at once.
    let a = s.fs.setattr(f.ino, None, Some(3), None).await.unwrap();
    assert_eq!(a.size, 3);
    assert_eq!(s.remote.data("/f.txt").unwrap(), b"abc");
    // O_TRUNC then write: one upload, no download of the old content.
    let gets = s.remote.gets.load(Ordering::SeqCst);
    write_file(&s.fs, f.ino, b"new").await.unwrap();
    assert_eq!(s.remote.data("/f.txt").unwrap(), b"new");
    assert_eq!(s.remote.gets.load(Ordering::SeqCst), gets);
}

#[tokio::test]
async fn folders_rename_and_delete() {
    let remote = FakeRemote::new();
    remote.add("/d", true, b"");
    remote.add("/d/f", false, b"1");
    let s = setup(remote, "/").await;
    let d = s.fs.lookup(ROOT, "d").await.unwrap();
    assert_eq!(s.fs.rmdir(ROOT, "d").await, Err(FsError::NotEmpty));
    assert_eq!(s.fs.unlink(ROOT, "d").await, Err(FsError::IsDir));
    let e = s.fs.mkdir(ROOT, "e").await.unwrap();
    assert_eq!(s.fs.mkdir(ROOT, "e").await, Err(FsError::Exists));
    s.fs.rename(d.ino, "f", e.ino, "g", false).await.unwrap();
    assert_eq!(s.remote.data("/e/g").unwrap(), b"1");
    assert_eq!(s.remote.data("/d/f"), None);
    s.fs.rmdir(ROOT, "d").await.unwrap();
    assert!(s.remote.data("/d").is_none());
    // Renaming a folder moves what is inside.
    s.fs.rename(ROOT, "e", ROOT, "h", false).await.unwrap();
    let h = s.fs.lookup(ROOT, "h").await.unwrap();
    assert_eq!(h.ino, e.ino);
    assert_eq!(
        read_all(&s.fs, s.fs.lookup(h.ino, "g").await.unwrap().ino).await,
        b"1"
    );
    s.fs.unlink(h.ino, "g").await.unwrap();
    assert!(s.remote.data("/h/g").is_none());
    assert_eq!(
        s.fs.rename(ROOT, "h", h.ino, "x", false).await,
        Err(FsError::Invalid)
    );
}

#[tokio::test]
async fn a_push_notification_shows_new_files() {
    let s = setup(FakeRemote::new(), "/").await;
    assert!(s.fs.readdir(ROOT).await.unwrap().is_empty());
    s.remote.add("/late.txt", false, b"x");
    assert!(
        s.fs.readdir(ROOT).await.unwrap().is_empty(),
        "listing reused"
    );
    s.fs.invalidate_all();
    assert_eq!(s.fs.readdir(ROOT).await.unwrap()[0].name, "late.txt");
}

#[tokio::test]
async fn read_only_mounts_refuse_changes() {
    let remote = FakeRemote::new();
    remote.add("/f", false, b"1");
    let dir = tempfile::tempdir().unwrap();
    let mut opts = MountOptions::new(dir.path().to_owned());
    opts.read_only = true;
    let fs = MountFs::new(remote, opts).await.unwrap();
    let f = fs.lookup(ROOT, "f").await.unwrap();
    assert_eq!(f.perm, 0o444);
    assert_eq!(fs.open(f.ino, true, false).await, Err(FsError::ReadOnly));
    assert_eq!(
        fs.create(ROOT, "g").await.map(|_| ()),
        Err(FsError::ReadOnly)
    );
}

#[tokio::test]
async fn statfs_reports_the_quota() {
    let s = setup(FakeRemote::new(), "/").await;
    let st = s.fs.statfs().await;
    assert_eq!(st.used, 10);
    assert_eq!(st.available, Some(1000));
}

/// Names in the work folder (records included, the lock left out).
fn work_files(s: &Setup) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(s._dir.path().join("work"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != WORK_LOCK)
        .collect();
    names.sort();
    names
}

/// A mount that could not upload its edits (server unreachable) and ended.
async fn unmount_with_pending_edits(s: Setup) -> tempfile::TempDir {
    let failed = s.fs.flush_all().await;
    assert!(!failed.is_empty());
    let Setup { fs, _dir, .. } = s;
    drop(fs);
    _dir
}

#[tokio::test]
async fn edits_an_earlier_mount_could_not_upload_are_sent_by_the_next() {
    let remote = FakeRemote::new();
    remote.add("/f", false, b"old");
    let s = setup(remote.clone(), "/").await;
    let f = s.fs.lookup(ROOT, "f").await.unwrap();
    let base = s.fs.table().get(f.ino).unwrap().etag.clone().unwrap();
    remote.fail_puts.store(true, Ordering::SeqCst);
    assert!(write_file(&s.fs, f.ino, b"edited").await.is_err());
    let created = s.fs.create(ROOT, "new").await;
    let (_, fh) = created.unwrap();
    s.fs.write(fh, 0, b"brand new").await.unwrap();
    assert!(s.fs.release(fh).await.is_err());
    // A copy and its record each.
    assert_eq!(work_files(&s).len(), 4);
    let dir = unmount_with_pending_edits(s).await;
    assert_eq!(remote.data("/f").unwrap(), b"old");
    assert_eq!(remote.data("/new"), None);

    remote.fail_puts.store(false, Ordering::SeqCst);
    remote.puts.lock().unwrap().clear();
    let s = setup_in(remote.clone(), "/", dir).await;
    let mut report = s.fs.resend_pending().await;
    report.uploaded.sort();
    assert_eq!(report.uploaded, ["/f", "/new"]);
    assert!(report.conflicts.is_empty() && report.kept.is_empty());
    assert_eq!(remote.data("/f").unwrap(), b"edited");
    assert_eq!(remote.data("/new").unwrap(), b"brand new");
    let mut puts = remote.puts.lock().unwrap().clone();
    puts.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        puts,
        [
            ("/f".to_owned(), Precondition::IfMatch(base)),
            ("/new".to_owned(), Precondition::IfNoneMatch),
        ]
    );
    assert!(work_files(&s).is_empty());
    // Shown at once by this mount.
    let f = s.fs.lookup(ROOT, "f").await.unwrap();
    assert_eq!(read_all(&s.fs, f.ino).await, b"edited");
    // Nothing left for a third mount.
    assert_eq!(s.fs.resend_pending().await, ResendReport::default());
}

#[tokio::test]
async fn a_pending_edit_of_a_file_changed_since_becomes_a_conflict_copy() {
    let remote = FakeRemote::new();
    remote.add("/d", true, b"");
    remote.add("/d/f", false, b"old");
    let s = setup(remote.clone(), "/").await;
    let d = s.fs.lookup(ROOT, "d").await.unwrap();
    let f = s.fs.lookup(d.ino, "f").await.unwrap();
    remote.fail_puts.store(true, Ordering::SeqCst);
    assert!(write_file(&s.fs, f.ino, b"mine").await.is_err());
    let dir = unmount_with_pending_edits(s).await;

    remote.fail_puts.store(false, Ordering::SeqCst);
    remote.modify("/d/f", b"theirs");
    let s = setup_in(remote.clone(), "/", dir).await;
    let report = s.fs.resend_pending().await;
    assert!(report.uploaded.is_empty() && report.kept.is_empty());
    assert_eq!(report.conflicts.len(), 1);
    let conflict = &report.conflicts[0];
    assert!(
        conflict.starts_with("/d/f (conflicting edit "),
        "{conflict}"
    );
    // Never overwritten.
    assert_eq!(remote.data("/d/f").unwrap(), b"theirs");
    assert_eq!(remote.data(conflict).unwrap(), b"mine");
    assert!(work_files(&s).is_empty());
}

#[tokio::test]
async fn a_pending_edit_still_failing_is_kept_for_the_next_mount() {
    let remote = FakeRemote::new();
    remote.add("/f", false, b"old");
    let s = setup(remote.clone(), "/").await;
    let f = s.fs.lookup(ROOT, "f").await.unwrap();
    remote.fail_puts.store(true, Ordering::SeqCst);
    assert!(write_file(&s.fs, f.ino, b"edited").await.is_err());
    let dir = unmount_with_pending_edits(s).await;

    let s = setup_in(remote.clone(), "/", dir).await;
    let report = s.fs.resend_pending().await;
    assert_eq!(report.kept, ["/f"]);
    assert_eq!(work_files(&s).len(), 2);
    let Setup { fs, _dir: dir, .. } = s;
    drop(fs);

    remote.fail_puts.store(false, Ordering::SeqCst);
    let s = setup_in(remote.clone(), "/", dir).await;
    assert_eq!(s.fs.resend_pending().await.uploaded, ["/f"]);
    assert_eq!(remote.data("/f").unwrap(), b"edited");
    assert!(work_files(&s).is_empty());
}

#[tokio::test]
async fn uploaded_copies_leave_no_record_and_old_copies_are_kept() {
    let remote = FakeRemote::new();
    remote.add("/f", false, b"old");
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    // From a mount before records existed: kept, never sent blindly.
    std::fs::write(work.join("1-2-3"), b"unknown").unwrap();
    // Already uploaded (record says so), and a record without its copy.
    std::fs::write(work.join("1-2-4"), b"sent").unwrap();
    let sent = pending::PendingEdit {
        path: "/f".to_owned(),
        base_etag: None,
        new: false,
        mtime: 0,
        pending: false,
    };
    pending::write(&work.join("1-2-4"), &sent).unwrap();
    pending::write(&work.join("1-2-5"), &sent).unwrap();
    let s = setup_in(remote.clone(), "/", dir).await;
    assert_eq!(s.fs.resend_pending().await, ResendReport::default());
    assert_eq!(work_files(&s), ["1-2-3"]);
    assert!(remote.puts.lock().unwrap().is_empty());

    // An upload that worked leaves nothing behind.
    let f = s.fs.lookup(ROOT, "f").await.unwrap();
    write_file(&s.fs, f.ino, b"new").await.unwrap();
    assert_eq!(work_files(&s), ["1-2-3"]);
}

#[tokio::test]
async fn a_second_mount_of_the_same_cache_leaves_the_first_ones_edits_alone() {
    let remote = FakeRemote::new();
    remote.add("/f", false, b"old");
    let s = setup(remote.clone(), "/").await;
    let f = s.fs.lookup(ROOT, "f").await.unwrap();
    remote.fail_puts.store(true, Ordering::SeqCst);
    let fh = s.fs.open(f.ino, true, true).await.unwrap();
    s.fs.write(fh, 0, b"editing").await.unwrap();
    let mut opts = MountOptions::new(s._dir.path().to_owned());
    opts.remote_root = "/".to_owned();
    let other = MountFs::new(remote.clone(), opts).await.unwrap();
    remote.fail_puts.store(false, Ordering::SeqCst);
    assert_eq!(other.resend_pending().await, ResendReport::default());
    assert_eq!(remote.data("/f").unwrap(), b"old");
    s.fs.release(fh).await.unwrap();
    assert_eq!(remote.data("/f").unwrap(), b"editing");
}

#[tokio::test]
async fn attributes_asked_by_inode_follow_a_push_notification() {
    let remote = FakeRemote::new();
    remote.add("/f", false, b"1");
    for macos in [false, true] {
        remote.modify("/f", b"1");
        let s = setup_with(remote.clone(), "/", tempfile::tempdir().unwrap(), macos).await;
        let ino = s.fs.lookup(ROOT, "f").await.unwrap().ino;
        remote.modify("/f", b"longer");
        assert_eq!(
            s.fs.getattr(ino).await.unwrap().size,
            1,
            "attributes reused"
        );
        s.fs.invalidate_all();
        assert_eq!(s.fs.getattr(ino).await.unwrap().size, 6);
        assert_eq!(read_all(&s.fs, ino).await, b"longer");
    }
}

#[tokio::test]
async fn macos_finds_a_file_deleted_on_the_server_gone_by_its_inode() {
    let remote = FakeRemote::new();
    remote.add("/gone", false, b"1");
    remote.add("/open", false, b"2");
    let s = setup_macos(remote).await;
    let gone = s.fs.lookup(ROOT, "gone").await.unwrap().ino;
    let open = s.fs.lookup(ROOT, "open").await.unwrap().ino;
    let fh = s.fs.open(open, false, false).await.unwrap();
    s.remote.delete("/gone").await.unwrap();
    s.remote.delete("/open").await.unwrap();
    s.fs.invalidate_all();
    assert_eq!(s.fs.getattr(gone).await, Err(FsError::NotFound));
    assert!(s.fs.getattr(open).await.is_ok(), "still open");
    s.fs.release(fh).await.unwrap();
    assert_eq!(s.fs.getattr(open).await, Err(FsError::NotFound));
    // Deleted or replaced through the mount: macOS still asks about it.
    for name in ["a", "b", "c"] {
        s.remote.add(&format!("/{name}"), false, b"3");
    }
    s.fs.invalidate_all();
    let a = s.fs.lookup(ROOT, "a").await.unwrap().ino;
    let c = s.fs.lookup(ROOT, "c").await.unwrap().ino;
    s.fs.unlink(ROOT, "a").await.unwrap();
    s.fs.rename(ROOT, "b", ROOT, "c", false).await.unwrap();
    s.fs.invalidate_all();
    s.fs.readdir(ROOT).await.unwrap();
    assert!(s.fs.getattr(a).await.is_ok());
    assert!(s.fs.getattr(c).await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn macos_uploads_a_new_file_once() {
    let s = setup_macos(FakeRemote::new()).await;
    // Created and closed, then opened to be written.
    let (attr, fh) = s.fs.create(ROOT, "new.txt").await.unwrap();
    s.fs.release(fh).await.unwrap();
    assert!(s.remote.puts.lock().unwrap().is_empty());
    let fh = s.fs.open(attr.ino, true, false).await.unwrap();
    s.fs.write(fh, 0, b"hello").await.unwrap();
    s.fs.flush(fh).await.unwrap();
    s.fs.release(fh).await.unwrap();
    assert_eq!(s.remote.data("/new.txt").unwrap(), b"hello");
    // Emptied by its name, then written.
    s.fs.setattr(attr.ino, None, Some(0), None).await.unwrap();
    let fh = s.fs.open(attr.ino, true, false).await.unwrap();
    s.fs.write(fh, 0, b"again").await.unwrap();
    s.fs.flush(fh).await.unwrap();
    s.fs.release(fh).await.unwrap();
    assert_eq!(s.remote.data("/new.txt").unwrap(), b"again");
    tokio::time::sleep(RETRY_INTERVAL * 2).await;
    assert_eq!(s.remote.puts.lock().unwrap().len(), 2);
    assert!(work_files(&s).is_empty());
    assert_eq!(read_all(&s.fs, attr.ino).await, b"again");
}

#[tokio::test(start_paused = true)]
async fn macos_uploads_an_empty_file_a_moment_later() {
    let s = setup_macos(FakeRemote::new()).await;
    let (_, fh) = s.fs.create(ROOT, "empty").await.unwrap();
    s.fs.release(fh).await.unwrap();
    let (_, fh) = s.fs.create(ROOT, "deleted").await.unwrap();
    s.fs.release(fh).await.unwrap();
    s.fs.unlink(ROOT, "deleted").await.unwrap();
    assert_eq!(s.remote.data("/empty"), None);
    tokio::time::sleep(EMPTY_DELAY * 2).await;
    assert_eq!(s.remote.data("/empty").unwrap(), b"");
    assert_eq!(s.remote.data("/deleted"), None);
    assert!(work_files(&s).is_empty());
    // Not waited for by the unmount.
    let (_, fh) = s.fs.create(ROOT, "last").await.unwrap();
    s.fs.release(fh).await.unwrap();
    assert!(s.fs.flush_all().await.is_empty());
    assert_eq!(s.remote.data("/last").unwrap(), b"");
}

#[tokio::test(start_paused = true)]
async fn macos_metadata_files_stay_on_this_computer() {
    let remote = FakeRemote::new();
    remote.add("/dir", true, b"");
    let s = setup_macos(remote).await;
    for name in [".DS_Store", "._photo.jpg"] {
        let (attr, fh) = s.fs.create(ROOT, name).await.unwrap();
        s.fs.write(fh, 0, b"finder").await.unwrap();
        s.fs.flush(fh).await.unwrap();
        s.fs.release(fh).await.unwrap();
        s.fs.invalidate_all();
        assert_eq!(s.fs.lookup(ROOT, name).await.unwrap().size, 6);
        assert_eq!(read_all(&s.fs, attr.ino).await, b"finder");
    }
    tokio::time::sleep(RETRY_INTERVAL * 2).await;
    assert!(s.remote.puts.lock().unwrap().is_empty());
    // Deleted: its data goes too.
    let before = work_files(&s).len();
    s.fs.unlink(ROOT, "._photo.jpg").await.unwrap();
    assert!(work_files(&s).len() < before);
    // Renamed to an ordinary name: it is a file like any other.
    let (attr, fh) = s.fs.create(ROOT, "._tmp").await.unwrap();
    s.fs.write(fh, 0, b"kept").await.unwrap();
    s.fs.release(fh).await.unwrap();
    s.fs.rename(ROOT, "._tmp", ROOT, "real.txt", false)
        .await
        .unwrap();
    assert_eq!(s.remote.data("/real.txt").unwrap(), b"kept");
    assert_eq!(read_all(&s.fs, attr.ino).await, b"kept");
    // Nothing is left for the next mount.
    assert!(s.fs.flush_all().await.is_empty());
    assert!(work_files(&s).is_empty(), "{:?}", work_files(&s));
    assert_eq!(s.remote.data("/.DS_Store"), None);
}

#[tokio::test]
async fn macos_finds_accents_in_both_forms() {
    const NFC: &str = "\u{e9}t\u{e9}.txt";
    const NFD: &str = "e\u{301}te\u{301}.txt";
    let remote = FakeRemote::new();
    remote.add("/dir", true, b"");
    remote.add(&format!("/dir/{NFD}"), false, b"old Mac");
    let s = setup_macos(remote).await;
    // Created composed, whatever the program wrote.
    let (attr, fh) = s.fs.create(ROOT, NFD).await.unwrap();
    s.fs.write(fh, 0, b"x").await.unwrap();
    s.fs.release(fh).await.unwrap();
    assert!(s.remote.data(&format!("/{NFC}")).is_some());
    for name in [NFC, NFD] {
        assert_eq!(s.fs.lookup(ROOT, name).await.unwrap().ino, attr.ino);
        assert_eq!(s.fs.mkdir(ROOT, name).await, Err(FsError::Exists));
    }
    // A decomposed name on the server keeps it.
    let dir = s.fs.lookup(ROOT, "dir").await.unwrap().ino;
    assert_eq!(s.fs.lookup(dir, NFC).await.unwrap().size, 7);
    s.fs.unlink(dir, NFC).await.unwrap();
    assert_eq!(s.remote.data(&format!("/dir/{NFD}")), None);
    s.fs.unlink(ROOT, NFD).await.unwrap();
    assert_eq!(s.remote.data(&format!("/{NFC}")), None);
}

#[tokio::test]
async fn macos_edits_the_version_the_program_opened() {
    let remote = FakeRemote::new();
    remote.add("/f", false, b"first version");
    let s = setup_macos(remote).await;
    let ino = s.fs.lookup(ROOT, "f").await.unwrap().ino;
    assert_eq!(read_all(&s.fs, ino).await, b"first version");
    let fh = s.fs.open(ino, true, false).await.unwrap();
    s.remote.modify("/f", b"changed on the web");
    s.fs.invalidate_all();
    s.fs.getattr(ino).await.unwrap();
    // What the program wrote before arrives when it closes the file.
    s.fs.write(fh, 0, b"FIRST").await.unwrap();
    s.fs.flush(fh).await.unwrap();
    s.fs.release(fh).await.unwrap();
    assert_eq!(s.remote.data("/f").unwrap(), b"changed on the web");
    let puts: Vec<String> = s
        .remote
        .puts
        .lock()
        .unwrap()
        .iter()
        .map(|p| p.0.clone())
        .collect();
    assert_eq!(puts.len(), 2);
    assert_eq!(s.remote.data(&puts[1]).unwrap(), b"FIRST version");

    // The change is only found out by the download the write needs.
    s.remote.add("/g", false, b"first version");
    s.fs.invalidate_all();
    let ino = s.fs.lookup(ROOT, "g").await.unwrap().ino;
    let fh = s.fs.open(ino, true, false).await.unwrap();
    s.remote.modify("/g", b"changed on the web");
    s.fs.write(fh, 0, b"FIRST").await.unwrap();
    s.fs.flush(fh).await.unwrap();
    s.fs.release(fh).await.unwrap();
    assert_eq!(s.remote.data("/g").unwrap(), b"changed on the web");
    assert_eq!(s.remote.puts.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn an_upload_moves_the_version_of_the_other_handles() {
    let remote = FakeRemote::new();
    remote.add("/f", false, b"1234");
    let s = setup_macos(remote).await;
    let ino = s.fs.lookup(ROOT, "f").await.unwrap().ino;
    let a = s.fs.open(ino, true, false).await.unwrap();
    let b = s.fs.open(ino, true, false).await.unwrap();
    for (fh, data) in [(a, b"a"), (b, b"b"), (a, b"c")] {
        s.fs.write(fh, 0, data).await.unwrap();
        s.fs.flush(fh).await.unwrap();
    }
    s.fs.release(a).await.unwrap();
    s.fs.release(b).await.unwrap();
    assert_eq!(s.remote.data("/f").unwrap(), b"c234");
    assert_eq!(
        s.fs.readdir(ROOT).await.unwrap().len(),
        1,
        "no conflict copy"
    );
}

#[tokio::test]
async fn a_file_deleted_or_replaced_while_open_can_still_be_read() {
    let remote = FakeRemote::new();
    for name in ["a", "b", "c"] {
        remote.add(&format!("/{name}"), false, name.as_bytes());
    }
    let s = setup(remote, "/").await;
    let mut open = Vec::new();
    for name in ["a", "c"] {
        let ino = s.fs.lookup(ROOT, name).await.unwrap().ino;
        open.push((name, s.fs.open(ino, false, false).await.unwrap()));
    }
    s.fs.unlink(ROOT, "a").await.unwrap();
    s.fs.rename(ROOT, "b", ROOT, "c", false).await.unwrap();
    for (name, fh) in open {
        assert_eq!(s.fs.read(fh, 0, 10).await.unwrap(), name.as_bytes());
        s.fs.release(fh).await.unwrap();
    }
}

#[tokio::test]
async fn the_change_time_follows_every_change() {
    let remote = FakeRemote::new();
    remote.add("/f", false, b"1");
    let s = setup(remote, "/").await;
    let f = s.fs.lookup(ROOT, "f").await.unwrap();
    let root = s.fs.getattr(ROOT).await.unwrap().ctime;
    s.fs.invalidate_all();
    s.fs.readdir(ROOT).await.unwrap();
    assert_eq!(s.fs.getattr(f.ino).await.unwrap(), f, "nothing changed");
    // Same size, same second.
    s.remote.modify("/f", b"2");
    s.fs.invalidate_all();
    s.fs.readdir(ROOT).await.unwrap();
    assert!(s.fs.getattr(f.ino).await.unwrap().ctime > f.ctime);
    // A folder changes with its entries.
    let (_, fh) = s.fs.create(ROOT, "g").await.unwrap();
    s.fs.release(fh).await.unwrap();
    let created = s.fs.getattr(ROOT).await.unwrap().ctime;
    assert!(created > root);
    s.fs.rename(ROOT, "g", ROOT, "h", false).await.unwrap();
    let renamed = s.fs.getattr(ROOT).await.unwrap().ctime;
    assert!(renamed > created);
    s.fs.unlink(ROOT, "h").await.unwrap();
    assert!(s.fs.getattr(ROOT).await.unwrap().ctime > renamed);
}

#[tokio::test]
async fn the_marks_of_a_listing_follow_the_server() {
    let remote = FakeRemote::new();
    remote.add("/dir", true, b"");
    remote.add("/f", false, b"1");
    let s = setup_macos(remote).await;
    assert_eq!(s.fs.listing_marks(ROOT), None);
    s.fs.readdir(ROOT).await.unwrap();
    let first = s.fs.listing_marks(ROOT).unwrap();
    assert_eq!(first.len(), 2);
    // Not on the server.
    let (_, fh) = s.fs.create(ROOT, ".DS_Store").await.unwrap();
    s.fs.release(fh).await.unwrap();
    assert_eq!(s.fs.listing_marks(ROOT).unwrap(), first);
    // Uploaded from here: the next listing shows the same mark.
    let (new, fh) = s.fs.create(ROOT, "new").await.unwrap();
    s.fs.write(fh, 0, b"x").await.unwrap();
    s.fs.release(fh).await.unwrap();
    assert_eq!(s.fs.place(new.ino), Some((ROOT, "new".to_owned())));
    let uploaded = s.fs.mark_of(ROOT, "new").unwrap();
    s.remote.modify("/f", b"2");
    s.remote.add("/dir/below", false, b"3");
    s.fs.server_changed();
    s.fs.next_server_change().await;
    s.fs.readdir(ROOT).await.unwrap();
    let then = s.fs.listing_marks(ROOT).unwrap();
    assert_eq!(then["new"], uploaded);
    assert_eq!(then["dir"], first["dir"]);
    assert_ne!(then["f"], first["f"]);
}
