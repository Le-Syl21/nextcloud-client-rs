// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! A real WinFsp volume over the in-memory server, used through std::fs.
//! Needs WinFsp: skipped without it, unless NC_MOUNT_WINFSP_TEST is set
//! (CI installs WinFsp and sets it, so that a missing driver fails).

use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::fs::MountOptions;
use crate::fs::tests::FakeRemote;

fn winfsp_or_skip() -> bool {
    match load_winfsp() {
        Ok(()) => true,
        Err(e) if std::env::var_os("NC_MOUNT_WINFSP_TEST").is_some() => panic!("{e}"),
        Err(e) => {
            eprintln!("skipped: {e}");
            false
        }
    }
}

#[test]
fn files_through_a_winfsp_volume() {
    if !winfsp_or_skip() {
        return;
    }
    let remote = FakeRemote::new();
    remote.add("/docs", true, b"");
    remote.add("/docs/a.txt", false, b"hello");
    remote.add("/docs/Mixed.txt", false, b"case");
    remote.add("/empty", true, b"");
    remote.add("/big.bin", false, &vec![7u8; 300_000]);

    let rt = crate::runtime().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let mut opts = MountOptions::new(cache.path().join("cache"));
    opts.dir_cache_ttl = Duration::from_secs(3600);
    let fs = rt
        .block_on(MountFs::new(remote.clone() as Arc<dyn crate::Remote>, opts))
        .unwrap();

    let base = tempfile::tempdir().unwrap();
    let mnt = base.path().join("mnt");
    check_mountpoint(&mnt).unwrap();
    assert!(check_mountpoint(base.path()).is_err());
    let mounted = mount(rt.handle().clone(), fs.clone(), &mnt).unwrap();

    let result = std::panic::catch_unwind(|| {
        // List.
        let mut names: Vec<String> = std::fs::read_dir(&mnt)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["big.bin", "docs", "empty"]);
        assert!(mnt.join("docs").is_dir());
        let m = std::fs::metadata(mnt.join("docs/a.txt")).unwrap();
        assert!(m.is_file());
        assert_eq!(m.len(), 5);

        // Read, also with another case and in pieces.
        assert_eq!(std::fs::read(mnt.join("docs/a.txt")).unwrap(), b"hello");
        assert_eq!(std::fs::read(mnt.join("DOCS/mixed.TXT")).unwrap(), b"case");
        let big = std::fs::read(mnt.join("big.bin")).unwrap();
        assert_eq!(big.len(), 300_000);
        assert!(big.iter().all(|b| *b == 7));
        let mut f = std::fs::File::open(mnt.join("big.bin")).unwrap();
        f.seek(SeekFrom::Start(299_998)).unwrap();
        let mut tail = Vec::new();
        f.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, [7, 7]);
        drop(f);
        assert!(std::fs::read(mnt.join("docs/none.txt")).is_err());

        // Create, write, close: uploaded.
        {
            let mut f = std::fs::File::create(mnt.join("docs/new.txt")).unwrap();
            f.write_all(b"new content").unwrap();
        }
        assert_eq!(
            remote.data("/docs/new.txt").as_deref(),
            Some(&b"new content"[..])
        );
        assert_eq!(
            std::fs::read(mnt.join("docs/new.txt")).unwrap(),
            b"new content"
        );

        // Rewrite an existing file.
        std::fs::write(mnt.join("docs/a.txt"), b"changed").unwrap();
        assert_eq!(remote.data("/docs/a.txt").as_deref(), Some(&b"changed"[..]));

        // Append.
        {
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(mnt.join("docs/a.txt"))
                .unwrap();
            f.write_all(b"+more").unwrap();
        }
        assert_eq!(
            remote.data("/docs/a.txt").as_deref(),
            Some(&b"changed+more"[..])
        );

        // Truncate.
        {
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(mnt.join("docs/a.txt"))
                .unwrap();
            f.set_len(3).unwrap();
        }
        assert_eq!(remote.data("/docs/a.txt").as_deref(), Some(&b"cha"[..]));
        assert_eq!(std::fs::metadata(mnt.join("docs/a.txt")).unwrap().len(), 3);

        // Rename, within and across folders.
        std::fs::rename(mnt.join("docs/new.txt"), mnt.join("docs/renamed.txt")).unwrap();
        assert!(remote.data("/docs/new.txt").is_none());
        assert_eq!(
            remote.data("/docs/renamed.txt").as_deref(),
            Some(&b"new content"[..])
        );
        std::fs::rename(mnt.join("docs/renamed.txt"), mnt.join("empty/moved.txt")).unwrap();
        assert_eq!(
            remote.data("/empty/moved.txt").as_deref(),
            Some(&b"new content"[..])
        );
        assert!(!mnt.join("docs/renamed.txt").exists());
        assert!(mnt.join("empty/moved.txt").exists());

        // Delete.
        std::fs::remove_file(mnt.join("empty/moved.txt")).unwrap();
        assert!(remote.data("/empty/moved.txt").is_none());
        assert!(!mnt.join("empty/moved.txt").exists());

        // Folders: create, refuse to remove a non-empty one, remove.
        std::fs::create_dir(mnt.join("sub")).unwrap();
        assert!(remote.is_dir("/sub"));
        std::fs::write(mnt.join("sub/x.txt"), b"x").unwrap();
        assert!(std::fs::remove_dir(mnt.join("sub")).is_err());
        assert!(remote.is_dir("/sub"));
        std::fs::remove_file(mnt.join("sub/x.txt")).unwrap();
        std::fs::remove_dir(mnt.join("sub")).unwrap();
        assert!(!remote.is_dir("/sub"));
        assert!(!mnt.join("sub").exists());

        // An empty new file is uploaded too.
        std::fs::File::create(mnt.join("empty.txt")).unwrap();
        assert_eq!(remote.data("/empty.txt").as_deref(), Some(&b""[..]));

        // The volume.
        let mut names: Vec<String> = std::fs::read_dir(&mnt)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["big.bin", "docs", "empty", "empty.txt"]);
    });
    mounted.unmount();
    assert!(rt.block_on(fs.flush_all()).is_empty());
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// A volume over `remote` on a folder of a fresh temporary directory.
struct Volume {
    rt: tokio::runtime::Runtime,
    fs: Arc<MountFs>,
    mounted: Option<Mounted>,
    mnt: std::path::PathBuf,
    _base: tempfile::TempDir,
}

impl Volume {
    fn new(remote: &Arc<FakeRemote>) -> Self {
        let rt = crate::runtime().unwrap();
        let base = tempfile::tempdir().unwrap();
        let mut opts = MountOptions::new(base.path().join("cache"));
        opts.dir_cache_ttl = Duration::from_secs(3600);
        let fs = rt
            .block_on(MountFs::new(remote.clone() as Arc<dyn crate::Remote>, opts))
            .unwrap();
        let mnt = base.path().join("mnt");
        let mounted = mount(rt.handle().clone(), fs.clone(), &mnt).unwrap();
        Self {
            rt,
            fs,
            mounted: Some(mounted),
            mnt,
            _base: base,
        }
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.mnt)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        if let Some(m) = self.mounted.take() {
            m.unmount();
        }
        let left = self.rt.block_on(self.fs.flush_all());
        if !std::thread::panicking() {
            assert!(left.is_empty(), "not uploaded: {left:?}");
        }
    }
}

#[test]
fn names_windows_cannot_hold() {
    if !winfsp_or_skip() {
        return;
    }
    let remote = FakeRemote::new();
    remote.add("/a:b.txt", false, b"colon");
    remote.add("/CON", false, b"device");
    remote.add("/trail.", false, b"dot");
    remote.add("/what?.txt", false, b"question");
    remote.add(&format!("/{}", "x".repeat(300)), false, b"long");
    let v = Volume::new(&remote);

    // Shown with look-alikes; the name too long for Windows is left out.
    assert_eq!(
        v.names(),
        [
            "CO\u{FF2E}",
            "a\u{FF1A}b.txt",
            "trail\u{FF0E}",
            "what\u{FF1F}.txt"
        ]
    );
    // Read and edited through their Windows names.
    assert_eq!(
        std::fs::read(v.mnt.join("a\u{FF1A}b.txt")).unwrap(),
        b"colon"
    );
    assert_eq!(std::fs::read(v.mnt.join("CO\u{FF2E}")).unwrap(), b"device");
    std::fs::write(v.mnt.join("trail\u{FF0E}"), b"edited").unwrap();
    assert_eq!(remote.data("/trail.").as_deref(), Some(&b"edited"[..]));
    // Created and renamed: the server gets the real characters.
    std::fs::write(v.mnt.join("new\u{FF1F}.txt"), b"n").unwrap();
    assert_eq!(remote.data("/new?.txt").as_deref(), Some(&b"n"[..]));
    std::fs::rename(v.mnt.join("CO\u{FF2E}"), v.mnt.join("x\u{FF1C}y")).unwrap();
    assert!(remote.data("/CON").is_none());
    assert_eq!(remote.data("/x<y").as_deref(), Some(&b"device"[..]));
    std::fs::remove_file(v.mnt.join("what\u{FF1F}.txt")).unwrap();
    assert!(remote.data("/what?.txt").is_none());
}

#[test]
fn read_only_files() {
    if !winfsp_or_skip() {
        return;
    }
    let remote = FakeRemote::new();
    remote.add("/ro.txt", false, b"shared");
    remote.set_read_only("/ro.txt");
    remote.add("/rw.txt", false, b"mine");
    let v = Volume::new(&remote);

    let ro = v.mnt.join("ro.txt");
    let mut p = std::fs::metadata(&ro).unwrap().permissions();
    assert!(p.readonly());
    assert!(
        !std::fs::metadata(v.mnt.join("rw.txt"))
            .unwrap()
            .permissions()
            .readonly()
    );
    assert_eq!(std::fs::read(&ro).unwrap(), b"shared");
    assert!(std::fs::write(&ro, b"x").is_err());
    // Clearing the attribute is accepted (copies set attributes) but the
    // server still decides.
    #[allow(clippy::permissions_set_readonly_false)]
    p.set_readonly(false);
    std::fs::set_permissions(&ro, p).unwrap();
    assert!(std::fs::metadata(&ro).unwrap().permissions().readonly());
    assert_eq!(remote.data("/ro.txt").as_deref(), Some(&b"shared"[..]));
}

const CHILD_ENV: &str = "NC_MOUNT_SERVE_CHILD";

/// Run by `ctrl_break_uploads_then_unmounts` in a child process: serves a
/// volume until Ctrl-Break, then writes what the server holds.
#[test]
fn serve_child() {
    let Some(dir) = std::env::var_os(CHILD_ENV) else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let remote = FakeRemote::new();
    remote.add("/a.txt", false, b"old");
    let rt = crate::runtime().unwrap();
    let fs = rt
        .block_on(MountFs::new(
            remote.clone() as Arc<dyn crate::Remote>,
            MountOptions::new(dir.join("cache")),
        ))
        .unwrap();
    serve(&rt, fs, &dir.join("mnt")).unwrap();
    std::fs::write(dir.join("result"), remote.data("/a.txt").unwrap()).unwrap();
}

#[test]
fn ctrl_break_uploads_then_unmounts() {
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::process::CommandExt as _;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
    const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;
    if !winfsp_or_skip() {
        return;
    }
    let base = tempfile::tempdir().unwrap();
    let mnt = base.path().join("mnt");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "win::tests::serve_child", "--nocapture"])
        .env(CHILD_ENV, base.path())
        .creation_flags(CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let file = mnt.join("a.txt");
        for _ in 0..300 {
            if file.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(file.exists(), "the child did not mount");
        // An edit still open: written through to the volume, not uploaded.
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .custom_flags(FILE_FLAG_WRITE_THROUGH)
            .open(&file)
            .unwrap();
        f.write_all(b"pending edit").unwrap();
        if let Err(e) = nc_platform::windows::send_ctrl_break(child.id()) {
            if std::env::var_os("NC_MOUNT_WINFSP_TEST").is_some() {
                panic!("Ctrl-Break: {e}");
            }
            eprintln!("skipped: no console to send Ctrl-Break ({e})");
            return false;
        }
        let mut status = None;
        for _ in 0..600 {
            if let Some(s) = child.try_wait().unwrap() {
                status = Some(s);
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        drop(f);
        let status = status.expect("the child did not stop");
        assert!(status.success(), "child: {status}");
        assert_eq!(
            std::fs::read(base.path().join("result")).unwrap(),
            b"pending edit"
        );
        assert!(!file.exists(), "still mounted");
        true
    }));
    if child.try_wait().unwrap().is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
