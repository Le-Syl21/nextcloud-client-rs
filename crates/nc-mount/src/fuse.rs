// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The FUSE backend (Linux; macOS through fuser's NFS backend, which serves
//! the same requests to macOS's own NFS client: nothing to install), on
//! fuser's async API: every request runs as a task of the mount's Tokio
//! runtime and calls [`MountFs`].

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use fuser::asynchronous::{
    AsyncAdapter, AsyncFilesystem, AttrResponse, DirEntList, DirEntListBuilder, EntryResponse,
    OpenResponse, ReadResponse, RequestContext, Result, StatfsResponse, WriteData,
};
use fuser::{
    Config, Errno, FileAttr, FileHandle, FileType, FopenFlags, Forget, Generation, INodeNo,
    InitFlags, KernelConfig, LockOwner, Mode, MountOption, OpenAccMode, OpenFlags, Owner,
    RenameFlags, SecurityContext, SessionACL, SetAttr, TimeOrNow, WriteFlags,
};

use crate::fs::{Attr, DirEntry, FsError, KERNEL_TTL, MountFs};
use crate::inode::Kind;

const LOG: &str = "nc_mount::fuse";
const BLOCK: u32 = 4096;

// `renameat2` flags on Linux, `renamex_np` flags on macOS: same meaning,
// different names in fuser.
#[cfg(target_os = "linux")]
const RENAME_EXCHANGE: RenameFlags = RenameFlags::RENAME_EXCHANGE;
#[cfg(target_os = "linux")]
const RENAME_NOREPLACE: RenameFlags = RenameFlags::RENAME_NOREPLACE;
#[cfg(target_os = "macos")]
const RENAME_EXCHANGE: RenameFlags = RenameFlags::RENAME_SWAP;
#[cfg(target_os = "macos")]
const RENAME_NOREPLACE: RenameFlags = RenameFlags::RENAME_EXCL;

fn errno(e: FsError) -> Errno {
    match e {
        FsError::NotFound => Errno::ENOENT,
        FsError::Exists => Errno::EEXIST,
        FsError::NotEmpty => Errno::ENOTEMPTY,
        FsError::IsDir => Errno::EISDIR,
        FsError::NotDir => Errno::ENOTDIR,
        FsError::Access => Errno::EACCES,
        FsError::ReadOnly => Errno::EROFS,
        FsError::NoSpace => Errno::ENOSPC,
        FsError::NameTooLong => Errno::ENAMETOOLONG,
        FsError::Invalid => Errno::EINVAL,
        FsError::BadHandle => Errno::EBADF,
        FsError::Io => Errno::EIO,
    }
}

fn name_str(name: &OsStr) -> Result<&str> {
    name.to_str().ok_or(Errno::EINVAL)
}

pub struct FuseFs {
    fs: Arc<MountFs>,
    uid: u32,
    gid: u32,
    dirs: Mutex<HashMap<u64, DirSnapshot>>,
    next_dir: AtomicU64,
    #[cfg(target_os = "macos")]
    finder: Arc<crate::finder::Finder>,
}

/// What an open folder lists.
struct DirSnapshot {
    entries: Vec<DirEntry>,
    /// Read from its start already: the next read from there is another
    /// listing (`rewinddir`).
    read: bool,
}

impl FuseFs {
    /// The files are shown as owned by `uid:gid` (the mounting user).
    pub fn new(fs: Arc<MountFs>, uid: u32, gid: u32) -> Self {
        Self {
            #[cfg(target_os = "macos")]
            finder: crate::finder::Finder::new(fs.clone()),
            fs,
            uid,
            gid,
            dirs: Mutex::new(HashMap::new()),
            next_dir: AtomicU64::new(1),
        }
    }

    fn file_attr(&self, a: &Attr) -> FileAttr {
        FileAttr {
            ino: INodeNo(a.ino),
            size: a.size,
            blocks: a.size.div_ceil(512),
            atime: a.mtime,
            mtime: a.mtime,
            ctime: if cfg!(target_os = "macos") {
                a.ctime
            } else {
                a.mtime
            },
            crtime: a.mtime,
            kind: match a.kind {
                Kind::Dir => FileType::Directory,
                Kind::File => FileType::RegularFile,
            },
            perm: a.perm,
            nlink: if a.kind == Kind::Dir { 2 } else { 1 },
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            blksize: BLOCK,
            flags: 0,
        }
    }

    fn entry(&self, a: &Attr) -> EntryResponse {
        EntryResponse::new(KERNEL_TTL, KERNEL_TTL, self.file_attr(a), Generation(0))
    }

    fn attr(&self, a: &Attr) -> AttrResponse {
        AttrResponse::new(KERNEL_TTL, self.file_attr(a))
    }

    /// The program that did it knows: Finder is not told of this change.
    fn done_here(&self, ino: u64) {
        #[cfg(target_os = "macos")]
        self.finder.done_here(ino);
        let _ = ino;
    }

    /// The same by its name, there or gone.
    fn changed_here(&self, dir: INodeNo, name: &str) {
        #[cfg(target_os = "macos")]
        self.finder.changed_here(dir.0, name);
        let _ = (dir, name);
    }
}

fn time_of(t: TimeOrNow) -> SystemTime {
    match t {
        TimeOrNow::SpecificTime(t) => t,
        TimeOrNow::Now => SystemTime::now(),
    }
}

impl AsyncFilesystem for FuseFs {
    async fn init(&self, config: &mut KernelConfig) -> std::io::Result<()> {
        // O_TRUNC comes with the open, not as a separate truncation that
        // would upload an empty version first.
        let _ = config.add_capabilities(InitFlags::FUSE_ATOMIC_O_TRUNC);
        Ok(())
    }

    async fn destroy(&self) {
        let failed = self.fs.flush_all().await;
        for p in failed {
            log::error!(target: LOG, "Not uploaded, kept in {}", p.display());
        }
    }

    async fn lookup(
        &self,
        _context: &RequestContext,
        parent: INodeNo,
        name: &OsStr,
    ) -> Result<EntryResponse> {
        let a = self
            .fs
            .lookup(parent.0, name_str(name)?)
            .await
            .map_err(errno)?;
        Ok(self.entry(&a))
    }

    async fn forget(&self, forgets: &[Forget]) {
        for f in forgets {
            self.fs.forget(f.ino().0, f.nlookup());
        }
    }

    async fn getattr(
        &self,
        _context: &RequestContext,
        ino: INodeNo,
        _file_handle: Option<FileHandle>,
    ) -> Result<AttrResponse> {
        let a = self.fs.getattr(ino.0).await.map_err(errno)?;
        Ok(self.attr(&a))
    }

    async fn setattr(
        &self,
        _context: &RequestContext,
        ino: INodeNo,
        changes: SetAttr,
        file_handle: Option<FileHandle>,
        _kill_suid_gid: bool,
    ) -> Result<AttrResponse> {
        // Owner and mode changes are accepted and ignored: the server has
        // no such thing, and refusing them breaks `cp -p` and the like.
        let a = self
            .fs
            .setattr(
                ino.0,
                file_handle.map(|f| f.0),
                changes.size,
                changes.mtime.map(time_of),
            )
            .await
            .map_err(errno)?;
        self.done_here(a.ino);
        Ok(self.attr(&a))
    }

    async fn open(
        &self,
        _context: &RequestContext,
        ino: INodeNo,
        flags: OpenFlags,
        _kill_suid_gid: bool,
    ) -> Result<OpenResponse> {
        let write = flags.acc_mode() != OpenAccMode::O_RDONLY;
        let truncate = flags.0 & libc::O_TRUNC != 0;
        let fh = self.fs.open(ino.0, write, truncate).await.map_err(errno)?;
        Ok(OpenResponse::new(FileHandle(fh), FopenFlags::empty()))
    }

    async fn read(
        &self,
        _context: &RequestContext,
        _ino: INodeNo,
        file_handle: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
    ) -> Result<ReadResponse> {
        let data = self
            .fs
            .read(file_handle.0, offset, size)
            .await
            .map_err(errno)?;
        Ok(ReadResponse::new(data))
    }

    async fn write(
        &self,
        _context: &RequestContext,
        _ino: INodeNo,
        file_handle: FileHandle,
        offset: u64,
        data: WriteData,
        _write_flags: WriteFlags,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
    ) -> Result<u32> {
        self.fs
            .write(file_handle.0, offset, &data)
            .await
            .map_err(errno)
    }

    async fn flush(
        &self,
        _context: &RequestContext,
        ino: INodeNo,
        file_handle: FileHandle,
        _lock_owner: LockOwner,
    ) -> Result<()> {
        self.fs.flush(file_handle.0).await.map_err(errno)?;
        self.done_here(ino.0);
        Ok(())
    }

    async fn fsync(
        &self,
        _context: &RequestContext,
        ino: INodeNo,
        file_handle: FileHandle,
        _datasync: bool,
    ) -> Result<()> {
        self.fs.fsync(file_handle.0).await.map_err(errno)?;
        self.done_here(ino.0);
        Ok(())
    }

    async fn release(
        &self,
        ino: INodeNo,
        file_handle: FileHandle,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        _flush: bool,
    ) -> Result<()> {
        self.fs.release(file_handle.0).await.map_err(errno)?;
        self.done_here(ino.0);
        Ok(())
    }

    async fn opendir(
        &self,
        _context: &RequestContext,
        ino: INodeNo,
        _flags: OpenFlags,
    ) -> Result<OpenResponse> {
        // A snapshot, so that a listing read in several requests is
        // consistent.
        let entries = self.fs.readdir(ino.0).await.map_err(errno)?;
        let fh = self.next_dir.fetch_add(1, Ordering::SeqCst);
        self.dirs.lock().expect("dirs").insert(
            fh,
            DirSnapshot {
                entries,
                read: false,
            },
        );
        Ok(OpenResponse::new(FileHandle(fh), FopenFlags::empty()))
    }

    async fn readdir(
        &self,
        _context: &RequestContext,
        ino: INodeNo,
        file_handle: FileHandle,
        offset: u64,
        mut builder: DirEntListBuilder,
    ) -> Result<DirEntList> {
        let again = offset == 0
            && self
                .dirs
                .lock()
                .expect("dirs")
                .get(&file_handle.0)
                .is_some_and(|d| d.read);
        let fresh = if again {
            Some(self.fs.readdir(ino.0).await.map_err(errno)?)
        } else {
            None
        };
        let mut dirs = self.dirs.lock().expect("dirs");
        let dir = dirs.get_mut(&file_handle.0).ok_or(Errno::EBADF)?;
        if let Some(entries) = fresh {
            dir.entries = entries;
        }
        dir.read = true;
        #[cfg(target_os = "macos")]
        if offset == 0 {
            self.finder.listed(ino.0);
        }
        let entries = &dir.entries;
        let dots = [(".", ino.0), ("..", ino.0)];
        let all = dots
            .iter()
            .map(|(n, i)| (*n, *i, FileType::Directory))
            .chain(entries.iter().map(|e| {
                let kind = match e.kind {
                    Kind::Dir => FileType::Directory,
                    Kind::File => FileType::RegularFile,
                };
                (e.name.as_str(), e.ino, kind)
            }));
        for (i, (name, child, kind)) in all.enumerate().skip(offset as usize) {
            if builder
                .add((i + 1) as u64, name, INodeNo(child), kind)
                .is_err()
            {
                break;
            }
        }
        Ok(builder.build())
    }

    async fn releasedir(
        &self,
        _ino: INodeNo,
        file_handle: FileHandle,
        _flags: OpenFlags,
    ) -> Result<()> {
        self.dirs.lock().expect("dirs").remove(&file_handle.0);
        Ok(())
    }

    async fn create(
        &self,
        _context: &RequestContext,
        parent: INodeNo,
        name: &OsStr,
        _mode: Mode,
        _umask: Mode,
        _flags: OpenFlags,
        _kill_suid_gid: bool,
        _owner: Owner,
        _security_contexts: &[SecurityContext<'_>],
    ) -> Result<(EntryResponse, OpenResponse)> {
        let (a, fh) = self
            .fs
            .create(parent.0, name_str(name)?)
            .await
            .map_err(errno)?;
        Ok((
            self.entry(&a),
            OpenResponse::new(FileHandle(fh), FopenFlags::empty()),
        ))
    }

    async fn mkdir(
        &self,
        _context: &RequestContext,
        parent: INodeNo,
        name: &OsStr,
        _mode: Mode,
        _umask: Mode,
        _owner: Owner,
        _security_contexts: &[SecurityContext<'_>],
    ) -> Result<EntryResponse> {
        let a = self
            .fs
            .mkdir(parent.0, name_str(name)?)
            .await
            .map_err(errno)?;
        self.done_here(a.ino);
        Ok(self.entry(&a))
    }

    async fn unlink(&self, _context: &RequestContext, parent: INodeNo, name: &OsStr) -> Result<()> {
        self.fs
            .unlink(parent.0, name_str(name)?)
            .await
            .map_err(errno)?;
        self.changed_here(parent, name_str(name)?);
        Ok(())
    }

    async fn rmdir(&self, _context: &RequestContext, parent: INodeNo, name: &OsStr) -> Result<()> {
        self.fs
            .rmdir(parent.0, name_str(name)?)
            .await
            .map_err(errno)?;
        self.changed_here(parent, name_str(name)?);
        Ok(())
    }

    async fn rename(
        &self,
        _context: &RequestContext,
        parent: INodeNo,
        name: &OsStr,
        new_parent: INodeNo,
        new_name: &OsStr,
        flags: RenameFlags,
        _owner: Option<Owner>,
    ) -> Result<()> {
        if flags.contains(RENAME_EXCHANGE) {
            return Err(Errno::EINVAL);
        }
        self.fs
            .rename(
                parent.0,
                name_str(name)?,
                new_parent.0,
                name_str(new_name)?,
                flags.contains(RENAME_NOREPLACE),
            )
            .await
            .map_err(errno)?;
        self.changed_here(parent, name_str(name)?);
        self.changed_here(new_parent, name_str(new_name)?);
        Ok(())
    }

    /// Locks between programs of this computer: left to the system.
    #[cfg(target_os = "macos")]
    async fn setlk(
        &self,
        _context: &RequestContext,
        _ino: INodeNo,
        _file_handle: FileHandle,
        _lock_owner: LockOwner,
        _start: u64,
        _end: u64,
        _lock_type: fuser::LockType,
        _pid: u32,
        _non_blocking: bool,
    ) -> Result<()> {
        Err(Errno::ENOSYS)
    }

    /// The NFS client of macOS asks, and checks no permission itself.
    #[cfg(target_os = "macos")]
    async fn access(
        &self,
        _context: &RequestContext,
        ino: INodeNo,
        mask: fuser::AccessFlags,
    ) -> Result<()> {
        let a = self.fs.getattr(ino.0).await.map_err(errno)?;
        if mask.contains(fuser::AccessFlags::W_OK) && a.perm & 0o200 == 0 {
            return Err(Errno::EACCES);
        }
        Ok(())
    }

    async fn statfs(&self, _context: &RequestContext, _ino: INodeNo) -> Result<StatfsResponse> {
        let s = self.fs.statfs().await;
        let blocks = |b: u64| b / u64::from(BLOCK);
        // Unlimited quota: report the space used plus a large free space,
        // so that tools checking for room do not refuse to copy.
        let avail = s.available.unwrap_or(1 << 50);
        let mut r = StatfsResponse::default();
        r.blocks = blocks(s.used + avail);
        r.bfree = blocks(avail);
        r.bavail = blocks(avail);
        r.files = 1 << 32;
        r.ffree = 1 << 31;
        r.bsize = BLOCK;
        r.frsize = BLOCK;
        r.namelen = 255;
        Ok(r)
    }
}

/// Mounts `fs` on `mountpoint` and serves it until it is unmounted, or
/// until Ctrl-C / SIGTERM (then edits are uploaded and it is unmounted).
pub fn serve(
    rt: &tokio::runtime::Runtime,
    fs: Arc<MountFs>,
    mountpoint: &Path,
    allow_other: bool,
) -> std::result::Result<(), String> {
    if allow_other && cfg!(target_os = "macos") {
        // Nothing would check the permissions of the other users there.
        return Err("--allow-other is not available on macOS".to_owned());
    }
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::FSName("nextcloud".to_owned()),
        MountOption::Subtype("ncsync".to_owned()),
        MountOption::NoDev,
        MountOption::NoSuid,
        // Linux: the kernel checks the permissions reported. macOS: the
        // mount goes when this process does, however it ends.
        if cfg!(target_os = "macos") {
            MountOption::AutoUnmount
        } else {
            MountOption::DefaultPermissions
        },
    ];
    if fs.options().read_only {
        config.mount_options.push(MountOption::RO);
    }
    if allow_other {
        config.acl = SessionACL::All;
    }
    config.n_threads = Some(4);
    // The mounting user: the owner of the cache it just created.
    let (uid, gid) = {
        use std::os::unix::fs::MetadataExt as _;
        let m = std::fs::metadata(&fs.options().cache_dir).map_err(|e| e.to_string())?;
        (m.uid(), m.gid())
    };
    let fuse_fs = FuseFs::new(fs.clone(), uid, gid);
    #[cfg(target_os = "macos")]
    let finder = {
        let mountpoint = std::path::absolute(mountpoint).map_err(|e| e.to_string())?;
        rt.spawn(fuse_fs.finder.clone().run(mountpoint))
    };
    let adapter = AsyncAdapter::with_runtime(fuse_fs, rt.handle().clone());
    let mut session = fuser::Session::new(adapter, mountpoint, &config)
        .map_err(|e| format!("Cannot mount on {}: {e}", mountpoint.display()))?;
    let mut unmounter = session.unmount_callable();
    let (done_tx, mut done_rx) = tokio::sync::oneshot::channel();
    let thread = std::thread::Builder::new()
        .name("fuse-session".to_owned())
        .spawn(move || {
            let r = session.run();
            let _ = done_tx.send(r);
        })
        .map_err(|e| e.to_string())?;
    log::info!(target: LOG, "Mounted on {}", mountpoint.display());
    let result = rt.block_on(async {
        #[cfg(unix)]
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .map_err(|e| e.to_string())?;
        loop {
            tokio::select! {
                r = &mut done_rx => {
                    return r.map_err(|e| e.to_string())?.map_err(|e| e.to_string());
                }
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            eprintln!("Uploading the edits not sent yet, then unmounting…");
            for p in fs.flush_all().await {
                eprintln!("Not uploaded, kept in {}", p.display());
            }
            match unmounter.unmount() {
                Ok(()) => {
                    return match (&mut done_rx).await {
                        Ok(r) => r.map_err(|e| e.to_string()),
                        Err(e) => Err(e.to_string()),
                    };
                }
                Err(e) => eprintln!(
                    "Cannot unmount {} ({e}): close the files open there, then press Ctrl-C again",
                    mountpoint.display()
                ),
            }
        }
    });
    let _ = thread.join();
    #[cfg(target_os = "macos")]
    finder.abort();
    result
}
