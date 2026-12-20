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
