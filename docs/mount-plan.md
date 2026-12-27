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
| D2 | Linux and macOS: `fuser` (0.23). On macOS it uses fuser's NFS backend (`experimental-macos-nfs`, macOS ≥ 27): macOS's own NFS client, nothing to install (see M4 below). Windows: `winfsp` (0.13, delay-loaded, so the binary still starts without WinFsp installed and says how to get it). |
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
| M4 | macOS (done 2026-12-24, see below). | Builds and tests in CI; checked on a real Mac. |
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
- an edit racing a web edit ends as `name (conflicting edit DATE).ext`,
  the web version untouched (up to 0.1.0-rc.4 it was named `conflicted
  copy`, a name every sync client skips);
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
- The installer (`contrib/windows/nc-client.nsi`) ships the WinFsp 2.2 MSI,
  unmodified and checked against its SHA-256, as an optional component, off
  by default: msiexec asks for administrator rights for it alone, and success
  is read back from the registry. WinFsp's licence (FLOSS exception) asks for
  its notice in the user interface and the docs: the components page, the
  start of `ncsync mount` on Windows, its `--help` and the README credits.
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
  read-only open (Explorer asks for everything it may get). Setting or
  clearing the read-only attribute (SetBasicInfo) is accepted and ignored:
  the server has no such attribute and its permissions decide. Refusing it
  would make Explorer and `copy` fail when they copy a read-only file to
  the volume (they set the attributes after writing it).
- Names Windows cannot hold are shown with look-alike characters, as
  rclone's default Windows encoding does, and every path Windows sends is
  turned back (`winname.rs`): `" * : < > ? \ |` become their full-width
  forms (`＂ ＊ ： ＜ ＞ ？ ＼ ｜`), control characters U+0000–U+001F
  become `␀`–`␟` (U+2400…), a trailing space `␠` (U+2420) and a trailing dot
  `．` (U+FF0E), and the last character of a device name stem (`CON`,
  `nul.txt`, `COM1`…) its full-width form (`COＮ`, `nuｌ.txt`). A server
  name holding one of these look-alikes where it would be read back gets
  `‛` (U+201B) before it (as does `‛` itself), so the mapping is
  reversible for every name; the server sees the real characters when a
  file is created or renamed with a look-alike. (rclone has no escape for
  device names nor for a literal look-alike; ours is a superset of its
  scheme.)
- A name over 255 UTF-16 units (a server on Linux may hold up to 255
  bytes, but storages such as S3 or SMB allow longer ones) cannot be
  listed by WinFsp (`max_component_length`, and a directory entry holds
  at most 255): it is left out of the listing and logged once per name.
- Security: one descriptor for everything (SDDL
  `O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;WD)`); SetSecurity is
  accepted and ignored (no ACLs on the server). The FFI for it and for
  `LoadLibraryW` is in nc-platform, the crate allowed to hold `unsafe`.
- Mount point: a free drive letter (`N:`) or a folder that does not exist
  yet (WinFsp makes it). Ctrl-C, Ctrl-Break, closing the console, logoff
  and shutdown upload what is left (`flush_all`), then unmount. For the
  last three Windows ends the process anyway after a few seconds (5 s for a
  console close); an edit not uploaded by then is uploaded by the next
  mount of the same cache folder.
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

- Names over 255 UTF-16 units are not shown (above).
- No reparse points, named streams or extended attributes; hard links are
  off (WinFsp default).
- Explorer has no recycle bin on the volume (as on a network drive): Delete
  asks to delete permanently.
- No Office in the test VM: its save was checked with `ReplaceFileW` (what
  Word calls: temp file replaced over the original with a backup), not
  with Word itself.

Checked by hand in a Windows 11 VM (build 26200, WinFsp 2.2, CI build of
4dee40e) against the itest server, 2026-12-21: Explorer browsing, large
thumbnails (Photos), names with `: ? " < > |`, `CON` and a trailing dot
created on the server shown with look-alikes and readable, editable and
renamable; copy in and out with the Explorer engine (`CopyHere`, same
MD5); "New > Text Document" then rename; Notepad save (no temp file left);
`ReplaceFileW` save with a backup; a 1 GB copy (42 s, 11 chunks, same
MD5); Delete from Explorer (asks, then gone on the server); Ctrl-C and
closing the console tab with two files still open for writing (one
write-through, one buffered): both uploaded, then N: gone. Without WinFsp,
`ncsync mount N:` says it needs it and points to winfsp.dev (exit 1).

M4 (macOS), checked on a MacBook Pro M1 Pro with macOS 27.3.1 on 2026-12-24:

- macFUSE's FSKit backend was tried first and dropped. A file whose size
  changed on the server is read cut short or padded, for as long as macOS
  knows it (macfuse/macfuse#1222, no notification to the kernel); names it
  did not find stay absent; and a signed ncsync (hardened runtime) may not
  load its framework without disabling library validation.
- fuser's NFS backend serves the same requests to macOS's own NFS client.
  It is marked experimental upstream. What it asks of the filesystem: the
  change time (`Node::ctime`) must move at each change, of a folder's
  entries too, or the client keeps what it cached; the writes of a program
  arrive when it closes the file, so an edit starts from the version that
  was opened.
- Checked: changes on the server (edit, replace, add, delete) while the
  file is read, 40 of 40 exact, 0.2 s with `notify_push`; 30 MB copies;
  conflicts; accents in both forms; `cp -p`, `ditto`, zip, tar, SQLite;
  what applications do when they save (atomic write, `replaceItemAt`,
  file coordination, tags); a read-only mount; `kill -9` (unmounted at
  once, `AutoUnmount`).
- Limits: no Trash on network volumes; `.DS_Store` and extended attributes
  (`._*`) stay on the Mac and last until the unmount.
- Finder: opening, thumbnails, Quick Look, new folder, copy, rename with
  accents, delete (it warns that there is no way back). An open window does
  not follow a network volume by itself (nothing for 4 minutes): the
  folders that changed on the server are announced to it (`finder.rs`), and
  show within 3 seconds.
- The desktop application was checked on the same Mac on 2026-12-26: login in the
  browser, keychain, sync both ways (about a second with `notify_push`), menu bar,
  notifications, start at login in the background, quit from the menu.
