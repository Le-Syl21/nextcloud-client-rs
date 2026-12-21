// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The Windows backend, on WinFsp (<https://winfsp.dev>): its dispatcher
//! threads call [`WinFs`], which blocks on [`MountFs`] through the mount's
//! Tokio runtime (the dispatcher threads are not runtime threads).
//!
//! WinFsp names files by path where FUSE uses inode numbers: each request
//! walks the path from the root with [`MountFs::lookup`]. Windows programs
//! expect names to ignore case and Nextcloud keeps them case-sensitive: an
//! exact match wins, else a single match that differs by case only.
//!
//! Names Windows cannot hold (`a:b`, `CON`, a trailing dot…) are shown
//! with look-alike characters and turned back on every path Windows sends
//! (see [`crate::winname`]).
//!
//! `winfsp-x64.dll` is delay-loaded (see `build.rs`): ncsync starts without
//! WinFsp, and only `ncsync mount` needs it.

use std::collections::HashSet;
use std::ffi::c_void;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use winfsp::constants::FspCleanupFlags;
use winfsp::filesystem::{
    DirBuffer, DirInfo, DirMarker, FileInfo, FileSecurity, FileSystemContext,
    ModificationDescriptor, OpenFileInfo, VolumeInfo, WideNameInfo,
};
use winfsp::host::{FileSystemHost, VolumeParams};
use winfsp::{FspError, U16CStr};

use crate::fs::{Attr, FsError, MountFs};
use crate::inode::{Kind, ROOT};
use crate::winname;

const LOG: &str = "nc_mount::winfsp";
const BLOCK: u64 = 4096;
/// Free space shown when the server has no quota.
const UNLIMITED: u64 = 1 << 50;

// NTSTATUS values (ntstatus.h).
const STATUS_INVALID_HANDLE: u32 = 0xC000_0008;
const STATUS_INVALID_PARAMETER: u32 = 0xC000_000D;
const STATUS_END_OF_FILE: u32 = 0xC000_0011;
const STATUS_ACCESS_DENIED: u32 = 0xC000_0022;
const STATUS_OBJECT_NAME_INVALID: u32 = 0xC000_0033;
const STATUS_OBJECT_NAME_NOT_FOUND: u32 = 0xC000_0034;
const STATUS_OBJECT_NAME_COLLISION: u32 = 0xC000_0035;
const STATUS_OBJECT_PATH_NOT_FOUND: u32 = 0xC000_003A;
const STATUS_DISK_FULL: u32 = 0xC000_007F;
const STATUS_BUFFER_OVERFLOW: u32 = 0x8000_0005;
const STATUS_MEDIA_WRITE_PROTECTED: u32 = 0xC000_00A2;
const STATUS_FILE_IS_A_DIRECTORY: u32 = 0xC000_00BA;
const STATUS_UNEXPECTED_IO_ERROR: u32 = 0xC000_00E9;
const STATUS_DIRECTORY_NOT_EMPTY: u32 = 0xC000_0101;
const STATUS_NOT_A_DIRECTORY: u32 = 0xC000_0103;
const STATUS_NAME_TOO_LONG: u32 = 0xC000_0106;

// winnt.h
const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
const FILE_DIRECTORY_FILE: u32 = 0x1;
const FILE_WRITE_DATA: u32 = 0x2;
const FILE_APPEND_DATA: u32 = 0x4;

/// Full access for everyone: the server decides what may change (its
/// permissions show as the read-only attribute and as refusals).
const SDDL: &str = "O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;WD)";

fn status(code: u32) -> FspError {
    FspError::NTSTATUS(code as i32)
}

fn nt(e: FsError) -> FspError {
    status(match e {
        FsError::NotFound => STATUS_OBJECT_NAME_NOT_FOUND,
        FsError::Exists => STATUS_OBJECT_NAME_COLLISION,
        FsError::NotEmpty => STATUS_DIRECTORY_NOT_EMPTY,
        FsError::IsDir => STATUS_FILE_IS_A_DIRECTORY,
        FsError::NotDir => STATUS_NOT_A_DIRECTORY,
        FsError::Access => STATUS_ACCESS_DENIED,
        FsError::ReadOnly => STATUS_MEDIA_WRITE_PROTECTED,
        FsError::NoSpace => STATUS_DISK_FULL,
        FsError::NameTooLong => STATUS_NAME_TOO_LONG,
        FsError::Invalid => STATUS_INVALID_PARAMETER,
        FsError::BadHandle => STATUS_INVALID_HANDLE,
        FsError::Io => STATUS_UNEXPECTED_IO_ERROR,
    })
}

type Result<T> = std::result::Result<T, FspError>;

/// 100 ns ticks since 1601-01-01 (FILETIME).
const FILETIME_UNIX_EPOCH: u64 = 11_644_473_600 * 10_000_000;

fn filetime(t: SystemTime) -> u64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => FILETIME_UNIX_EPOCH + d.as_secs() * 10_000_000 + u64::from(d.subsec_nanos() / 100),
        Err(_) => FILETIME_UNIX_EPOCH,
    }
}

fn from_filetime(ft: u64) -> SystemTime {
    let ticks = ft.saturating_sub(FILETIME_UNIX_EPOCH);
    UNIX_EPOCH + Duration::new(ticks / 10_000_000, (ticks % 10_000_000) as u32 * 100)
}

fn fill(info: &mut FileInfo, a: &Attr) {
    info.file_attributes = match a.kind {
        Kind::Dir => FILE_ATTRIBUTE_DIRECTORY,
        Kind::File if a.perm & 0o200 == 0 => FILE_ATTRIBUTE_READONLY,
        Kind::File => FILE_ATTRIBUTE_NORMAL,
    };
    info.reparse_tag = 0;
    info.file_size = if a.kind == Kind::Dir { 0 } else { a.size };
    info.allocation_size = info.file_size.div_ceil(BLOCK) * BLOCK;
    let t = filetime(a.mtime);
    info.creation_time = t;
    info.last_access_time = t;
    info.last_write_time = t;
    info.change_time = t;
    info.index_number = a.ino;
    info.hard_links = 0;
    info.ea_size = 0;
}

/// `\a\b\c` → `["a", "b", "c"]`, as the server names them.
fn components(path: &U16CStr) -> Result<Vec<String>> {
    let s = path
        .to_string()
        .map_err(|_| status(STATUS_OBJECT_NAME_INVALID))?;
    Ok(s.split('\\')
        .filter(|c| !c.is_empty())
        .map(winname::from_windows)
        .collect())
}

/// The longest name a Windows folder listing can hold, in UTF-16 units.
const MAX_NAME: usize = 255;

/// An open file or folder.
pub struct Handle {
    ino: u64,
    kind: Kind,
    /// The [`MountFs`] handle of a file.
    fh: Option<u64>,
    /// Opened for writing (a write open the server refuses falls back to a
    /// read-only one: Explorer asks for everything it may get).
    writable: bool,
    dir: DirBuffer,
}

/// What a path names: its folder and its attributes. The root has no
/// folder.
struct Found {
    parent: u64,
    attr: Attr,
}

pub struct WinFs {
    fs: Arc<MountFs>,
    rt: tokio::runtime::Handle,
    security: Vec<u8>,
    /// The names left out of listings, logged once each.
    too_long: Mutex<HashSet<String>>,
}

impl WinFs {
    pub fn new(fs: Arc<MountFs>, rt: tokio::runtime::Handle) -> std::result::Result<Self, String> {
        Ok(Self {
            fs,
            rt,
            security: nc_platform::windows::security_descriptor_from_sddl(SDDL)
                .map_err(|e| format!("Cannot build the security descriptor: {e}"))?,
            too_long: Mutex::new(HashSet::new()),
        })
    }

    fn block<F: Future>(&self, f: F) -> F::Output {
        self.rt.block_on(f)
    }

    /// `name` in `dir`: an exact match, else the only one that differs by
    /// case. Takes a lookup reference on the result (see `forget`).
    fn lookup(&self, dir: u64, name: &str) -> std::result::Result<(String, Attr), FsError> {
        match self.block(self.fs.lookup(dir, name)) {
            Ok(a) => Ok((name.to_owned(), a)),
            Err(FsError::NotFound) => {
                let entries = self.block(self.fs.readdir(dir))?;
                let mut matches = entries
                    .iter()
                    .filter(|e| e.name.to_lowercase() == name.to_lowercase());
                match (matches.next(), matches.next()) {
                    (Some(e), None) => {
                        let real = e.name.clone();
                        let a = self.block(self.fs.lookup(dir, &real))?;
                        Ok((real, a))
                    }
                    _ => Err(FsError::NotFound),
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Walks `components` from the root. The result keeps one lookup
    /// reference (none for the root); the folders on the way keep none.
    fn walk(&self, components: &[String]) -> Result<Found> {
        let mut found = Found {
            parent: 0,
            attr: self.block(self.fs.getattr(ROOT)).map_err(nt)?,
        };
        for (i, c) in components.iter().enumerate() {
            let last = i + 1 == components.len();
            let dir = found.attr.ino;
            self.release(&found);
            if found.attr.kind != Kind::Dir {
                return Err(status(STATUS_OBJECT_PATH_NOT_FOUND));
            }
            let (_, attr) = self.lookup(dir, c).map_err(|e| match e {
                FsError::NotFound if !last => status(STATUS_OBJECT_PATH_NOT_FOUND),
                e => nt(e),
            })?;
            found = Found { parent: dir, attr };
        }
        Ok(found)
    }

    fn resolve(&self, path: &U16CStr) -> Result<Found> {
        self.walk(&components(path)?)
    }

    /// Releases the lookup reference `walk` took.
    fn release(&self, found: &Found) {
        if found.parent != 0 {
            self.fs.forget(found.attr.ino, 1);
        }
    }

    /// The folder of `path` (with no lookup reference kept) and its last
    /// name as given.
    fn parent_of(&self, path: &U16CStr) -> Result<(u64, String)> {
        let mut c = components(path)?;
        let name = c.pop().ok_or(status(STATUS_OBJECT_NAME_INVALID))?;
        let dir = self.walk(&c).map_err(|e| {
            if e.to_ntstatus() == STATUS_OBJECT_NAME_NOT_FOUND as i32 {
                status(STATUS_OBJECT_PATH_NOT_FOUND)
            } else {
                e
            }
        })?;
        self.release(&dir);
        if dir.attr.kind != Kind::Dir {
            return Err(status(STATUS_OBJECT_PATH_NOT_FOUND));
        }
        Ok((dir.attr.ino, name))
    }

    fn info(&self, h: &Handle, info: &mut FileInfo) -> Result<()> {
        let a = self.block(self.fs.getattr(h.ino)).map_err(nt)?;
        fill(info, &a);
        Ok(())
    }

    fn copy_security(&self, out: Option<&mut [c_void]>) -> Result<u64> {
        if let Some(out) = out
            && !nc_platform::windows::copy_to_void_buffer(out, &self.security)
        {
            return Err(status(STATUS_BUFFER_OVERFLOW));
        }
        Ok(self.security.len() as u64)
    }

    fn open_found(&self, found: Found, write: bool) -> Result<Handle> {
        let ino = found.attr.ino;
        let mut handle = Handle {
            ino,
            kind: found.attr.kind,
            fh: None,
            writable: false,
            dir: DirBuffer::new(),
        };
        if found.attr.kind == Kind::File {
            let opened = match self.block(self.fs.open(ino, write, false)) {
                Ok(fh) => Ok((fh, write)),
                Err(FsError::Access | FsError::ReadOnly) if write => self
                    .block(self.fs.open(ino, false, false))
                    .map(|fh| (fh, false)),
                Err(e) => Err(e),
            };
            match opened {
                Ok((fh, w)) => {
                    handle.fh = Some(fh);
                    handle.writable = w;
                }
                Err(e) => {
                    self.release(&found);
                    return Err(nt(e));
                }
            }
        }
        Ok(handle)
    }

    fn too_long_name(&self, name: &str) {
        if self.too_long.lock().expect("names").insert(name.to_owned()) {
            log::warn!(
                target: LOG,
                "{name:?} is longer than Windows allows ({MAX_NAME} characters): not shown"
            );
        }
    }

    fn set_size(&self, h: &Handle, size: u64) -> Result<()> {
        let fh = h.fh.filter(|_| h.writable);
        self.block(self.fs.setattr(h.ino, fh, Some(size), None))
            .map_err(nt)?;
        Ok(())
    }
}

fn write_requested(access: u32) -> bool {
    access & (FILE_WRITE_DATA | FILE_APPEND_DATA) != 0
}

impl FileSystemContext for WinFs {
    type FileContext = Handle;

    fn get_security_by_name(
        &self,
        file_name: &U16CStr,
        security_descriptor: Option<&mut [c_void]>,
        _reparse_point_resolver: impl FnOnce(&U16CStr) -> Option<FileSecurity>,
    ) -> Result<FileSecurity> {
        let found = self.resolve(file_name)?;
        self.release(&found);
        let mut info = FileInfo::default();
        fill(&mut info, &found.attr);
        Ok(FileSecurity {
            reparse: false,
            sz_security_descriptor: self.copy_security(security_descriptor)?,
            attributes: info.file_attributes,
        })
    }

    fn open(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        granted_access: u32,
        file_info: &mut OpenFileInfo,
    ) -> Result<Handle> {
        let found = self.resolve(file_name)?;
        if create_options & FILE_DIRECTORY_FILE != 0 && found.attr.kind != Kind::Dir {
            self.release(&found);
            return Err(status(STATUS_NOT_A_DIRECTORY));
        }
        fill(file_info.as_mut(), &found.attr);
        self.open_found(found, write_requested(granted_access))
    }

    fn close(&self, context: Handle) {
        if let Some(fh) = context.fh
            && let Err(e) = self.block(self.fs.release(fh))
        {
            log::warn!(target: LOG, "Closing inode {}: {e:?}", context.ino);
        }
        if context.ino != ROOT {
            self.fs.forget(context.ino, 1);
        }
    }

    fn create(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        _granted_access: u32,
        _file_attributes: u32,
        _security_descriptor: Option<&[c_void]>,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _extra_buffer_is_reparse_point: bool,
        file_info: &mut OpenFileInfo,
    ) -> Result<Handle> {
        let (dir, name) = self.parent_of(file_name)?;
        if create_options & FILE_DIRECTORY_FILE != 0 {
            let a = self.block(self.fs.mkdir(dir, &name)).map_err(nt)?;
            fill(file_info.as_mut(), &a);
            return Ok(Handle {
                ino: a.ino,
                kind: Kind::Dir,
                fh: None,
                writable: false,
                dir: DirBuffer::new(),
            });
        }
        let (a, fh) = self.block(self.fs.create(dir, &name)).map_err(nt)?;
        fill(file_info.as_mut(), &a);
        Ok(Handle {
            ino: a.ino,
            kind: Kind::File,
            fh: Some(fh),
            writable: true,
            dir: DirBuffer::new(),
        })
    }

    fn cleanup(&self, context: &Handle, file_name: Option<&U16CStr>, flags: u32) {
        if FspCleanupFlags::FspCleanupDelete.is_flagged(flags) {
            let Some(path) = file_name else {
                return;
            };
            let r = self.parent_of(path).and_then(|(dir, name)| {
                let (real, a) = self.lookup(dir, &name).map_err(nt)?;
                self.fs.forget(a.ino, 1);
                match context.kind {
                    Kind::Dir => self.block(self.fs.rmdir(dir, &real)),
                    Kind::File => self.block(self.fs.unlink(dir, &real)),
                }
                .map_err(nt)
            });
            if let Err(e) = r {
                log::warn!(target: LOG, "Cannot delete {}: {e:?}", path.display());
            }
            return;
        }
        // The last handle of this open is closed: send the edits now
        // rather than at `close`, which the cache manager may delay.
        if let Some(fh) = context.fh.filter(|_| context.writable)
            && let Err(e) = self.block(self.fs.fsync(fh))
        {
            log::warn!(target: LOG, "Upload of inode {}: {e:?}", context.ino);
        }
    }

    fn flush(&self, context: Option<&Handle>, file_info: &mut FileInfo) -> Result<()> {
        let Some(h) = context else {
            return Ok(());
        };
        if let Some(fh) = h.fh.filter(|_| h.writable) {
            self.block(self.fs.fsync(fh)).map_err(nt)?;
        }
        self.info(h, file_info)
    }

    fn get_file_info(&self, context: &Handle, file_info: &mut FileInfo) -> Result<()> {
        self.info(context, file_info)
    }

    fn get_security(
        &self,
        _context: &Handle,
        security_descriptor: Option<&mut [c_void]>,
    ) -> Result<u64> {
        self.copy_security(security_descriptor)
    }

    fn set_security(
        &self,
        _context: &Handle,
        _security_information: u32,
        _modification_descriptor: ModificationDescriptor,
    ) -> Result<()> {
        // Nextcloud has no ACLs: accepted and forgotten (copies made by
        // Explorer set them).
        Ok(())
    }

    fn overwrite(
        &self,
        context: &Handle,
        _file_attributes: u32,
        _replace_file_attributes: bool,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        file_info: &mut FileInfo,
    ) -> Result<()> {
        self.set_size(context, 0)?;
        self.info(context, file_info)
    }

    fn read_directory(
        &self,
        context: &Handle,
        _pattern: Option<&U16CStr>,
        marker: DirMarker,
        buffer: &mut [u8],
    ) -> Result<u32> {
        // A new enumeration lists the folder again; the next calls of the
        // same one read the snapshot.
        if let Ok(lock) = context.dir.acquire(marker.is_none(), None) {
            let entries = self.block(self.fs.readdir(context.ino)).map_err(nt)?;
            let mut di: DirInfo = DirInfo::new();
            if context.ino != ROOT {
                let me = self.block(self.fs.getattr(context.ino)).map_err(nt)?;
                for dot in [".", ".."] {
                    di.reset();
                    fill(di.file_info_mut(), &me);
                    di.set_name(dot)?;
                    lock.write(&mut di)?;
                }
            }
            for e in entries {
                let Ok(a) = self.block(self.fs.getattr(e.ino)) else {
                    continue;
                };
                let name = winname::to_windows(&e.name);
                // Windows cannot hold a name over 255 UTF-16 units: it is
                // left out of the listing (said once).
                if name.encode_utf16().count() > MAX_NAME {
                    self.too_long_name(&e.name);
                    continue;
                }
                di.reset();
                fill(di.file_info_mut(), &a);
                if di.set_name(name.as_str()).is_err() {
                    self.too_long_name(&e.name);
                    continue;
                }
                lock.write(&mut di)?;
            }
        }
        Ok(context.dir.read(marker, buffer))
    }

    fn rename(
        &self,
        context: &Handle,
        file_name: &U16CStr,
        new_file_name: &U16CStr,
        replace_if_exists: bool,
    ) -> Result<()> {
        let (dir, name) = self.parent_of(file_name)?;
        let (real, a) = self.lookup(dir, &name).map_err(nt)?;
        self.fs.forget(a.ino, 1);
        let (new_dir, mut new_name) = self.parent_of(new_file_name)?;
        // An existing target spelled with another case is that file (not
        // when it is the file itself: a change of case only).
        if let Ok((existing, b)) = self.lookup(new_dir, &new_name) {
            self.fs.forget(b.ino, 1);
            if b.ino != context.ino {
                if !replace_if_exists {
                    return Err(status(STATUS_OBJECT_NAME_COLLISION));
                }
                new_name = existing;
            }
        }
        self.block(
            self.fs
                .rename(dir, &real, new_dir, &new_name, !replace_if_exists),
        )
        .map_err(nt)
    }

    /// The attributes (read-only included) are accepted and ignored: the
    /// server has none, and its permissions decide what shows read-only.
    /// Refusing them would break copies of read-only files to the volume.
    fn set_basic_info(
        &self,
        context: &Handle,
        _file_attributes: u32,
        _creation_time: u64,
        _last_access_time: u64,
        last_write_time: u64,
        _last_change_time: u64,
        file_info: &mut FileInfo,
    ) -> Result<()> {
        // 0 leaves it as it is; u64::MAX (-1) asks to stop updating it.
        if last_write_time != 0 && last_write_time != u64::MAX {
            let fh = context.fh.filter(|_| context.writable);
            self.block(self.fs.setattr(
                context.ino,
                fh,
                None,
                Some(from_filetime(last_write_time)),
            ))
            .map_err(nt)?;
        }
        self.info(context, file_info)
    }

    fn set_delete(&self, context: &Handle, _file_name: &U16CStr, delete_file: bool) -> Result<()> {
        // The deletion happens at cleanup; refuse now what would fail then.
        if delete_file {
            if self.fs.options().read_only {
                return Err(nt(FsError::ReadOnly));
            }
            if context.kind == Kind::Dir
                && !self
                    .block(self.fs.readdir(context.ino))
                    .map_err(nt)?
                    .is_empty()
            {
                return Err(status(STATUS_DIRECTORY_NOT_EMPTY));
            }
        }
        Ok(())
    }

    fn set_file_size(
        &self,
        context: &Handle,
        new_size: u64,
        set_allocation_size: bool,
        file_info: &mut FileInfo,
    ) -> Result<()> {
        if set_allocation_size {
            // Only an allocation below the end of the file changes it.
            let a = self.block(self.fs.getattr(context.ino)).map_err(nt)?;
            if new_size < a.size {
                self.set_size(context, new_size)?;
            }
        } else {
            self.set_size(context, new_size)?;
        }
        self.info(context, file_info)
    }

    fn read(&self, context: &Handle, buffer: &mut [u8], offset: u64) -> Result<u32> {
        let fh = context.fh.ok_or(status(STATUS_FILE_IS_A_DIRECTORY))?;
        let size = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
        let data = self.block(self.fs.read(fh, offset, size)).map_err(nt)?;
        if data.is_empty() && !buffer.is_empty() {
            return Err(status(STATUS_END_OF_FILE));
        }
        buffer[..data.len()].copy_from_slice(&data);
        Ok(data.len() as u32)
    }

    fn write(
        &self,
        context: &Handle,
        buffer: &[u8],
        offset: u64,
        write_to_eof: bool,
        constrained_io: bool,
        file_info: &mut FileInfo,
    ) -> Result<u32> {
        let fh = context.fh.ok_or(status(STATUS_FILE_IS_A_DIRECTORY))?;
        if !context.writable {
            return Err(status(STATUS_ACCESS_DENIED));
        }
        let mut data = buffer;
        let mut offset = offset;
        if write_to_eof || constrained_io {
            let size = self.block(self.fs.getattr(context.ino)).map_err(nt)?.size;
            if write_to_eof {
                offset = size;
            }
            // Paging I/O never grows the file.
            if constrained_io {
                if offset >= size {
                    self.info(context, file_info)?;
                    return Ok(0);
                }
                let room = usize::try_from(size - offset).unwrap_or(usize::MAX);
                data = &data[..data.len().min(room)];
            }
        }
        let n = self.block(self.fs.write(fh, offset, data)).map_err(nt)?;
        self.info(context, file_info)?;
        Ok(n)
    }

    fn get_volume_info(&self, out_volume_info: &mut VolumeInfo) -> Result<()> {
        let s = self.block(self.fs.statfs());
        let free = s.available.unwrap_or(UNLIMITED);
        out_volume_info.total_size = s.used.saturating_add(free);
        out_volume_info.free_size = free;
        out_volume_info.set_volume_label("Nextcloud");
        Ok(())
    }
}

/// The notice WinFsp's licence (its FLOSS exception, under which we link
/// its DLL and ship its installer) asks to show to the user.
pub const WINFSP_NOTICE: &str = "WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos, \
                                 https://github.com/winfsp/winfsp";

/// Loads `winfsp-x64.dll` from where the WinFsp installer put it (it is not
/// on the DLL search path), so that the delay-loaded imports find it.
pub fn load_winfsp() -> std::result::Result<(), String> {
    let install_dir = [r"SOFTWARE\WOW6432Node\WinFsp", r"SOFTWARE\WinFsp"]
        .iter()
        .find_map(|k| {
            windows_registry::LOCAL_MACHINE
                .open(k)
                .and_then(|k| k.get_string("InstallDir"))
                .ok()
        });
    if let Some(dir) = install_dir {
        let dll = Path::new(&dir).join("bin").join(dll_name());
        if let Err(e) = nc_platform::windows::load_library(&dll) {
            log::warn!(target: LOG, "Cannot load {}: {e}", dll.display());
        }
    }
    winfsp::winfsp_init().map(|_| ()).map_err(|_| {
        "ncsync mount needs WinFsp: install it from https://winfsp.dev/rel/ (or tick \"Drive mount\" \
         in the nc-client installer) then try again"
            .to_owned()
    })
}

fn dll_name() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "winfsp-a64.dll"
    } else if cfg!(target_arch = "x86") {
        "winfsp-x86.dll"
    } else {
        "winfsp-x64.dll"
    }
}

/// `N:` (a free drive letter) or a folder that does not exist yet (WinFsp
/// makes it).
pub fn check_mountpoint(mountpoint: &Path) -> std::result::Result<(), String> {
    let s = mountpoint.as_os_str().to_string_lossy();
    let b = s.as_bytes();
    if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        if Path::new(&format!("{s}\\")).exists() {
            return Err(format!("drive {s} is in use: choose a free letter"));
        }
        return Ok(());
    }
    if mountpoint.exists() {
        return Err(format!(
            "{} exists: give a drive letter (N:) or a folder that does not exist yet",
            mountpoint.display()
        ));
    }
    match mountpoint.parent() {
        Some(p) if !p.as_os_str().is_empty() && !p.is_dir() => {
            Err(format!("{} is not a folder", p.display()))
        }
        _ => Ok(()),
    }
}

/// A mounted volume; unmounted when dropped.
pub struct Mounted {
    host: FileSystemHost<WinFs>,
}

impl Mounted {
    /// Removes the mount point and stops the dispatcher (as dropping does).
    pub fn unmount(self) {
        drop(self.host);
    }
}

/// Mounts `fs` on `mountpoint` and starts answering requests.
pub fn mount(
    rt: tokio::runtime::Handle,
    fs: Arc<MountFs>,
    mountpoint: &Path,
) -> std::result::Result<Mounted, String> {
    load_winfsp()?;
    let read_only = fs.options().read_only;
    let mut params = VolumeParams::new();
    params
        .filesystem_name("Nextcloud")
        .sector_size(BLOCK as u16)
        .sectors_per_allocation_unit(1)
        .max_component_length(MAX_NAME as u16)
        .volume_creation_time(filetime(SystemTime::now()))
        .volume_serial_number(0x4e43_5253)
        .file_info_timeout(crate::fs::KERNEL_TTL.as_millis() as u32)
        .case_sensitive_search(false)
        .case_preserved_names(true)
        .unicode_on_disk(true)
        .persistent_acls(false)
        .flush_and_purge_on_cleanup(true)
        .read_only_volume(read_only);
    let ctx = WinFs::new(fs, rt)?;
    let mut host: FileSystemHost<WinFs> = FileSystemHost::new(params, ctx)
        .map_err(|e| format!("Cannot create the WinFsp volume: {e:?}"))?;
    host.mount(mountpoint.as_os_str())
        .map_err(|e| format!("Cannot mount on {}: {e:?}", mountpoint.display()))?;
    host.start()
        .map_err(|e| format!("Cannot start WinFsp: {e:?}"))?;
    log::info!(target: LOG, "Mounted on {}", mountpoint.display());
    Ok(Mounted { host })
}

/// Serves `fs` on `mountpoint` until Ctrl-C, Ctrl-Break, the console
/// closes, the user logs off or Windows shuts down; the edits not sent yet
/// are uploaded first. On the last three Windows ends the process after a
/// few seconds (5 for a console close) whatever is left to do.
pub fn serve(
    rt: &tokio::runtime::Runtime,
    fs: Arc<MountFs>,
    mountpoint: &Path,
) -> std::result::Result<(), String> {
    check_mountpoint(mountpoint)?;
    let mounted = mount(rt.handle().clone(), fs.clone(), mountpoint)?;
    rt.block_on(async {
        use tokio::signal::windows::{ctrl_break, ctrl_close, ctrl_logoff, ctrl_shutdown};
        let mut brk = ctrl_break().map_err(|e| e.to_string())?;
        let mut close = ctrl_close().map_err(|e| e.to_string())?;
        let mut logoff = ctrl_logoff().map_err(|e| e.to_string())?;
        let mut shutdown = ctrl_shutdown().map_err(|e| e.to_string())?;
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = brk.recv() => {}
            _ = close.recv() => {}
            _ = logoff.recv() => {}
            _ = shutdown.recv() => {}
        }
        eprintln!("Uploading the edits not sent yet, then unmounting…");
        for p in fs.flush_all().await {
            eprintln!("Not uploaded, kept in {}", p.display());
        }
        Ok::<(), String>(())
    })?;
    mounted.unmount();
    Ok(())
}

#[cfg(test)]
mod tests;
