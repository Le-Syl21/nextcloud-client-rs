# Changelog

All notable changes to this project are listed here. Versions follow
[Semantic Versioning](https://semver.org/); the behavioural reference is the
official Nextcloud desktop client v34.0.5.

## 1.0.0 (2026-12-27)

The first stable release: 0.1.0-rc.4 with the following changes.

- `nc-client`: the links of the Info page (home page, Discord, the new release's page) open
  in the browser; a click on them did nothing.
- `ncsync mount`: an edit that lost a race with the server is saved as `name (conflicting
  edit DATE).ext`. It was named like the sync's own conflict copies, which every sync client
  skips, the official one included: it did not reach the synced folders.
- The ARM downloads are named `arm64` on every system (`aarch64` before).
- The README says what has been tried on Linux, Windows and macOS, and what has not.

## 0.1.0-rc.4 (2026-12-26)

- `ncsync mount` on macOS 27 and later, through the system's own NFS client: nothing to
  install, macFUSE is not used. Changes made on the server show within a second or less,
  and in open Finder windows too.
- `ncsync mount`, every system: a program reading a file by its handle sees a change on the
  server; a file replaced on the server by another of the same name is read anew; a file
  deleted or replaced while open can still be read; a cancelled download no longer keeps
  the next one of the same file out of the cache.
- `ncsync` and `ncsyncd` are in every download: the macOS application (so its disk image),
  the AppImages (`X.AppImage ncsync …`, or a link named `ncsync`) and the `gui` packages,
  which take the place of the `cli` ones.
- `nc-client`: notifications and activities of the server show at once with `notify_push`,
  instead of within a minute.
- `nc-client`: an account whose password is no longer in the keyring offers "Log in" at
  once; the reconnection window names the account instead of showing its number.
- `nc-client` in French: the status of the folders and of the accounts is translated.
- macOS: no more false warning, at each start, that the changes of the synchronized folder
  cannot be followed (it made each sync look through the whole folder); only the icon in
  the menu bar, without the name; an error of the keychain calls it by its name.

## 0.1.0-rc.3 (2026-12-21)

- Linux: .deb and .rpm packages, `nextcloud-client-rs-gui` (the desktop client and its
  desktop integration) and `nextcloud-client-rs-cli` (`ncsync`, `ncsyncd` and the systemd
  units), x86_64 and aarch64, built with nfpm and installed in Debian 13, Ubuntu 24.04,
  Fedora and openSUSE Tumbleweed containers by the CI (`contrib/linux/packages`).

## 0.1.0-rc.2 (2026-12-21)

- `ncsync mount` (Linux and Windows, preview; not in the official client) shows a remote
  folder as a local folder without syncing it: files are downloaded when read, into a cache
  of limited size, and uploaded when a written file is closed, so the server sees each
  change at once. Changes made elsewhere show within a second with `notify_push`. An edit
  racing a change on the server is saved as a conflict copy. Linux uses FUSE; Windows uses
  WinFsp (needed only by `ncsync mount`, which then points to winfsp.dev), on a free drive
  letter or a new folder, with names that ignore case. Names Windows cannot hold (`a:b`,
  `what?`, `CON`, a trailing dot) are shown with look-alike characters (`a：b`, as rclone
  does) and keep their real name on the server; files the server shares without the right
  to change them are read-only. Ctrl-C, Ctrl-Break, closing the console and logging off
  upload what is left, then unmount. Large files are uploaded in chunks (Nextcloud
  chunking v2, the same sizes as the sync), so the server's upload size limit does not
  apply. Edits a mount could not upload (server unreachable at unmount, crash) are uploaded
  by the next mount of the same cache folder, as a conflict copy if the file changed on the
  server meanwhile. macOS is planned (docs/mount-plan.md).
- The Windows installer offers WinFsp (the official installer, unmodified) as an optional
  "Drive mount" component, off by default and greyed out when WinFsp is already there: it
  is the only part that asks for administrator rights. A declined prompt only leaves
  `ncsync mount` saying WinFsp is missing.

## 0.1.0-rc.1 (2026-12-14)

- End-to-end encrypted folders with virtual files work like the official client: their
  files are placeholders of the real (decrypted) size, and on Windows opening one
  downloads and decrypts it on the spot (it used to be refused). On Linux and macOS
  "Download" and "Always available locally" already decrypted them; this is now covered
  by tests and checked side by side with the official client on a real server.
- Encrypting a folder inside a Windows virtual files folder shows the official client's
  advice to make the encrypted folder "Always available locally".
- End-to-end encryption keys can be stored on Windows: the private key was longer than
  what the Windows Credential Manager accepts as text, so `ncsync e2ee setup` failed.
  It is now stored as raw bytes, like the official client.
- A Windows virtual files folder opened before its first sync no longer shows the
  files of an encrypted folder under their scrambled server names.
- Case clashes on Windows and macOS: the "Rename" of a case-clash activity opens the
  official client's case clash dialog (both files with their size and date, open links)
  and renames the server's copy before the local one goes, as the official client does;
  the two upstream "create conflict and solve it" tests now run the solver there.
- Windows: a PDF that PowerPDF keeps open for signing is not uploaded yet; the sync says
  which program holds it and retries a minute later (the official client's Restart
  Manager check).
- Windows: a file the sync skipped because another program had it locked is checked every
  20 seconds and synced once released, as the official client's lock watcher does; the
  lock probe now uses the official client's mode (others may still read), so files open
  in a program that shares them are no longer taken for locked.
- File manager menu: the entries of the official client 35 that were missing: who locked
  a file and until when, Lock file / Unlock file, Leave this share, File actions (with the
  official client's file actions window), Encrypt for an empty top-level folder, and for
  conflicts and files the server refuses Resolve conflict, Move and upload, Delete local
  changes.
- Windows Explorer's right-click menu has the client's submenu (Share options, Activity,
  Copy internal link, …): the socket API now listens on Windows too, and the shell
  extension DLL carries the official client's context menu handler, registered by the
  installer (or `regsvr32 nc_shellext.dll`). There was no such menu before, hence no
  "Share" entry.

## 0.1.0-beta.8 (2026-12-14)

- End-to-end encryption (docs/e2ee-plan.md): the `nc-e2ee` crate with the
  official client's cryptography (private key protected by the 12-word mnemonic, string,
  file and metadata encryption, RSA-OAEP, certificate signing request, CMS signatures),
  checked against the OpenSSL command line, and the encrypted folder metadata (versions
  1.0 to 2.1, sharing, file drop, signatures) checked against the official client's own
  code in both directions.
- `ncsync e2ee status|setup|show-mnemonic|forget`: set up an account's end-to-end
  encryption keys, reading them from the server with the 12-word mnemonic or generating
  them on a first device; keys made by the official client are read and the official
  client reads ours. They are kept in the keyring (or 0600 files without one).
- The end-to-end encryption capability follows the official client (a disabled app means
  version 0, a version needs a minor number).
- End-to-end encrypted folders are synced down: with the account's keys (`ncsync e2ee
  setup`, or `ncsync sync --e2ee-mnemonic-file`), the sync reads the folder metadata, shows
  the real names, follows nested folders and decrypts the files, as the official client
  does; folders that were skipped while the keys were missing are synced once they are
  there.
- End-to-end encrypted folders are written too: new and changed files are encrypted and
  uploaded, folders created, files and folders deleted, renames done, all under the folder
  lock with the folder metadata updated as the official client does; `ncsync sync
  --e2ee-encrypt PATH` encrypts an empty folder. A lock left behind by an interrupted sync
  is lifted at the next sync (the official client cannot, its stored token is unreadable).
- End-to-end encryption in the window: the account page has an "End-to-end encryption"
  section to set it up (new keys, with the 12-word mnemonic shown once and a confirmation
  that it was written down, or the mnemonic of another device), display the mnemonic and
  forget the setup (the encrypted folders then leave this device); the folder menu has
  "Encrypt a folder…" for an empty synced folder. Taking over an account of the official
  client brings its end-to-end encryption keys along.
- An encrypted top-level folder (metadata 2.x) can be shared with users: the user is added
  to (or removed from) the folder's metadata first, as the official client does (`ncsync
  sync --e2ee-share PATH=USER` / `--e2ee-unshare` on the command line).
- Files dropped into an encrypted folder through a secure file drop link are moved into the
  folder at the next sync, and folders with 1.x metadata are migrated to 2.x when the server
  supports it, as the official client does.

## 0.1.0-beta.7 (2026-12-13)

- Fixes from a Windows desktop test pass: the `User-Agent` names the real system (it always said
  "Linux"; the server shows it in the device list and on the Login Flow page);
  emoji (status messages, predefined statuses) are drawn instead of empty boxes; folder
  paths are shown relative to the home folder with the system's separators, as upstream;
  the banner and info bar wrap instead of hiding their "Dismiss" button in a narrow window;
  the Talk reply field no longer pushes its "Send" button out of the card; items left out
  with a reason (a symbolic link or junction, a file on the ignore list, a locked file, a
  soft error) are listed in the activity as "Not synced", as upstream.
- Linux file managers: the official client's socket API (`$XDG_RUNTIME_DIR/nc-client/socket`)
  and its extensions. Nautilus, Nemo and Caja (`file-manager/install.sh` in the Linux
  archive) and Dolphin (`contrib/linux/dolphin`, to build) show the sync status emblems and
  an "nc-client" menu: activity, open in browser, share options, copy internal link, and
  for virtual files "Make Always Available Locally" and "Free Up Local Space".
- The account wizard offers "Virtual files — Download files on-demand" first, selected by
  default, as upstream (on Windows; elsewhere with `showExperimentalOptions=true`). Adding a
  virtual files folder checks that the location can hold one (drive root, non-NTFS or
  network volume), as the wizards do upstream.
- Symbolic links, ported from the official client 35.0.5 (all modes): nothing is
  downloaded, uploaded, renamed, created or deleted through a symbolic link or a Windows
  junction inside the sync folder, even when a folder is replaced by one in the middle of
  a sync; a stale record for a link is dropped and the server folder comes back once the
  link is removed; deleting a link removes the link, never what it points to; the folder
  watcher no longer follows links.
- The invalid file name dialog works as upstream's: it says whether this computer or the
  server refuses the name, lists the server's forbidden characters, names and extensions
  (`forbidden_filename_*` capabilities), checks that the server lets you rename the file,
  renames it on the server when the server has it (else locally) and refuses a name already
  taken there; "Use invalid name" keeps a name with spaces around it (except on Windows).
- Packages: a macOS disk image (signed and notarized at a release), an AppImage of
  `nc-client` for Linux x86_64 and aarch64 (its autostart entry starts the AppImage), and
  the Windows installer opens on a welcome page with its own picture.
- "Edit locally" from the server's web interface (`nc://open/…` links), as upstream: the
  server confirms the link, the file is synced alone (its folder too if needed) and locked
  when the server has file locks, then opened; `nc://login/server:<url>` opens the account
  wizard on that server. Linux registers the links in the desktop entry (and with
  `xdg-mime` inside the AppImage), the Windows installer for the user, macOS in the app
  bundle.
- Sharing, as upstream's share dialog: "Share…" on a file activity opens the shares of the
  synced file — public links (label, note, password, expiration, hide download, file
  drop / view only / upload and editing for folders), the internal link, user, group,
  mail and federated shares found by searching the server (with "Search globally"), and
  the passwords and expiration dates the server enforces.
- Windows virtual files: the shell extensions (`nc_shellext.dll`) show the locked and
  shared states in Explorer's "Status" column and the server's thumbnails of files that
  are not on the disk.
- Assistant: when the server has the Assistant app, the account page opens an Assistant
  page (chat conversations, or the other text tasks the server offers).
- First start: the folders of the official Nextcloud client can be imported with their
  accounts (the syncs go on where it stopped); the official client must be closed.
- Talk: reply to a chat message from its notification in the Activity list, and an
  incoming call window with a ringtone (Answer opens the browser, Decline closes it; it
  closes by itself once you joined, the call ended, or after a minute).
- Update check, as upstream's passive notifier: at start and every 10 hours (or by hand
  from the Info page), the newest GitHub release of the chosen channel (stable or beta) is
  announced with its download page. Nothing is downloaded or installed.
- Linux: the sync folders appear in GNOME Files' sidebar (libcloudproviders), with their
  status and the official client's menu, once `share/cloud-providers/io.github.le_syl21.nc_client.ini`
  of the archive is copied to `/usr/share/cloud-providers/`.
- Windows: the administrator policies of the official client
  (`Software\Policies\Nextcloud GmbH\Nextcloud`, user or machine) override the big folder
  limits and the external storage confirmation, as in the official client.
- Windows: each sync folder has its entry in Explorer's navigation pane, as with the
  official client (the "Show sync folders in Explorer's navigation pane" option of the
  Advanced settings, on by default).
- User status, as upstream's status window: the account page shows the status (online,
  away, busy, do not disturb, invisible, with its message) and "Set status…" sets it,
  with the server's predefined messages and a time to clear it.
- Unified search, as upstream: a "Search" page asks every search provider of the server
  (files, apps, comments, Talk, Deck, calendar, mail…), shows three results per provider
  with "Show more" and paging, and filters by type, date and person; a synced file result
  opens its local folder, anything else the browser.
- macOS: notifications go through the system's notification center
  (`UNUserNotificationCenter`) when `nc-client.app` runs, as upstream: permission asked at
  start, banners shown even while the app is in front.
- Fixed: `nc-client --background` (the autostart entry) showed the window at start; it
  now starts in the tray only, as upstream.
- Fixed: nothing was ever copied to the clipboard (internal link from the file managers'
  menu and the share dialog, share links, passwords), and pasting into the window did not
  work: the clipboard support of the GUI toolkit was not built in.
- Fixed: on the Activity page, "There are unresolved conflicts in <long path>" widened the
  page, which cut the rows and the "Resolve conflicts" button at the window's edge.
- Fixed (Windows): the client told the server it ran on Linux (user agent of the Login
  Flow page and of every request).
- Fixed (Windows): status emoji were drawn as empty boxes; folder paths were shown as
  `C:/Users/…` (now relative to the home folder with native separators, as upstream) and
  the share dialog mixed `/` and `\`.
- Fixed: items that are not synced (ignored with a reason, soft errors, locked files,
  restorations) are listed as "Not synced" in the Activity page, as upstream, instead of
  only turning the account to a warning.
- Fixed: the Talk reply row and long banners no longer spill out of their card.

## 0.1.0-beta.6 (2026-12-13)

- **Virtual files**, the official client's behaviour (`docs/vfs-plan.md`):
  - Windows virtual files (`wincfapi`, Cloud Files API): placeholders in Explorer, hydration
    when a file is opened, folders populated when first listed, Explorer's "Always keep on
    this device" and "Free up space", the folder registered as `nc-client` under "This PC"
    with the folder's name. Folders added with virtual files on Windows use this mode, as
    upstream (`--isvfsenabled 1`, the folder wizard checkbox, shown by default and disabled
    for a drive root); a suffix folder is upgraded to it at start.
  - Takeover and handback of Windows virtual files folders: the official client's Explorer
    registration is kept aside and put back; walked in a Windows 11 virtual machine against
    the official client 35.0.5, with no transfer either way and every pin kept.
  - Suffix virtual files (`name.nextcloud`, the official client's experimental mode on Linux
    and macOS): `ncsync folder add --virtual-files`, `ncsync folder vfs F on|off`,
    `ncsync availability`, `ncsync hydrate`, the folder menu entries and the wizard checkbox
    with `showExperimentalOptions=true`; `nc-client` opens `.nextcloud` files.
  - The upstream virtual files tests are ported (`testsyncvirtualfiles.cpp`,
    `testsynccfapi.cpp`, the VFS rows of other tests).
- `navigationPaneClsid` and `securityScopedBookmarkData` are kept when our client saves a
  folder taken over from the official client.
- `nc-client`: the folder menu button stays visible with long local paths.

## 0.1.0-beta.5 (2026-12-10)

- **Windows, after a walk in a Windows 11 virtual machine:**
  - `nc-client` draws with wgpu (Direct3D 12, or Microsoft's WARP software adapter) instead
    of OpenGL: without a GPU driver (virtual machines, Remote Desktop) Windows only offers
    OpenGL 1.1, and beta.4 exited at start.
  - Desktop notifications show: the client registers its AppUserModelID (name and icon) in
    the user's registry before its first toast; Windows filed them silently before.
  - A per-user installer (`nextcloud-client-rs-windows-x86_64-setup.exe`, signed, no
    administrator rights): Start-menu shortcut, "Installed apps" entry, an uninstaller that
    keeps the configuration and the synced files.
  - `nc-client.exe` carries its icon and version information.
  - The journal inode is the 48-bit file index, as upstream computes it: after a takeover
    or a handback, the other client no longer rewrote the metadata of every file, and
    renames across the switch are detected.
  - Takeover and handback walked against the official client 35.0.5 (app password read from
    the Credential Manager, journal reused: no transfer). A folder with virtual files, the
    official default on Windows, is refused with the way out (turn them off in the official
    client first).
  - `--config`, `--socket`, `--official-config` and `--from` help texts give the default
    paths of each system instead of the Linux ones.

## 0.1.0-beta.4 (2026-12-10)

- **`nc-client`, the desktop client (phases P4 to P7 of `docs/gui-plan.md`).** A new
  crate, `nc-gui` (egui), and a new program, `nc-client`: the official client's settings
  window and tray icon on top of the same engine, in process or attached to a running
  `ncsyncd` (every operation goes through the engine's control requests).
  - Tray: state icon and tooltip (coloured or monochrome), menu with each account's
    folders, apps, notifications and recent activity, pause and resume all, a second
    launch shows the window, launch on startup (XDG autostart, Run key, LaunchAgent).
  - Account wizard: server, Login Flow v2 (with the link to copy for another device) or an
    app password, then the local folder and "Choose what to sync"; the same browser page
    signs an account in again when its app password is rejected.
  - Window: overview, one page per account (connection and quota, folders with live
    progress and their menu, big-folder and external-storage prompts, add a folder sync
    connection, bandwidth limits, log in and out, remove), the folder wizard, the selective
    sync tree, the ignored-files editors, General (theme, zoom, language, monochrome icons,
    notifications), Advanced (big folders, move to trash, poll interval, logs and debug
    archive) and Info.
  - Activity: sync errors, conflicts (keep local, server or both), invalid names and case
    clashes to rename, the server's notifications with their actions and the activity
    stream; desktop notifications for errors and conflicts, big folders, server
    notifications and the quota thresholds.
  - English and French.
  - New engine requests for it: `list-remote`, `create-remote-folder`, `get-settings`,
    `set-settings` and `ocs`.
  - Packages: the Linux archives now carry `nc-client` with its `.desktop` file and icon;
    new Windows (`.zip`, signed) and macOS (`nc-client.app`, signed and notarized)
    archives with the three programs.
  - Tests: unit and `egui_kittest` tests, and a container bench (`tools/guitest`) that
    checks the tray over D-Bus, the attached mode and a full walk-through of the wizard
    and pages against the integration server, driven by egui-mcp.

- **Windows and macOS build (phases P1 and P2 of `docs/gui-plan.md`).** New crate
  `nc-platform`, the only one allowed `unsafe` (Win32 calls, descriptor registration). The
  control endpoint uses `interprocess` (Unix socket, Windows named pipe), the lock file no
  longer reads `/proc`, config and state paths come from `dirs` off Linux, the macOS journal
  key is NFC-normalized as upstream does, the official client's configuration is looked up
  in its Windows and sandboxed macOS locations, credentials use the Windows Credential
  Manager (takeover reads QtKeychain's `Nextcloud_<key>` item) and the macOS keychain, and
  `trash` gets `coinit_multithreaded`. Windows engine: verbatim long paths, file index as
  inode, hidden and read-only attributes, share-mode lock detection, FAT journal mode, a
  `ReadDirectoryChangesW` folder watcher ported from `folderwatcher_win.cpp` with lost-change
  handling, Ctrl events in `ncsyncd`. CI lints and tests on `windows-2025` and `macos-15`.

- **One program per configuration.** `ncsyncd` takes an exclusive lock on its
  configuration file (`instance-<hash>.lock` in its state directory) before reading it; a
  second `ncsyncd` on the same file is refused and names the pid holding it. The OS frees
  the lock on any exit, crashes included. The control socket is now named after the same
  hash (`$XDG_RUNTIME_DIR/ncsyncd/<hash>.sock`, `/run/ncsyncd/<user>/<hash>.sock`);
  `ncsync status|pause|resume|sync-now` find it from the configuration (new `--config`) or
  take `--socket`. Rust 1.89 is now needed.
- **Engine API for a GUI (phase P0 of `docs/gui-plan.md`).** The control socket carries an
  event stream (`subscribe`; `ncsync events` prints it) and the GUI's operations: add and
  remove accounts (also by Login Flow v2), sign in and out, add and remove folders,
  bandwidth limits. `nc_daemon::client` gives a GUI one engine interface, in process or
  attached to a running `ncsyncd`; `nc_daemon::tray_status` ports the tray state and
  tooltip.
- A missing or refused credential is no longer silently dropped by the daemon: it is logged
  with how to fix it, sent to subscribers, and the systemd `STATUS` line names the accounts
  that need to sign in.

## 0.1.0-beta.3 (2026-10-08)

- **Live reload of `ncsyncd`.** `ncsync account add|remove`, `folder add|remove`,
  `takeover` and `handback` tell a running daemon to re-read its configuration (a new
  `reload` control request; no daemon, no error) and print whether it did. New accounts and
  folders are added and scheduled, removed ones stop: a running sync is aborted and the
  journal is only wiped (`folder remove`) or closed and kept (`handback`, hand edits) once
  the engine is back; the request is answered then. SIGHUP (`systemctl reload`) now does
  the same full reload instead of re-reading the credentials only, and tells systemd
  `RELOADING`/`READY`.
- **`ncsync account remove <id> [--force]`**, like the official client's "Remove account"
  (`AccountManager::deleteAccount`): refused while folders use the account (or a taken-over
  folder belongs to it) unless `--force`, which removes them too (files kept, journals of
  taken-over folders kept); the app password is revoked on the server
  (`DELETE ocs/v2.php/core/apppassword`, best effort) unless the official client has the
  same account, then forgotten (keyring service `ncsyncd`, the password file `ncsync`
  wrote); the official client's keyring is never touched, and systemd credentials or
  password files of your own are left in place and named.
- **`ncsync folder exclude|include|excluded <folder> <subfolder>...`**: selective sync
  ("Choose what to sync") from the command line, with upstream's
  `FolderStatusModel::slotApplySelectiveSync` semantics (white list, undecided list,
  remote and local rediscovery of the changed paths, immediate sync). It goes through the
  running daemon (a new `selective-sync` control request), which holds the journal, or edits
  the journal directly when no daemon syncs the folder.
- A folder removed while it syncs no longer has its journal deleted under the running
  engine (remote wipe included): the wipe waits for the engine to stop; and a folder
  removed right after its sync no longer keeps the next syncs from starting (upstream's
  `_currentSyncFolder` is a `QPointer`, cleared when the folder is deleted).

## 0.1.0-beta.2 (2026-10-08)

First beta tested on a real desktop (Secret Service keyring, systemd user unit, inotify,
Login Flow v2 by QR code) against a Nextcloud 35 server.

- Login Flow v2: the poll's 404 while the user has not logged in yet is a debug line, not
  two warnings every 3 s in the terminal (upstream logs it as a warning, which only reaches
  its log file).

## 0.1.0-beta.1 (2026-10-08)

First public version: an unofficial Rust port of the sync engine of the
Nextcloud desktop client v34.0.5, for Linux.

- **`ncsync sync`**: one-shot synchronization at `nextcloudcmd` parity (same
  options, same journal `.sync_xxxxxxxxxxxx.db`), including `nextcloudcmd`'s
  account provisioning mode (`--userid`), with Login Flow v2 (link and QR
  code in the terminal) when no app password is given.
- **`ncsyncd`**: the headless daemon with the official client's sync logic:
  inotify folder watcher, notify_push or etag polling, scheduling and
  back-off, several accounts and folders, the `nextcloud.cfg` configuration
  format, server-side file locking for office documents, remote wipe, client
  status reporting; systemd user service and `ncsyncd@` system template
  (`Type=notify`, watchdog, `ImportCredential=`).
- **`ncsync account|folder|takeover|handback|status|pause|resume|sync-now`**:
  configuration, folder takeover from and hand-back to the official client,
  daemon control.
- 384 of the 472 upstream test functions of the covered files ported and
  passing (88 not applicable, none pending); 0 differences with
  `nextcloudcmd` v34.0.5 in the 19-step side-by-side bench and its round trip
  (see docs/test-parity.md).
- Not supported: virtual files, end-to-end encryption, Windows and macOS;
  bulk upload is ported but off, as upstream. See the README's Limitations.
- Release binaries for Linux x86_64 and aarch64 (glibc 2.35 or later), with
  the systemd units, `SHA256SUMS`, and
  GitHub build provenance attestations.
