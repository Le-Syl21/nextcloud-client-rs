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
            permissions: if n.dir { "RGDNVCK" } else { "RGDNVW" }.to_owned(),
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
    let dir = tempfile::tempdir().unwrap();
    let mut opts = MountOptions::new(dir.path().to_owned());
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
        .filter(|p| p.starts_with("/f (conflicted copy "))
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
