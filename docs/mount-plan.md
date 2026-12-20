# `ncsync mount` — plan

A remote Nextcloud folder shown as a local directory (or drive), without
syncing it. Files are fetched when they are read and sent back when a
written file is closed. Everything goes through WebDAV, so the server
always knows about every change: no `occ files:scan`, versions, activity
and shares keep working.

This is not part of the upstream client (it has no mount). It is the
`rclone mount` use case, built on our own account, credentials, TLS and
push notification code.

## 1. Decisions

| # | Decision |
|---|----------|
| D1 | One crate, `nc-mount`: a platform-neutral filesystem core (`MountFs`) plus one thin backend per platform. |
| D2 | Linux and macOS: `fuser` (0.23). On macOS it uses macFUSE's FSKit backend (no kernel extension; macFUSE ≥ 5.5, macOS ≥ 27). Windows: `winfsp` (0.13, delay-loaded, so the binary still starts without WinFsp installed and says how to get it). |
| D3 | The account is a configured `ncsyncd` account (`manage::connected_account`): same config, keyring and HTTP options as `ncsync sync`. No new login path. |
| D4 | Metadata: Depth-1 PROPFIND per directory, cached with a TTL (default 10 s). `notify_push` file events invalidate the cache at once; the TTL is the fallback when push is unavailable. |
| D5 | Content: an on-disk cache keyed by file id, validated by etag, evicted least-recently-used above a size limit (default 5 GiB). A file is downloaded on first read and reads are answered as soon as their range has arrived. Range requests for sparse reads come later (M6). |
| D6 | Writes: to the cache file; the upload happens on `release`/`fsync` (PUT with `X-OC-Mtime`, `If-Match` on the etag it was read at). A 412 keeps the local version as a conflict copy next to the file, never overwriting the server. Chunked upload (v2) above the server's chunk size. |
| D7 | Namespace operations map 1:1: `mkdir`→MKCOL, `unlink`/`rmdir`→DELETE, `rename`→MOVE. Permissions come from `oc:permissions` (no `W` → read-only file, no `CK` → no create in the folder). |
| D8 | Encrypted (E2EE) folders are shown empty and read-only in v1. |
| D9 | `ncsync mount` runs in the foreground; Ctrl-C or `umount`/`fusermount3 -u` stops it after flushing dirty files. Managed mounts in `ncsyncd` (config, autostart, GUI) are M5. |
| D10 | Tests run against our own docker Nextcloud (`tools/itest`), never against production. FUSE tests run on the host (`/dev/fuse`) and in Linux CI; WinFsp tests in the Windows VM and on `windows-latest`. |

## 2. Command line

```
ncsync mount [--account ID] [--remote /path/in/nextcloud] <mountpoint>
             [--read-only] [--cache-dir DIR] [--cache-size 5G]
             [--dir-cache-ttl 10s] [--allow-other]
```

`<mountpoint>` is an empty directory on Linux/macOS, a free drive letter
(`N:`) or a non-existing folder on Windows.

## 3. Phases

| Phase | Content | Done when |
|-------|---------|-----------|
| M0 | This plan. | — |
| M1 ✅ | Linux read-only: browse, stat, read; metadata cache + push invalidation; content cache with LRU. | `ls`, `cp`, image viewers and Python scripts work on a mount of the itest server; new files appear within a second with push. |
| M2 ✅ | Linux read-write: create, write, truncate, mkdir, delete, rename, mtime; upload on close; conflict copies. | A file written on the mount is visible in the web UI immediately, no scan; an edit racing a server change produces a conflict copy. |
| M3 | Windows (WinFsp): same core, drive letter or folder. | Explorer browse/open/save in the VM; CI tests on `windows-latest`. |
| M4 | macOS (macFUSE FSKit). | Builds and tests in CI; manual check on Sylvain's Mac. |
| M5 | Managed mounts: `ncsyncd` keeps configured mounts mounted, GUI page, systemd unit. | Mount survives a reboot. |
| M6 | Range reads, prefetch, offline read of cached files. | — |

## 4. Status (M1 + M2, 2026-12-20)

Done in `crates/nc-mount` and `ncsync mount`, proven on Linux against our
own docker Nextcloud 34 with redis and notify_push
(`tools/itest/run-mount.sh`, a copy of the itest stack on its own project
and port, 18083 by default):

- `ls`, `cp` out, Python reading PNG files (header, size and content
  checked against the server);
- a file uploaded through WebDAV shows on the mount after ~0.6 s, a
  deletion after ~1.2 s, with a 10-minute listing TTL (so through push);
- `echo > f`, `>>`, `mkdir`, `mv`, `cp` of 30 MB in, `touch -d`, `rm`,
  `rmdir` (refused while not empty) are on the server when the command
  returns;
- an edit racing a web edit ends as `name (conflicted copy DATE).ext`,
  the web version untouched;
- Ctrl-C uploads what is left, unmounts and exits.

Unit tests (`cargo test -p nc-mount`) run the core against an in-memory
server: cache LRU and pinning, inode table (server-side moves keep the
inode, folder renames move the subtree), reads through the cache,
uploads with `If-Match`/`If-None-Match`, conflict copies, truncate and
touch without transfers, rename/rmdir rules, push invalidation,
read-only mounts, quota.

How it is built:

- `fs::MountFs` is the platform-neutral core; `fuse.rs` (fuser 0.23,
  async API on the mount's Tokio runtime, 4 session threads) is the only
  platform code. A WinFsp backend calls the same `MountFs` methods.
- Inode numbers are `file id + 2` (stable across listings and renames);
  files created on the mount get numbers of their own.
- The kernel caches names and attributes for 1 s; listings are reused for
  `--dir-cache-ttl` or until a push notification (`notify_file`,
  `notify_file_id`) marks them all stale.
- Opening a file reads nothing; the first read starts the download into
  `content/<fileid>-<etag>.part` and reads are answered as bytes arrive.
  The first write (or `O_TRUNC`, `truncate`) makes a working copy in
  `work/`, uploaded at each close of a descriptor (`flush`; an empty copy
  waits for the release, so a shell redirection does not upload an empty
  version first), at `fsync` and at the release. After the upload the
  working copy becomes the cache entry of the new version.
- A failed upload keeps the working copy and retries every 30 s; at
  unmount, what still fails is reported and left in `work/` (reported
  again at the next mount).

Divergences and limits (to do):

- Chunked upload (v2) is not used: the upstream port lives inside the
  sync propagator (journal-based resume) and is not reusable as is. A
  single PUT is fine up to the server's upload limit; extracting a
  standalone chunked uploader from `nc-sync` is M6 work.
- `chmod`/`chown` are accepted and ignored (no such thing on the server);
  symlinks, hard links and `RENAME_EXCHANGE` are refused.
- A close in any process holding a copy of the descriptor (a child after
  `fork`) uploads what was written so far, as NFS close-to-open does.
- Nothing is invalidated in the kernel by push: names and attributes it
  cached expire within the 1 s TTL.
- E2EE folders are shown empty and read-only (D8).

What M3 (Windows) and M4 (macOS) need:

- M3: a `winfsp.rs` backend (winfsp 0.13, delay-loaded) mapping
  `FsError` to NTSTATUS, `Kind`/`Attr` to `FSP_FSCTL_FILE_INFO`, and the
  Create/Open/Read/Write/Cleanup/Close/Rename/SetBasicInfo/SetFileSize
  callbacks to `MountFs` (Cleanup with delete-on-close maps to
  unlink/rmdir); a drive letter or folder mount point; tests in the VM and
  on `windows-latest` (WinFsp installed by the job).
- M4: fuser already builds for macOS; it needs macFUSE ≥ 5.5 (FSKit, no
  kernel extension) at run time, a check of `allow_other` (FSKit has none)
  and a manual run on a Mac; CI can only build and unit-test.
