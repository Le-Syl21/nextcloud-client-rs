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

## 4. Status (M1 + M2 + M3, 2026-12-20)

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
- with 4 MB chunks (`OWNCLOUD_CHUNK_SIZE` and friends), the 30 MB copy is
  uploaded in 8 chunks and is byte-identical through WebDAV; replacing it
  (5 MB, `If` on its etag) takes 2 chunks; a 9.5 MB edit racing a web
  edit becomes a chunked conflict copy, the web version untouched; no
  upload folder is left on the server, the 412 included;
- edits of a mount killed with `SIGKILL` before the files were closed are
  uploaded by the next mount of the same cache folder: an unchanged file
  gets the edit, a file changed on the web meanwhile keeps the web version
  and the edit becomes a conflict copy; `work/` ends empty;
- Ctrl-C uploads what is left, unmounts and exits.

Unit tests (`cargo test -p nc-mount`) run the core against an in-memory
server: cache LRU and pinning, inode table (server-side moves keep the
inode, folder renames move the subtree), reads through the cache,
uploads with `If-Match`/`If-None-Match`, conflict copies, truncate and
touch without transfers, rename/rmdir rules, push invalidation,
read-only mounts, quota, chunk sizing, and edits left by an earlier mount
(sent, turned into conflict copies, kept while still failing, records
of uploaded copies cleaned, a second mount of the same cache leaving the
first one's edits alone).

How it is built:

- `fs::MountFs` is the platform-neutral core; `fuse.rs` (fuser 0.23,
  async API on the mount's Tokio runtime, 4 session threads) and `win.rs`
  (WinFsp, below) are the only platform code.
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
- Files larger than the chunk size go through chunking v2
  (`chunked.rs`): `MKCOL uploads/<user>/<id>` with `Destination` and
  `OC-Total-Length`, `PUT 00001…` with `OC-Chunk-Offset`, then `MOVE
  .file` with `X-OC-Mtime`, `OC-Total-Length` and the precondition
  (`If: <dest> (["etag"])` for `If-Match`, `Overwrite: F` for a new file),
  so a 412 still makes a conflict copy. Sizes are the sync's: the
  server's `chunked_upload.max_size` (else 100 MiB), the
  `OWNCLOUD_CHUNK_SIZE`/`MIN`/`MAX`/`TARGET_CHUNK_UPLOAD_DURATION`
  overrides, and the size of the next chunk follows the time the last
  one took. On failure the upload folder is deleted; an interrupted
  transfer starts again (no resume, there is no journal).
- Each working copy has a record next to it (`work/<copy>.json`: server
  path, base etag, new file or not, mtime, pending), written when it
  first changes after an upload. A failed upload keeps the working copy
  and retries every 30 s while mounted. What an unmount, a crash or a
  kill leaves pending is uploaded by the next mount of the same cache
  folder, in the background once mounted, with `If-Match` on the base
  etag (`If-None-Match: *` for a new file); a 412 gives a conflict copy
  next to the file, the server's version is never overwritten; what still
  fails stays for the following mount. `work/.lock` is held while
  mounted, so a second mount of the same cache folder leaves the first
  one's copies alone. Copies without a record (from before) are kept and
  reported, never sent blindly.

Divergences and limits (to do):

- Chunked uploads do not resume across mounts and send one chunk at a
  time (the sync sends them in parallel and keeps a journal).
- A pending edit whose folder was removed on the server stays pending
  (409) until the folder exists again; the log says where its copy is.
- `chmod`/`chown` are accepted and ignored (no such thing on the server);
  symlinks, hard links and `RENAME_EXCHANGE` are refused.
- A close in any process holding a copy of the descriptor (a child after
  `fork`) uploads what was written so far, as NFS close-to-open does.
- Nothing is invalidated in the kernel by push: names and attributes it
  cached expire within the 1 s TTL.
- E2EE folders are shown empty and read-only (D8).

M3 (Windows, WinFsp) is done in `crates/nc-mount/src/win.rs`:

- winfsp 0.13 with its default features (delayload, not `system`):
  `winfsp-x64.dll` is delay-loaded by the `build.rs` of nc-mount and of
  ncsync (link arguments do not pass from a library to its users), then
  loaded from the `InstallDir` of `HKLM\SOFTWARE\(WOW6432Node\)WinFsp`
  before `winfsp_init`. ncsync starts without WinFsp; `ncsync mount` says
  it needs it and points to <https://winfsp.dev/rel/>.
- The dispatcher threads (not runtime threads) call `MountFs` with
  `Handle::block_on`. FineGuard: reads, writes and listings run in
  parallel, namespace changes one at a time.
- WinFsp names files by path: each request walks it from the root with
  `lookup`. An open file or folder keeps one lookup reference (released at
  Close), so a file deleted while open stays usable.
- Names ignore case, as Windows programs expect (`case_sensitive_search`
  off, case preserved): an exact match wins, else the only entry that
  differs by case. Two server names differing by case only: the other one
  is reachable by its exact spelling only.
- Writes are uploaded at Cleanup (the last handle closed), with
  `flush_and_purge_on_cleanup` so that the cache manager's pages are
  written first; Close only releases. Delete-on-close is checked at
  SetDelete (read-only mount, non-empty folder) and done at Cleanup
  (unlink/rmdir). An empty new file is uploaded too (Explorer's "New").
- Attributes: a file without the server's W permission is
  `FILE_ATTRIBUTE_READONLY`; all four times are the server's mtime;
  `index_number` is the inode. A write open of such a file falls back to a
  read-only open (Explorer asks for everything it may get).
- Security: one descriptor for everything (SDDL
  `O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;WD)`); SetSecurity is
  accepted and ignored (no ACLs on the server). The FFI for it and for
  `LoadLibraryW` is in nc-platform, the crate allowed to hold `unsafe`.
- Mount point: a free drive letter (`N:`) or a folder that does not exist
  yet (WinFsp makes it). Ctrl-C, Ctrl-Break, closing the console and
  shutdown upload what is left (`flush_all`), then unmount.
- Proven on `windows-latest`: the Windows CI job installs the WinFsp 2.2
  MSI (digest pinned) and `win/tests.rs` mounts a real volume over the
  in-memory server (`NC_MOUNT_WINFSP_TEST=1` makes a missing driver a
  failure), then lists, reads (also with another case, and at an offset),
  creates, writes, appends, truncates, renames (same and other folder),
  deletes, makes and removes folders (refused while not empty) with
  `std::fs`, checking the server's side after each step. First green in CI run
  50692837712 (`win::tests::files_through_a_winfsp_volume ... ok`); the
  smoke test of the same job ran `ncsync --version` with WinFsp installed
  but its DLL off the search path, so the delay-load works.

M3 divergences and limits (to do):

- Names Windows cannot hold (`\ / : * ? " < > |`, a trailing dot or
  space, over 255 UTF-16 units) are listed as they are or left out (over
  255); nothing maps them yet.
- No reparse points, named streams or extended attributes; hard links are
  off (WinFsp default).
- The read-only attribute cannot be changed from Windows (SetBasicInfo
  only keeps the modification time).
- Not tried yet in Explorer by hand (VM): see below.

Manual check still to do in the Windows VM: Explorer browsing and
thumbnails, copy in/out with Explorer, "New > Text document" then rename,
Office/Notepad save (temp file + rename-over), a 1 GB copy, drag to the
recycle bin (Explorer asks to delete at once on a network-like volume),
Ctrl-C and console close with an edit pending.

What M4 (macOS) needs:

- M4: fuser already builds for macOS; it needs macFUSE ≥ 5.5 (FSKit, no
  kernel extension) at run time, a check of `allow_other` (FSKit has none)
  and a manual run on a Mac; CI can only build and unit-test.
