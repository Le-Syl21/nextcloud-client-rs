# GUI and multi-OS plan

Status: study, 2026-11-02. P0 and P1 (§9) are implemented, P2 is largely
implemented (2026-11-03): see the notes there for what is left.

Goal: a real multi-OS (Linux, Windows, macOS) desktop client. A new GUI
binary built with egui/eframe 0.37 on the glow backend, with a light, dark or
automatic theme and a system tray icon that shows the sync state. Like the
official client, the GUI runs the sync engine **in its own process**.
`ncsyncd` stays as the headless server daemon. Both use the same
`nextcloud.cfg`-format configuration, and a guard stops both from running on
the same configuration. Packaging ships two downloads per OS: `-cli`
(`ncsync` + `ncsyncd`) and `-gui`.

The visual design is our own, not a pixel copy. Behaviour follows the
official client: the same screens and actions, the same state logic, the same
configuration keys.

Reference: [nextcloud/desktop](https://github.com/nextcloud/desktop) tag
**v34.0.5** (commit `62ebad6043b1e7c8e319f41be25d41f5a2c733e5`).
`UP/` below means that tree, for example a shallow clone at
`~/.cache/claude-work/nextcloud-desktop-34.0.5`. Crate versions were checked
on crates.io on 2026-11-02.

Contents:

1. [Summary and recommended decisions](#1-summary-and-recommended-decisions)
2. [Architecture](#2-architecture)
3. [Inventory of the official GUI](#3-inventory-of-the-official-gui)
4. [Tray behaviour](#4-tray-behaviour)
5. [Desktop notifications](#5-desktop-notifications)
6. [Linux-only code in our crates, and how to port it](#6-linux-only-code-in-our-crates-and-how-to-port-it)
7. [Upstream tests that become applicable](#7-upstream-tests-that-become-applicable)
8. [Crate choices for the GUI](#8-crate-choices-for-the-gui)
9. [Phased implementation plan](#9-phased-implementation-plan)
10. [Decisions](#10-decisions)

---

## 1. Summary and recommended decisions

### What the official v34 GUI really is

v34 changed the shape of the client, and the plan follows that shape:

- **There is no tray window any more.** `Window.qml` and `MainWindow.qml`
  are gone. The tray opens a **native menu**: a `QMenu` on Linux and
  Windows (`UP/src/gui/trayaccountpopup_qt.cpp`), a borderless `NSPanel` on
  macOS (`UP/src/gui/macOS/trayaccountpopup/`). It has one submenu per
  account, then Add account, Pause or Resume all, Settings and Quit.
- What the tray window used to show is now in separate windows, one per
  account: **Activities** (sync status bar plus the activity list),
  **Search**, **Assistant** and **User status**.
- **The "main dialog" is the Settings dialog** (`Systray::showWindow()`
  only emits `openSettings()`). Its sidebar lists the accounts, then
  "Add account", then **General / Advanced / Info**.
- **The account wizard is QML only** (`UP/src/gui/wizard/`). The old
  QWizard pages are no longer compiled.
- **Proxy and bandwidth settings are per account** (a "Connection settings"
  dialog opened from the account page). There is no Network tab any more.

A native tray menu maps well onto Rust tray crates (StatusNotifierItem +
DBusMenu on Linux, Win32 menus, NSMenu). It also avoids the problem upstream
has on Wayland, where a positioned popup cannot be created.

### Recommended decisions

| Topic | Recommendation |
|---|---|
| GUI toolkit | `eframe` 0.37 with `glow`, `persistence` and `accesskit`; `egui` 0.37 with `monochrome_emoji_fonts`; the theme, zoom and i18n patterns of PinReady and SSR. |
| Window model | **One main window** with a sidebar: per-account Activity, per-account Account, General, Advanced, About. Dialogs are egui modals inside it. "Hide to tray" uses `CancelClose` + `Visible(false)`: eframe 0.37 keeps running `App::logic()` while the window is hidden, so tray events are still handled. Upstream's separate windows become pages. This is a layout choice, not a functional change. |
| Tray | **`tray-icon` 0.26.1** on all three OS. On Linux use `default-features = false, features = ["ksni"]`: StatusNotifierItem over D-Bus on its own worker thread, **with no GTK and no libappindicator**. On Windows and macOS, create it on the eframe main thread, where winit already runs the message loop. Menus come from `muda` 0.21. |
| Engine embedding | The engine runs on **its own thread** with the existing current-thread tokio runtime + `LocalSet` (`FolderMan` is `!Send`). The GUI sends `Event::Control` requests on the existing channel and receives a **new `UiEvent` broadcast** (folder state, progress, completed items, errors, prompts). Each event calls `ctx.request_repaint()`. |
| ncsyncd / GUI guard | An **exclusive OS file lock** per configuration file (`std::fs::File::try_lock`, stable since Rust 1.89; `fs4` 1.1.0 otherwise), taken **before** `startup::setup`. The control endpoint name is derived from the same hash. The OS releases the lock on a crash, so there is no stale-lock logic. |
| Single instance (GUI) | The same lock. A second GUI launch connects to the control endpoint, sends `Show` and exits, which is what upstream's KDSingleApplication does. |
| Control endpoint | **`interprocess` 2.4.7** (`tokio` feature): Unix sockets on Linux and macOS, named pipes on Windows with an owner-only security descriptor. |
| Platform code | A new **`nc-platform`** crate. It is the only crate with `#![allow(unsafe_code)]` and gives a safe API over the Win32 and Apple calls that have no safe wrapper (hidden and read-only attributes, ACLs, `ReadDirectoryChangesW`, `GetVolumeInformationW`, Restart Manager, FSEvents). It mirrors upstream's `filesystembase.cpp`, `utility_win.cpp` and `utility_mac.mm`. The rest of the workspace keeps `unsafe_code = "deny"`. |
| Folder watcher | Port **`folderwatcher_win.cpp`** (40 to 64 KiB buffer, `ERROR_NOTIFY_ENUM_DIR` → lost changes) and **`folderwatcher_mac.cpp`** (FSEvents flags, NFC) the way inotify was ported. `notify` 8.2.1 is not faithful on Windows: it uses a fixed 16 KiB buffer and gives no lost-changes signal. |
| Keychain | `keyring-core` 1.0.x with per-target stores: `windows-native-keyring-store` 1.1.0, `apple-native-keyring-store` 1.0.2 (feature `keychain`), `zbus-secret-service-keyring-store` 1.0.1. Reading the official client's entry during takeover goes through `get_secret()` (raw UTF-8), never `get_password()`. |
| Notifications | `notify-rust` 4.18 (Linux, pure zbus) and `tauri-winrt-notification` 0.8.1 (Windows toasts; needs an AppUserModelID on a Start-menu shortcut). On macOS, `notify-rust` (via `mac-notification-sys`) for v1, then `UNUserNotificationCenter` through `objc2-user-notifications` in `nc-platform`. |
| Autostart | Our own small module, faithful to upstream: the HKCU `Run` key (`windows-registry` 0.100), an XDG autostart `.desktop` file, and a macOS LaunchAgent plist (upstream uses `SMAppService`, which needs a bundled, signed app; that can come later via `objc2-service-management`). |
| Open URL / folder | `opener` 0.9 with `reveal`: browser, file manager, and "show in folder" with the file selected. |
| File dialogs | `rfd` 0.17 with `xdg-portal` (no GTK), as SSR does. |
| GUI tests | `egui_kittest` 0.37 in CI on all three OS (AccessKit queries, no GPU), plus `egui_mcp` against the live app: Linux in an Xvfb container (as for clap-adn and SSR), Windows in the GPU-passthrough VM. |

Section 10 lists what needs Sylvain's decision: the product name and
binaries, the configuration directory, whether the GUI may attach to a
running ncsyncd, how macOS gets tested, reuse of the official translations,
and installers.

---

## 2. Architecture

### 2.1 Crates

```
nc-journal  nc-dav  nc-sync          (engine, unchanged API; platform fixes from §6)
nc-platform                          NEW: safe wrappers over Win32 / Apple APIs (unsafe allowed here only)
nc-daemon                            FolderMan, accounts, config, control, takeover (+ UiEvent bus, guard)
ncsync      ncsyncd                  CLI and headless daemon (unchanged roles)
nc-gui                               NEW: library with the egui app (screens, tray, notifications)
nc-client                            NEW: thin main() of the GUI (§10, D1)
```

Keeping the GUI in a library crate lets `egui_kittest` tests drive the real
screens without a window.

### 2.2 Threads and data flow

```
 main thread (winit / eframe)                    engine thread (tokio current-thread + LocalSet)
 ─────────────────────────────                   ────────────────────────────────────────────────
 App::logic()  ← tray / menu events (crossbeam)  FolderMan::handle_event(Event)
 App::ui()     → egui screens                    nc-sync engines, watchers, push, timers
   │   Event::Control(Request, oneshot) ───────▶ control::handle (Pause/Resume/SyncNow/...)
   │   GuiRequest (add account, add folder, …) ▶ manage.rs / folder_man.rs
   ◀── broadcast<UiEvent> + ctx.request_repaint()  FolderMan emits UiEvent
 tray-icon (Win/mac: main thread; Linux: ksni worker thread)
```

- Today `nc-daemon/src/daemon.rs:165-252` `run()` already takes the event
  channel and hooks. It must lose its headless-only parts: `sd_notify`, the
  watchdog and the signal handlers move into ncsyncd-only `DaemonHooks`.
- **Inbound** already exists: `Event::Control(control::Request,
  oneshot::Sender<Response>)` with `Status`, `Pause`, `Resume`, `SyncNow`,
  `Reload` and `SelectiveSync` (`control.rs:37-75`). These are serde types,
  so the GUI can send them in-process, with no socket. They need extending
  with the GUI's operations: add or remove an account, add or remove a
  folder, sign in or out, network limits, accept a prompt.
- **Outbound is missing.** Engine signals (`FolderEvent::{EngineStarted,
  ItemCompleted, TransmissionProgress, SyncError, NewBigFolder,
  ExistingFolderNowBig, AllFilesDeletedRestore, LockFileDetected, …}`,
  `event.rs:62-104`) are consumed inside `FolderMan` and nothing goes out.
  Add a `tokio::sync::broadcast<UiEvent>`, or an observer trait, fed from
  `FolderMan::handle_event`, with:
  `FolderSyncStateChanged`, `Progress` (a summary of `ProgressInfo`),
  `ItemCompleted` (feeds the activity list), `SyncError`,
  `AccountStateChanged`, `ConflictsChanged`, `QuotaChanged`,
  `CredentialsNeeded`, and prompts that carry a reply channel:
  `NewBigFolder`, `AboutToRemoveAllFiles`, `SslErrors`,
  `ProxyAuthRequired`.
- **An existing bug to fix first:** `FolderMan::take_requests()`
  (`folder_man.rs:181`) is never called, so
  `ManagerRequest::CredentialsNeeded` is silently dropped today, in ncsyncd
  too. The GUI needs it to open the re-authentication window.
- The mass-deletion and big-folder prompts are answered from the
  configuration today (ncsyncd has no user to ask). In the GUI they become
  modal dialogs, as in upstream `Folder::slotAboutToRemoveAllFiles`
  (`UP/src/gui/folder.cpp:1786`).
- Logs: ncsyncd logs to stderr/journald. The GUI needs upstream's log
  behaviour: a temporary log directory, one file per sync run, compression,
  expiry (`logToTemporaryLogDir`). Either write a small `log::Log` backend
  that reproduces it, or use `flexi_logger` 0.31.10.

### 2.3 Configuration and the guard

- The GUI and ncsyncd read and write the same file format (`nextcloud.cfg`
  groups and keys, through `ini-preserve`). Which file the GUI uses is
  decision D2 (§10): the ncsyncd file, so the GUI can take over from the
  daemon, or attach to a running one (D3).
- Guard (shared by both programs, in `nc-daemon`):
  1. Canonicalize the configuration path and hash it (md5, as the journal
     name is made).
  2. Open `<state_dir>/instance-<hash>.lock` and **`try_lock()`** it
     (flock on Unix, `LockFileEx` on Windows). Keep it open for the whole
     life of the process. Write `pid` and the program name into it so the
     refusal message can say who holds it.
  3. Do this **before** `startup::setup` (today the socket check in
     `control::serve` runs after setup and is per user, not per config:
     `control.rs:254-261`, `ncsyncd/src/main.rs:177-184`).
  4. Name the control endpoint after the same hash
     (`$XDG_RUNTIME_DIR/ncsyncd/<hash>.sock`, `\\.\pipe\ncsyncd-<user>-<hash>`,
     macOS: under `dirs::data_local_dir()`, keeping `sun_path` under 104
     bytes).
  5. If the lock is held by another GUI, send `Show` (single instance). If
     ncsyncd holds it, the GUI attaches to it as a remote client over the
     control endpoint (decision D3): same pages, same operations, the
     daemon does the work.
- The journal's `PRAGMA locking_mode=EXCLUSIVE` stays as the last line of
  defence, and the refusal of folders that the official client also lists
  (`startup.rs:221-237,343-358`) stays.

---

## 3. Inventory of the official GUI

Classification: **MUST** (v1), **LATER** (wanted after v1), **N/A** (outside
our scope: E2EE, macOS File Provider and sandbox, shell extensions and
socket API). Virtual files were N/A at first; they are done since the VFS
plan (`docs/vfs-plan.md`, V0-V5), and the rows below say where.

### 3.1 Summary table

| # | Screen | Upstream sources | Class |
|---|---|---|---|
| 1 | Tray menu (popup) | `src/gui/trayaccountpopup_qt.cpp`, `src/gui/tray/trayaccountmenupolicy.h`, `tray/usermodel.cpp`, `tray/trayaccountappsmodel.cpp`, macOS `src/gui/macOS/trayaccountpopup/*.mm` | MUST |
| 2 | Tray context menu | `src/gui/systray.cpp` `setupContextMenu` (l.575) | MUST |
| 3 | Activities window (status bar + activity list) | `src/gui/activity/qml/*`, `activitylistmodel.cpp`, `syncstatussummary.cpp`, `notificationhandler.cpp`, `WindowAccountHeader.qml` | MUST (Talk reply: done 2026-12-13, §10 "Talk"; file-details menu: done) |
| 4 | Settings dialog (container) | `settingsdialog.cpp`, `settingspanelstyle.cpp`, `settingsswitch.cpp` | MUST |
| 4.1 | Account page (folders, selective sync inline, status, quota, SSL button, log in/out, remove) | `accountsettings.cpp/.ui`, `folderstatusmodel.cpp`, `folderstatusdelegate.cpp`, `folderstatusview.cpp`, `tooltipupdater.cpp`, `sslbutton.cpp` | MUST (E2EE, File Provider panels: N/A; VFS: done, vfs-plan V2/V5) |
| 4.2 | General page | `generalsettings.cpp/.ui` | MUST |
| 4.3 | Advanced page | `advancedsettings.cpp/.ui` | MUST |
| 4.4 | Info page (about, legal, updater) | `infosettings.cpp/.ui`, `updater/*`, `legalnotice.cpp` | MUST (updater: done 2026-12-13, §10 "Updater") |
| 4.5 | Connection settings (per-account proxy and bandwidth) | `networksettings.cpp/.ui`, `accountmanager.cpp` l.49-57 | MUST |
| 5 | Account wizard (server, Login Flow v2, basic auth, sync options, advanced, proxy, client certificate) | `wizard/accountwizardcontroller.cpp`, `wizard/qml/*`, `owncloudsetupwizard.cpp` | MUST (virtual-files option: done, as SyncOptionsPage.qml) |
| 5b | Browser re-auth window | `wizard/browserreauthwindow.cpp`, `browserreauthcontroller.cpp`, `qml/BrowserReAuthWindow.qml` | MUST |
| 5c | HTTP password prompt (basic-auth accounts) | `creds/httpcredentialsgui.cpp` | MUST |
| 6 | Folder wizard ("Add Folder Sync Connection") | `folderwizard.cpp`, `folderwizardsourcepage.ui`, `folderwizardtargetpage.ui` | MUST |
| 7 | Selective sync dialog | `selectivesyncdialog.cpp` | MUST |
| 8 | Conflict dialog (one file) and Resolve conflicts (many) | `conflictdialog.cpp/.ui`, `conflictsolver.cpp`, `ResolveConflictsDialog.qml`, `ConflictDelegate.qml`, `syncconflictsmodel.cpp` | MUST |
| 9 | Invalid filename dialog | `invalidfilenamedialog.cpp/.ui` | MUST |
| 9b | Case-clash filename dialog | `caseclashfilenamedialog.cpp/.ui` | Done 2026-12-14: the activity's "Rename" opens it (both files, open links); the daemon's `CaseClashCheck`/`SolveCaseClash` run `CaseClashConflictSolver` |
| 10 | SSL error dialog "Untrusted Certificate" | `sslerrordialog.cpp/.ui` | MUST |
| 11 | Ignore list editors (global and per folder) | `ignorelisteditor.cpp/.ui`, `ignorelisttablewidget.cpp/.ui` | MUST |
| 12 | Log browser | `logbrowser.cpp` | MUST |
| 13 | Legal notice | `legalnotice.cpp/.ui` | MUST |
| 14 | Small dialogs: create folder, proxy auth, "Remove all files?", config downgrade, config access error, unsupported server / terms of service, logger messages | `foldercreationdialog.*`, `proxyauthdialog.*`, `proxyauthhandler.cpp`, `folder.cpp` l.1786, `application.cpp` l.202/l.840, `owncloudgui.cpp` l.301-324 | MUST |
| 14b | Legacy import / account selection | `accountmanager.cpp` l.257, `legacyaccountselectiondialog.cpp` | Done 2026-12-13 as an import from the official client through the takeover (§10 "Import from the official client") |
| 15 | User status window | `UserStatusWindow*.qml`, `EmojiPicker.qml`, `userstatusselectormodel.cpp` | Done 2026-12-13 (§10 "User status"): from the account page; no emoji picker |
| 16 | Unified search window | `src/gui/search/*` | Done 2026-12-13 (§10 "Unified search"): a "Search" page in the window; no result thumbnails |
| 17 | Assistant window | `AssistantWindow.qml` | Done 2026-12-13 as a page of the window (§10 "Assistant") |
| 18 | File details / sharing | `src/gui/filedetails/*`, `sharemodel.cpp`, `shareemodel.cpp`, `ocssharejob.cpp`, `sharemanager.cpp` | Done 2026-12-13 (§10 "Sharing"): the share dialog from a file activity; no file details header, no E2EE |
| 19 | File actions window, socket API shell integration, FinderSync, File Provider | `integration/FileActionsWindow.qml`, `socketapi/*`, `shellextensionsserver.cpp`, `macOS/*` | Partial: the socket API with the Nautilus/Nemo/Caja and Dolphin extensions on Linux and the cfapi shell extensions on Windows are done (2026-12-13, `docs/vfs-plan.md`); since 2026-12-14 the lock, leave share, file actions (window included), conflict and encryption entries, and the Explorer context menu handler (`NCContextMenu`); FinderSync and File Provider are not |
| 20 | Talk call notification popup (ringtone) | `tray/CallNotificationDialog.qml`, `callstatechecker.cpp`, `notificationsoundplayer*.cpp` | Done 2026-12-13 (§10 "Talk") |
| 21 | Edit locally (`nc://open/…`) | `editlocally*.cpp`, `urischemehandler.cpp`, `tray/EditFileLocallyLoadingDialog.qml` | Done 2026-12-13 (§10 "Edit locally"), without the loading dialog; `nc://login/server:` too |
| 22 | Governance labels | `GovernanceLabelsDialog.qml`, `governance/*` | LATER / N/A |
| 23 | Updater dialogs | `updater/ocupdater.cpp` (Sparkle on macOS) | Done 2026-12-13 as a passive notifier (§10 "Updater"): no download or install |
| 24 | Remote wipe (no screen) | `remotewipe.cpp` | MUST (already ported in `nc-daemon/src/remote_wipe.rs`) |
| 25 | libcloudproviders export (GNOME Files) | `src/gui/cloudproviders/*` | Done 2026-12-13 (§10 "libcloudproviders") |
| — | VFS dialogs, E2EE (mnemonic, encryption token), `PasswordInputDialog`, `AuthenticationDialog` (no caller) | `vfsdownloaderrordialog.*`, `mnemonicdialog.ui`, `tray/EncryptionTokenDiscoveryDialog.qml` | N/A |

### 3.2 Tray menu and context menu (MUST)

The popup is 320 px wide. Long texts are elided, with the full text in a
tooltip.

**Top level, in order:**

1. **One submenu per account.**
   - Label `"<display name> (<server>)"`, elided in the middle.
   - Icon: that account's sync-state icon.
   - Rebuilt on `aboutToShow`; opening it fetches an activity preview.
2. "**Add account**". Hidden when single-account branding already has an
   account.
3. **Global sync control** (`Systray::syncControlState()`):
   - "Pause sync for all" when every folder runs;
   - "Resume sync for all" when every folder is paused;
   - both when mixed;
   - nothing when there are no folders.
4. "**Settings**".
5. "**Quit**".

**Account submenu, connected account:**

- "Resolve: <alert>" when there is an account alert: sync conflicts,
  reauthorization required, terms of service. It opens Activities.
- "User status" heading plus the current status. Only with the
  `user_status` capability (here on the account page, with "Set
  status…", §10 "User status").
- "**Local folder**" ("Reveal in Finder" on macOS).
- "Assistant" if the server has it (here on the account page, §10
  "Assistant"), "Search" (the window's
  "Search" page here, §10 "Unified search").
- "**Apps**" submenu: the server's navigation apps (OCS
  `ocsnavigationappsjob`) with their icons, opened in the browser. When
  there are none: a disabled "No apps available".
- "**Notifications**" section: one entry per server notification,
  `"title: subtitle - <date>"`. If the notification has actions, a submenu
  with "Open" plus the server actions; "dismiss" calls
  `dismissNotification`.
- "**Recent activity**": up to 5 entries, or a disabled "No recent
  activity". Then "**More activity…**", which opens Activities.

**Account submenu, disconnected account:** "Local folder", and "**Log in**"
unless it is a public-share account.

**Context menu:**

- Linux: the same content as the popup.
- Windows: a short classic menu: "Add account" or "Open %1 Desktop",
  Pause/Resume (all), Settings, Help (opens `Theme::helpUrl`), "Exit %1".
- macOS: none; a right-click opens the same popup as a left-click.

### 3.3 Activities window (MUST)

One per account. Header: account avatar, name, server.

**Sync status bar** (`syncstatussummary.cpp`):

- Icon: ok, sync, pause, warning, error or offline.
- Status text: "All synced!", "Syncing changes", "Checking folder changes",
  "Syncing file %1 of %2", "Sync paused", "Some files couldn't be synced!",
  "Offline", "No synchronisation configured", "Reauthorization required".
- A progress bar while syncing.
- Detail text: "%1 of %2 · %3 left", "See below for errors/warnings",
  "You need to accept the terms of service".
- Buttons:
  - **Sync now**: shown when there is no conflict, no sync is running, and
    the account has a folder and is connected;
  - **Resolve conflicts**: when there are conflicts;
  - **Open browser**: when the terms of service must be accepted.

**Activity list** (`ActivityListModel`). Row types:

- server notifications (OCS);
- server activities (`ocs/v2.php/apps/activity/api/v2/activity`, fetched
  only while an activity surface is visible);
- local sync errors, conflicts, ignored and invalid files;
- the quota warning (opens Settings).

Each row shows an icon or thumbnail, the subject or message, a relative
time, "In <folder>", the server-defined action buttons (others in a context
menu), and **Dismiss** for notifications (OCS DELETE). There is also a
file-details menu, and a Talk inline reply (done 2026-12-13, §10 "Talk").

**Default click action** (`activitylistmodel.cpp` l.911):

- conflict → the conflict dialog for one file, or Resolve conflicts if
  there are several;
- case clash → the case-clash dialog;
- invalid name → the invalid-filename dialog;
- quota → Settings;
- otherwise → the local file, or else the link.

### 3.4 Settings (MUST)

**Container.**

- Sidebar: accounts (avatar + short name), "Add account", then General,
  Advanced, Info.
- Ctrl+W closes. **F12 or Ctrl+L toggles the log browser**.
- The geometry is saved (`[Settings] geometry`).
- When the last account is removed, the dialog hides and the wizard opens.

**Account page, folder list.**

*Root folder row:*

- the remote path (or the app name for `/`) and the local path;
- the status icon and text;
- while syncing: a progress bar, the overall text ("%5 left, %1 of %2,
  file %3 of %4", "Waiting for %n other folder(s)", "Preparing to sync",
  "Checking for changes in remote/local") and the current item ("Uploading
  foo, ↑ 1 MB/s");
- errors in red (a click opens Activities);
- "There are unresolved conflicts. Click for details.";
- a live tooltip (`ToolTipUpdater`);
- a "…" button that opens the context menu;
- a click expands the subfolder tree.

*Subfolders (inline selective sync):*

- tri-state checkboxes with "name (size)";
- once something is unchecked, a bar explains that unchecked folders will
  be **removed** locally, with **Cancel / Apply**;
- "Fetching folder list from server…" while loading, or the load error.

*Under the list:*

- an **Add Folder Sync Connection** button, disabled when disconnected;
- the big-folder and external-storage bar, with **Synchronize all /
  Synchronize none / Apply manual changes**.

*Root folder context menu* (`accountsettings.cpp` l.753):

- **Open folder**;
- **Edit Ignored Files** (`<folder>/.sync-exclude.lst`);
- **Create new folder**;
- **Choose what to sync**;
- **Force sync now** (labelled "Restart sync" while a sync runs);
- **Pause / Resume sync** (asks first if a sync is running);
- **Remove folder sync connection**, with the confirmation "This will not
  delete any files".

The VFS entries ("Availability", "Enable/Disable virtual file support")
are done (vfs-plan V2).

*Subfolder context menu:* Open folder, Edit Ignored Files, Create new
folder, Availability (VFS, vfs-plan V2). Encrypt (E2EE) is N/A.

*Shortcuts:* **F6** schedules the selected folder. **Ctrl+F6** clears its
blacklist, forces remote discovery, then schedules it.

**Account page, status panel.**

- SSL button: cipher tooltip and a menu with the server version and the
  certificate chain, each certificate with its details.
- Connection label, one of:
  - "Connected to <server> as <user>. (X of Y in use)" (the quota is
    shown only here in v34);
  - temporarily unavailable, maintenance mode, redirected or captive
    portal;
  - "Signed out", "Connecting";
  - "Unable to connect" plus the errors;
  - server configuration error, terms of service, unsupported version.
- A **Connection settings** button.

**Account page, actions:** **Log out / Log in** and **Remove account**
("Leave share" for a share account). The confirmation says the files are
not deleted. In v34 there is no "edit settings" or "fetch apps" button.

**General** (`[General]` keys):

| UI | Key | Default |
|---|---|---|
| Launch on system startup | `launchOnSystemStartup` + the OS autostart | turned on by the wizard |
| Use monochrome icons (tray) | `monoIcons` | false (true on macOS for the Nextcloud brand) |
| Show server notifications | `optionalServerNotifications` | true; the three switches below need it |
| Show chat notifications | `showChatNotifications` | true |
| Show call notifications | `showCallNotifications` | true |
| Show quota warning notifications | `showQuotaWarningNotifications` | true (80 %) |
| (macOS) Enable File Provider | `macFileProviderModeEnabled` | N/A |

Upstream has no language selector in the GUI (only `--language` and the
`language` key). We add one, as in our other apps, and add the theme
(light, dark, auto) and zoom. These are our own keys, in our own group,
so they never collide with upstream keys.

**Advanced:**

| UI | Key | Default |
|---|---|---|
| Ask before syncing new folders larger than N MB | `useNewBigFolderSizeLimit`, `newBigFolderSizeLimit` | true, 500 |
| Notify when synced folders grow over the limit | `notifyExistingFoldersOverLimit` | false |
| Stop syncing folders that grow over the limit | `stopSyncingExistingFoldersOverLimit` | follows the previous key |
| Server poll interval (hidden when notify_push is available) | `remotePollInterval` (ms, group `[Nextcloud]`) | 30000, minimum 5 s |
| Ask before syncing external storages | `confirmExternalStorage` | true |
| Move removed files to trash | `moveToTrash` | false |
| Show sync folders in Explorer's navigation pane | `showInExplorerNavigationPane` | Done 2026-12-13, Windows only (§10 "Explorer navigation pane") |
| Edit Ignored Files | global `sync-exclude.lst` in the config dir | — |
| Create Debug Archive | zip of the logs, config, journals (+wal/shm) and build info | — (`zip` 9.2.2) |

Several of these keys can be overridden by Windows policies
(`HKCU/HKLM\Software\Policies\<vendor>\<app>`): done 2026-12-13
(§10 "Windows policies").

**Info:**

- the about text (with our own wording: an unofficial client);
- Usage documentation;
- Legal notice;
- the updater group (channel, auto check, Check now; no Restart &
  update): done 2026-12-13 (§10 "Updater").

**Connection settings (per account):**

- Proxy: none, system, or manual (HTTP(S)/SOCKS5, host, port, optional
  user and password). The proxy password goes to the keychain under the
  `_proxy_password` suffix.
- Upload and download limits: none, or N KB/s.
- Keys in `[Accounts]`: `networkProxyType`, `networkProxyHostName`,
  `networkProxyPort`, `networkProxyNeedsAuth`, `networkProxyUser`,
  `networkUploadLimitSetting`, `networkDownloadLimitSetting`,
  `networkUploadLimit`, `networkDownloadLimit`. The legacy global `Proxy/*`
  and `BWLimit/*` keys are migrated (`migrateNetworkSettings`).
- `nc-daemon/src/network_limits.rs` already reads the limits.

### 3.5 Account wizard (MUST)

Steps `ServerStep → BrowserAuthStep | BasicAuthStep → SyncOptionsStep →
CompletedStep` (`accountwizardcontroller.cpp`). It opens:

- at startup without accounts;
- from "Add account";
- from a tray click with no account;
- from the `nc://login` URI;
- after the last account is removed.

If it is already open, it is brought to the front.

**Server page.**

- "Log in to %1", a server address field (or a list of predefined
  servers), "Log in", the error text, and "Checking server address…".
- Footer: Sign up, Self-host, **Proxy settings**.
- If TLS fails: "Connect to %1?" with **Cancel / Connect without TLS / Use
  client certificate** (a PKCS#12 file + password).
- Untrusted certificates go through the SSL error dialog.
- `DetermineAuthTypeJob` then picks Login Flow v2 or basic auth.

**Browser page (Login Flow v2).**

- "Switch to your browser", a busy indicator, and "Waiting for
  authorization…" / "Link copied to clipboard".
- Buttons Cancel / Copy link / Open.
- `nc-daemon/src/flow2auth.rs` already implements the flow.

**Basic auth page.** User and password, or the share password for a public
link. Errors: invalid WebDAV response, redirect, forbidden.

**Sync options page.**

- Avatar, name and server.
- "Synchronize everything" (with the size needed) or "Choose what to sync"
  (opens the selective sync dialog). "Virtual files — Download files
  on-demand" comes first and is the default when offered
  (`canUseVirtualFiles`: Windows, or `showExperimentalOptions` elsewhere).
- The local folder with Choose and the free space. Errors: not enough
  space, folder not chosen, folder not empty.
- Buttons Back, **Set up later** (account without a folder), **Advanced**
  (the big-folder limit and the external-storage confirmation), and Done.

**On finish:**

1. create the remote folder if needed;
2. create the local folder;
3. `addFolder`;
4. write the blacklist, and `"/"` to the whitelist;
5. turn autostart on;
6. show the tray menu.

`nc-daemon/src/account_setup.rs` already does most of this for
`ncsync sync --userid`.

**Re-auth window.** It opens when a Login Flow token is rejected ("You have
been logged out of your account %1 at %2"), and reuses the browser page.

### 3.6 Folder wizard and selective sync (MUST)

**Folder wizard**, three pages:

1. The local folder, validated by `FolderMan::checkPathValidityForNewFolder`.
   Warnings are shown in a yellow box.
2. The remote folder: a PROPFIND tree, a path entry, **Create folder**
   (MKCOL) and **Refresh**. Warnings: already synced, parent or child
   already synced.
3. Selective sync.

On accept (`accountsettings.cpp` l.918): mkdir, minimum folder permissions,
the fav link (Linux GTK bookmarks: `setupFavLink`), inherit
`ignoreHiddenFiles`, `addFolder`, blacklist/whitelist, schedule. Syncing is
disabled while the wizard is open.

**Selective sync dialog:** "Deselect remote folders you do not wish to
synchronize." A Name/Size tree with checkboxes, the loading, empty and
error states, and OK/Cancel. The output is the blacklist plus an estimated
size.

### 3.7 Conflicts, filename problems, certificates (MUST)

- **Conflict (one file):**
  - two cards (local and server) with a preview, mtime, size and an "Open"
    link each;
  - the OK button text follows the choice: Keep local / Keep server / Keep
    both / Keep selected.
- **Resolve conflicts (many):**
  - "%1 files in conflict", with "All local versions" and "All server
    versions" master checkboxes;
  - per-row local and server cards;
  - "Resolve conflicts" / "Cancel".
- **Invalid filename:**
  - the forbidden characters, basenames and extensions, taken from the
    server capabilities;
  - a new-name field with live validation (including a PROPFIND that the
    name is free);
  - **Rename file** (MOVE on the server, or a local rename) and **Use
    invalid name**.
- **Case clash:** the existing and clashing cards, a new name, and Rename.
  On Windows and macOS this goes with the case-clash conflict solver
  (§7).
- **Untrusted certificate:**
  - automatically rejected under HSTS;
  - otherwise lists the errors and, per certificate, CN, O, OU, C, the
    SHA-1/256/512 fingerprints, the validity dates and the issuer;
  - **Trust this certificate anyway** stores it per account
    (`CaCertificates`).
- **Ignore editors:**
  - the global one: "Sync hidden files" (`ignoreHiddenFiles` per folder)
    and a pattern table with "Allow deletion" (a `]` prefix);
  - system patterns are read-only;
  - the per-folder variant edits `<folder>/.sync-exclude.lst`.
- **Log browser:** "Enable logging to temporary folder"
  (`logToTemporaryLogDir`), Open folder, Close.

---

## 4. Tray behaviour

### 4.1 Icon states (`UP/src/libsync/theme.cpp` `Theme::syncStateIcon` l.717, `folderOfflineIcon` l.789)

| SyncResult status | Icon |
|---|---|
| Undefined | `state-warning` |
| NotYetStarted, SyncRunning | `state-sync` |
| SyncAbortRequested, Paused | `state-pause` |
| SyncPrepare, Success | `state-ok` |
| Problem (success with conflicts) | `state-warning` |
| Error, SetupError | `state-error` |
| disconnected, signed out | `state-offline` |

`state-info` exists but is never used. At startup the icon is offline
until the account is checked (`owncloudgui.cpp` l.106).

Flavours (`Theme::themeIcon(name, sysTray=true)`, l.292):

- `colored/` by default.
- With `monoIcons`: `white/` when the tray is dark, else `black/`.
  - Linux: `Utility::hasDarkSystray()` is always true
    (`utility_unix.cpp` l.141), so mono means white.
  - Windows: the
    `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\SystemUsesLightTheme`
    value decides (`utility_win.cpp` l.303).
  - macOS: `AppleInterfaceStyle`; a mono icon is a **template image**,
    tinted by the menu bar.
- The desktop icon theme wins if it provides `state-ok` and the others
  (`QIcon::fromTheme`).
- SVGs are rasterised at 16 to 256 px.

**For us:** draw **our own six state icons** (our design, not the Nextcloud
logo, as the README promises) in colour plus a monochrome template variant.
Ship them as SVG, rasterise them with `resvg` 0.49 at the sizes each OS
asks for:

- Windows: 16/20/24/32 depending on DPI;
- Linux: SNI `IconPixmap` with several sizes;
- macOS: 18/36 pt template.

Keep `monoIcons` and the same rules for choosing the flavour.

### 4.2 Aggregate state and tooltip (`ownCloudGui::slotComputeOverallSyncStatus`, `owncloudgui.cpp` l.326-532)

1. Any account not connected → offline.
   - Tooltip on Windows (128-character limit): "Disconnected from
     <names>".
   - Elsewhere: "Disconnected from accounts:" then one line per account,
     "Account %1: %2", plus its errors.
2. Every account signed out → offline, "Please sign in".
3. Every folder paused → pause, "Account synchronization is disabled".
4. Otherwise `FolderMan::trayOverallStatus` (`folderman.cpp` l.1790):
   - **One folder:** paused → Paused; Undefined → Error; **Problem shows
     as Success**.
   - **Several folders, by priority:** any error → Error; else any paused →
     Paused; else any running → SyncRunning; else any success → Success;
     else NotYetStarted.
   - Then success + unresolved conflicts → **Problem** (warning icon).
5. Tooltip (`trayTooltipStatusString`, l.1895):
   - Windows: the overall status only.
   - Elsewhere: one line per folder, `"<local path>: <message>"`
     ("Syncing %1 of %2 (%3 left)", "Last sync was successful.", "Sync
     finished with unresolved conflicts.", "Sync is paused.", …).
   - No folders: "There are no sync folders configured."
6. Recompute on a folder state change, an account state change, every
   progress update, and 2 s after `ProgressInfo::Done`.

The computation is pure. Put it in `nc-daemon` (or `nc-gui`) as a function
of the state snapshot and port it with unit tests. Upstream has no direct
test for it, so derive the tests from the code.

### 4.3 Clicks (`ownCloudGui::slotTrayClicked`, `owncloudgui.cpp` l.246-276, `tray/trayactivationpolicy.h`)

- **Left click** (and right click on macOS):
  - no account → the wizard;
  - else, if file-details windows are open → raise them;
  - else, if the popup is open → hide it;
  - else → show the popup (the menu).
- **Double click:** open the current account's local folder.
- **Middle click:** nothing.
- **No tray available** (`main.cpp` l.168-207): wait, retry for up to 30 s on
  XFCE with a "how to install a systray" message, then show Settings and
  retry the tray after 10 s.
- **Wayland:** the popup cannot be positioned, so Settings opens instead.
- **After an account is added**, the popup opens on its own.

### 4.4 Mapping onto tray-icon 0.26.1, per OS

The backends behave differently (from `tray-icon` 0.26.1 `src/lib.rs`
docs):

| | Linux (ksni backend) | Windows | macOS |
|---|---|---|---|
| Thread | own D-Bus worker thread; no GTK, no event loop needed | main thread, winit's message loop | main thread |
| Menu on right click | shown by the SNI host (DBusMenu); the app never sees the click | yes | yes |
| Menu on left click | not possible: the host sends `Activate` (left) and middle-click events | `menu_on_left_click` (default true) | default true |
| Double click event | no | yes (`TrayIconEvent::DoubleClick`) | no |
| Icon rectangle | empty (the protocol has none) | yes | yes |
| Template icon | — | — | `icon_is_template` |

Resulting behaviour:

- **Menu:** the same structure as upstream §3.2, built with `muda`.
  - There is no `aboutToShow` hook on every backend, so rebuild the menu
    when the model changes, throttled to at most once per second.
  - On ksni the menu is a snapshot: call `set_menu` again after a rebuild.
  - Recent activity (5) and the notifications come from the engine and OCS
    models, so the menu stays current without a pre-show fetch.
- **Linux:**
  - right click shows the menu (as upstream: the context menu equals the
    popup);
  - left click (`Activate`) opens the main window on the Activity page;
  - this also covers Wayland, where upstream falls back to Settings.
- **Windows:**
  - left and right click show the full menu;
  - double click opens the local folder;
  - upstream's short classic right-click menu (Open, Pause/Resume,
    Settings, Help, Exit) is a minor divergence. We can reproduce it only
    by switching menus with `set_menu` on click, which is racy. v1 keeps
    one menu and documents the difference.
- **macOS:** a template icon, and the menu on any click, as upstream.
- **No tray host:**
  - On Linux there may be no `StatusNotifierWatcher` (bare X11 window
    managers, GNOME without the AppIndicator extension). `ksni` 0.3.7
    reports this through its `Tray::watcher_offline` /
    `watcher_online` callbacks (`ksni-0.3.7/src/service.rs:95,145`), but
    tray-icon's ksni wrapper does not pass them on. So either check for
    `org.kde.StatusNotifierWatcher` on the session bus ourselves (zbus,
    already a dependency) or use `ksni` directly on Linux.
  - We then do what upstream does: keep the main window visible, show a
    one-time hint (with the GNOME extension), and pick the tray up again
    when a watcher appears.
- **Notification-area quirk (Windows 11):** new icons go to the overflow.
  Nothing to do in code, but the tests must click the overflow chevron
  (§9.2).

---

## 5. Desktop notifications

### 5.1 Events (upstream)

Everything goes through `Logger::postGuiLog` → `Systray::showMessage`
(`systray.cpp` l.1080).

1. **After each sync** (`Folder::createGuiLog`, `folder.cpp` l.456-569):
   **only errors and conflicts** are posted ("Sync Activity"; "%1 has a
   sync conflict…", "%1 and %n other file(s) could not be synced…"). No
   setting turns them off.
2. A new big folder or external storage was discovered ("Please go in the
   settings to select it"). Depends on `newBigFolderSizeLimit` and
   `confirmExternalStorage`.
3. An existing folder grew over the limit (`notifyExistingFoldersOverLimit`,
   mentions `stopSyncingExistingFoldersOverLimit`).
4. A previously excluded item was re-created. The folder watcher is
   unreliable ("Changes in synchronized folders could not be tracked
   reliably").
5. **Server notifications** (OCS `ocs/v2.php/apps/notifications/api/v2/notifications`):
   - **Polling:** every `notificationRefreshInterval` (default and minimum
     60 s, group `[Nextcloud]`), with a 15 s anti-spam window.
   - **Push:** polling stops while the notify_push websocket is up and
     resumes if it drops.
   - **Gating:** shown only if `optionalServerNotifications` is on, the
     account allows desktop notifications, the id was not shown already
     (the set is cleared one hour after the last notification), and the
     server's `shouldNotify` is not false.
   - **Text:** one notification shows its subject (plus the account name
     when there are several accounts); several show "%n notification(s)".
6. Talk chat (`showChatNotifications`) and calls (`showCallNotifications`,
   a QML popup with a ringtone, not an OS toast): done 2026-12-13 (§10
   "Talk").
7. Quota warnings at 80/90/95 % (`showQuotaWarningNotifications`).
8. Unsupported server version, terms of service.
9. Updater, edit locally, URI errors: LATER.

Most server notifications are also added to the Activities list and to the
tray "Notifications" section.

Our `nc-daemon` already has notify_push (`Push` events). It does not have
the OCS notifications or activity clients yet: they are new GUI-side work
in `nc-dav` (new jobs) and `nc-gui` (models).

### 5.2 Mechanism per OS

| OS | Upstream | Ours |
|---|---|---|
| Linux | D-Bus `org.freedesktop.Notifications.Notify`, app name, icon, hint `desktop-entry`, timeout -1, no actions (`USE_FDO_NOTIFICATIONS`) | `notify-rust` 4.18.2 (zbus, pure Rust), same hints |
| Windows | `QSystemTrayIcon::showMessage` (a toast on Windows 10+), no actions | `tauri-winrt-notification` 0.8.1. A toast needs an **AppUserModelID** registered by a Start-menu shortcut. The installer, or the first run, must create it, otherwise toasts are attributed to PowerShell or dropped. Fallback: the tray balloon. |
| macOS | `UNUserNotificationCenter` (`systray_mac_usernotifications.mm`): categories GENERAL, UPDATE (download action), TALK_MESSAGE (reply); authorization asked at startup | v1: `notify-rust` (macOS backend `mac-notification-sys`, `NSUserNotification`, deprecated but working). Done (2026-12-13): `objc2-user-notifications` 0.3.2 in `nc-platform`, used when the process is an app bundle with a bundle id (`nc-client.app`); the GENERAL notification only (UPDATE and TALK_MESSAGE come with the updater and Talk). |

`user-notify` 0.4.2 covers all three OS, but it is LGPL-3.0. Combined with
our GPL-2.0-or-later code, the binary would effectively be GPL-3.0. Avoid it
unless that is acceptable.

---

## 6. Linux-only code in our crates, and how to port it

### 6.1 The big picture

1. **Most "Unix" code already compiles on macOS.** `std::os::unix`,
   `rustix` fs/process, `tokio::net::UnixListener`, `tokio::signal::unix`,
   `nix` `user` and file modes all exist there.
   - **Linux-only:** inotify, `/proc`, `sd-notify`, systemd credentials,
     the XDG paths and the Secret Service.
   - **Windows** needs a split almost everywhere.
2. **`unsafe_code = "deny"` cannot cover the Win32 calls** that have no safe
   wrapper: `SetFileAttributesW`, deny-ACE DACLs, `ReadDirectoryChangesW`,
   `GetVolumeInformationW`, `RmGetList`. Isolate them in `nc-platform`.
3. **`trash` with `default-features = false` does not compile on Windows.**
   `trash-5.2.9/src/windows.rs:321-323` raises a `compile_error!` unless
   `coinit_multithreaded` or `coinit_apartmentthreaded` is enabled. Enable
   `coinit_multithreaded`: the trash calls run on the engine thread, not on
   winit's STA main thread.
4. **There is already a macOS break in an unmodified build.**
   `settings::LockFile` decides that a lock is alive by testing
   `/proc/<pid>` (`nc-daemon/src/settings.rs:976`) and reads the hostname
   from `/proc/sys/kernel/hostname` (`:940`). On macOS every lock therefore
   looks stale.
5. **The macOS journal key needs NFC.** Upstream normalizes the path to NFC
   before `c_jhash64` on macOS (`UP/src/common/syncjournaldb.cpp:1014-1018`).
   Ours does not (`nc-journal/src/journal/mod.rs:192-197`). Without it,
   takeover and the round trip with the official client break on macOS.

### 6.2 Inventory

Paths are relative to `crates/`. The last column is the approach we take.

#### Folder watcher

| Ours | Upstream Windows | Upstream macOS | Approach |
|---|---|---|---|
| `nc-daemon/src/folder_watcher/linux.rs` (inotify port: mask :34, `EINVAL` buffer doubling :353-366, overflow → `LostChanges` :375-377, `ENOMEM`/`ENOSPC` → unreliable :298-302); `folder_watcher.rs:61-63,416-418` (`Inotify` + `AsyncFd`); `daemon.rs:41-77` `inotify_watcher_factory()` | `UP/src/gui/folderwatcher_win.cpp`: one recursive `ReadDirectoryChangesW` on `CreateFileW(longWinPath, FILE_LIST_DIRECTORY, share RWD, BACKUP_SEMANTICS\|OVERLAPPED)` (:28-40); mask FILE_NAME\|DIR_NAME\|LAST_WRITE\|ATTRIBUTES (:63-68); buffer 40 KiB doubled to 64 KiB (:174-182); `ERROR_NOTIFY_ENUM_DIR` → `lostChanges` (:73,103-105) | `UP/src/gui/folderwatcher_mac.cpp`: `FSEventStreamCreate`, latency 0, `UseCFTypes\|FileEvents\|IgnoreSelf` (:101-107); `MustScanSubDirs\|KernelDropped\|UserDropped` → `notifyAll()` (:50-58); only Created/Removed/InodeMetaMod/Renamed/Modified/Cloned (:62-67); paths to NFC (:79) | A `WatcherBackend` trait. Ports on `windows-sys` 0.61.2 and `objc2-core-services` 0.3.2 / `fsevent-sys` 5.2.0 in `nc-platform`; the backends post to the existing channel from a thread. Rename the factory to `default_watcher_factory()`. `notify` 8.2.1 is not faithful on Windows (16 KiB buffer at `notify-8.2.1/src/windows.rs:40`, unwatches on error at :356-366). On macOS it is acceptable as a fallback but lacks `IgnoreSelf`. |
| `folder_watcher.rs:156-161` `file_names_equal` (case-sensitive) | `UP/src/common/utility.cpp:249-259` case-insensitive when `fsCasePreserving()` | same | Add the case-insensitive branch. Compare `\\?\` paths after `dunce` 1.0.5 `simplified`. |

#### Credentials

| Ours | Upstream Windows | Upstream macOS | Approach |
|---|---|---|---|
| `Cargo.toml` (only `zbus-secret-service-keyring-store`); `nc-daemon/src/credentials.rs:200-206` `KeyringStore::secret_service()` (callers `startup.rs:132,250-251`, `manage.rs:75`, `ncsync/src/config_cmds.rs:257`) | QtKeychain 0.15.0 (pinned by `nextcloud/craft-blueprints-kde@stable-34.0`), Credential Manager `CRED_TYPE_GENERIC`, `CRED_PERSIST_ENTERPRISE` | QtKeychain `keychain_apple.mm`: generic password, `kSecAttrService` = service, `kSecAttrAccount` = key, login keychain | Per-target dependencies: `windows-native-keyring-store` 1.1.0, `apple-native-keyring-store` 1.0.2 (feature `keychain`, not `protected`), the Secret Service store on Linux/BSD. `KeyringStore::native()`. |
| `credentials.rs:46,110-132` our own entries (service `ncsyncd`, user = `<user>:<url>/:<id>`) | — | — | Fine on every OS. The Windows store's target becomes `user.service`. App passwords are far below the 2560-byte blob limit. |
| `credentials.rs:543-592` `official_client_app_password()` (takeover: Secret Service search `user=<key>`, `server=Nextcloud`, base64 when `type=base64`) | Target name **`Nextcloud_<key>`**: upstream adds the app name because QtKeychain ≤ 0.16 ignores the service (`UP/src/libsync/creds/abstractcredentials.cpp:49-59`). The blob is **UTF-8**. QtKeychain ≥ 0.17 names it `<key>@<service>`. | service `Nextcloud`, account `<key>`, raw bytes; reading it from another binary triggers a keychain access prompt (item ACL) | Replace the attribute search with `official_item(key) -> Option<Vec<u8>>` per OS. On Windows, build with target `Nextcloud_<key>` (then `Nextcloud_<key>@Nextcloud`) and read with **`get_secret()`**: `get_password()` decodes UTF-16 and fails on QtKeychain's UTF-8. Keep the three key candidates (`credentials.rs:564-571`). |
| Not ported: `UP/src/libsync/creds/keychainchunk.cpp` (2048-byte chunks, at most 10, keys `<key>`, `<key>.1`, …) | used only for client-certificate PEMs and the proxy password, **not for the app password** | no chunking | Not needed for app-password takeover. Needed if client certificates are ported or the official proxy password is read. |
| `credentials.rs:10-25` (systemd credentials), `:526-541` (0o700/0o600 password file) | — | — | systemd part: `cfg(target_os = "linux")`. Modes: `cfg(unix)`. Windows files under `%LOCALAPPDATA%` inherit the profile ACL. |

#### Locations

| Ours | Upstream Windows | Upstream macOS | Approach |
|---|---|---|---|
| `nc-daemon/src/config_file.rs:288-311` (`$XDG_CONFIG_HOME/ncsyncd/ncsyncd.cfg`, `$XDG_STATE_HOME/ncsyncd`) | upstream config: `%APPDATA%\Nextcloud\` (roaming, `QStandardPaths::AppDataLocation`), migrated from `%LOCALAPPDATA%\Nextcloud` (`UP/src/libsync/configfile.cpp:350-375`) | `~/Library/Preferences/Nextcloud/` | `dirs` 7.0.0: `config_dir()`; state in `data_local_dir()` (`state_dir()` is Linux-only). Do not use `directories::ProjectDirs`: on Windows it appends `\config`. |
| `config_file.rs:345-349` `official_client_config_file()` | `%APPDATA%\Nextcloud\nextcloud.cfg` = `dirs::preference_dir()/Nextcloud` | **The v34 macOS app is sandboxed** (`UP/admin/osx/macosx.entitlements.cmake`), so first try `~/Library/Containers/com.nextcloud.desktopclient/Data/Library/Preferences/Nextcloud/nextcloud.cfg`, then `dirs::preference_dir()/Nextcloud/nextcloud.cfg` (older builds) | The sandboxed folders may hold security-scoped bookmarks (`UP/src/common/macsandboxpersistentaccess.mm`); a raw group copy keeps them. |
| `config_file.rs:271-275,316-337` system instance `/var/lib/ncsyncd/<user>` | — | — | `cfg(target_os = "linux")`. A Windows service (`windows-service` 0.8.1) is LATER. |
| `account_setup.rs:342` `$HOME`; `ncsync/src/netrc.rs:26` | `QDir::homePath()`; netrc stays `home/.netrc` (`UP/src/cmd/netrcparser.cpp:28`) | `$HOME` | `dirs::home_dir()` |
| `ncsync/src/main.rs:297-312` `system_exclude_file()` | `applicationDirPath()/sync-exclude.lst` (`configfile.cpp:404-406`) | `../Resources/sync-exclude.lst` (:431-434) | next to `current_exe()`, or in the bundle's `Resources` |
| `nc-daemon/src/settings.rs:886-896` (new config 0o600, atomic rename) | inherits the ACL; `rename` may hit a sharing violation | as Unix | `cfg(unix)` modes; retry the rename on a sharing violation. **To verify:** does QSettings `IniFormat` write CRLF on Windows? If so, `ini-preserve` must keep CRLF and the byte-identical test needs a Windows variant. |
| `settings.rs:913-993` `LockFile` (`/proc` liveness and hostname) | QLockFile keeps the handle open | `/proc` is missing: **broken today** | hostname: `rustix::system::uname()` (Unix) or `GetComputerNameExW`; liveness: `rustix::process::test_kill_process` (Unix) or `OpenProcess` + `GetExitCodeProcess` (or `sysinfo` 0.40.1) |

#### IPC, signals, service

| Ours | Upstream | Approach |
|---|---|---|
| `nc-daemon/src/control.rs:84-95` socket path (`$XDG_RUNTIME_DIR`, `/tmp/ncsyncd-<uid>`), `:246-293` `serve()` (`UnixListener`, 0o700/0o600), `:304-316` `request()` (std `UnixStream`) | socket API: Windows `\\.\pipe\<exe>-<USERNAME>`, Linux `RuntimeLocation/<app>/socket`, macOS XPC (`UP/src/gui/socketapi/socketapi.cpp:251-312`) | `interprocess` 2.4.7 (`tokio`): Unix sockets / named pipes; an owner-only security descriptor on Windows; `FILE_FLAG_FIRST_PIPE_INSTANCE`. Hash-based names (§2.3). |
| `daemon.rs:84-104` `tokio::signal::unix` (TERM, INT, HUP) | — | Unix unchanged. Windows: `tokio::signal::windows::{ctrl_c, ctrl_break, ctrl_close, ctrl_shutdown, ctrl_logoff}` → `Shutdown`; reload only through the control request. |
| `daemon.rs:79-82,174-178,215-248` `sd_notify`; `contrib/systemd/*` | `UP/systemd/nextcloud-desktop.service.in` | `sd-notify` becomes a `cfg(target_os = "linux")` dependency, behind ncsyncd hooks. Add `contrib/launchd/*.plist` (LaunchAgent, `KeepAlive`). Windows: per-user autostart, or a service later. |
| Single instance: not ported | `KDSingleApplication` (QLocalServer: named pipe or Unix socket), macOS `SingleInstanceManager` at `homePath()/si` (`UP/src/gui/macOS/singleinstancemanager_mac.mm:19-75`) | the guard lock + control endpoint (§2.3) |
| Autostart: not ported | Windows `HKCU\…\CurrentVersion\Run` (`UP/src/common/utility_win.cpp:33,286-296`); macOS `SMAppService mainAppService` (`utility_mac.mm:100-135`); Linux XDG autostart `.desktop` (`utility_unix.cpp:60-135`) | §8.4 |

#### Detecting the official client

| Ours | Windows / macOS | Approach |
|---|---|---|
| `nc-daemon/src/takeover.rs:365-427` (`/proc/*/comm`, `exe`, `cmdline`, uid via `MetadataExt::uid`) | Windows: `nextcloud.exe` with the same SID; macOS: `Nextcloud.app/Contents/MacOS/Nextcloud` with the same uid. More precise: probe the official single-instance endpoint (macOS `~/Library/Containers/com.nextcloud.desktopclient/Data/si`; the KDSingleApplication name on Windows/Linux, to be checked). | `sysinfo` 0.40.1 (`default-features = false`, `system`, `user`), or keep `/proc` behind a cfg. |
| `nc-daemon/src/instance.rs:28-117` (root hands the files to a user) | n/a | `cfg(unix)` |

#### Local file system (`nc-sync/src/filesystem.rs`, "Port of the Unix parts")

Paths stay `/`-separated strings, as upstream's `QString`. Convert to native
form only at the Win32 boundary, with a port of `FileSystem::longWinPath()`
(`\\?\` + backslashes, `UP/src/common/filesystembase.cpp:35-41,800-821`).

| Ours | Upstream Windows | Upstream macOS | Approach |
|---|---|---|---|
| :46-69 `csync_vio_local_stat` (lstat, `ino`, `mtime`, socket → SoftLink, world-writable → invalid) | `UP/src/csync/vio/csync_vio_local_win.cpp:198-224`: `GetFileInformationByHandle` with `OPEN_REPARSE_POINT`; **inode = `nFileIndexHigh:Low`**; mtime = `ftLastWriteTime` | `UF_HIDDEN` → `is_hidden` (`csync_vio_local_unix.cpp:153-157`) | Split into `filesystem/{unix,windows}.rs`. File index: `file-id` 0.2.3 (check that it does not follow reparse points), or `nc-platform`. The journal `inode` stays `u64`. |
| :87-128 `csync_vio_local_readdir` (byte names, d_type, errno 13/2/20) | `FindFirstFile`; reparse SYMLINK/MOUNT_POINT → SoftLink; DEVICE/OFFLINE → Skip; **HIDDEN → `is_hidden`** (`csync_vio_local_win.cpp:49-180`) | `st_flags & UF_HIDDEN` | `MetadataExt::file_attributes()` (safe) on Windows; `std::os::macos::fs::MetadataExt::st_flags()`. Map errors 5/2/3/267. Names: `OsStr::to_str()`; unpaired surrogates → Skip. **`is_hidden` is set on no OS today.** |
| :151-154 `is_writable` (`access(W_OK)`), `folder_definition.rs:677`, `folder_watcher/linux.rs:168` | `isWritable`/`isReadable` with an NTFS permission lookup (`filesystembase.cpp:492-548`); `Utility::canCreateFileInPath` probe (`folderman.cpp:1996-2001`) | access() | Windows: the read-only attribute + a probe file. |
| :172-207 `get_mod_time` / `set_mod_time` (`utimensat`) | `SetFileTime` with `BACKUP_SEMANTICS` (`UP/src/csync/std/c_time.cpp:50-62`); first makes the item writable to get past deny ACEs (`UP/src/libsync/filesystem.cpp:433-436`) | utimes | `filetime` 0.2.29 (handles directories), plus a permission-restore wrapper on Windows. |
| :232-268 `rename`, `unchecked_rename_replace`, `remove` | `MoveFileExW(longWinPath, COPY_ALLOWED\|WRITE_THROUGH)` keeps trailing dots and spaces (`filesystembase.cpp:202-218`); clear read-only before removing (:601-608) | Qt | Always pass verbatim `\\?\` paths on Windows. |
| :271-358 read-only files and folders (mode bits, umask) | files: `FILE_ATTRIBUTE_READONLY` + ACL; **folders: a deny-ACE DACL** (`setAclPermission`, `filesystembase.cpp:823-977`); `isFolderReadOnly` reads the DACL (:715-730) | + `setFolderMinimumPermissions` (`filesystembase.cpp:151-159`, noted at `nc-daemon/src/folder.rs:1482`) | `windows` 0.62.2 (`Win32_Security_Authorization`) in `nc-platform`; `windows-acl` is unmaintained. |
| `nc-sync/src/propagator/download.rs:1058-1073` (copy the mode, `chown` the group) | copy the ACL (`propagatedownload.cpp:1184-1192`) | as Unix | `cfg(unix)` + a Windows ACL branch |
| :405-408 `is_file_locked` → `false` (callers `download.rs:1134`, `propagator/mod.rs:677,754`, `discovery.rs:3799`) | `CreateFileW` with a share mode per `LockMode` + `LockFile`; errors 32/33 → locked (`filesystembase.cpp:676-766`) | false | `OpenOptionsExt::share_mode()` (safe) + `File::try_lock` / `fs4`. Port the `LockMode` enum. Add the Windows `LockWatcher` (`UP/src/gui/lockwatcher.cpp`): it re-schedules a sync once a locked file is released (`folder_man.rs:8-9` notes it is missing). |
| :410-411 `set_file_hidden` no-op (callers `download.rs:643,1141`, `folder_watcher.rs:363`, `nc-journal/src/journal/mod.rs:1015`) | `SetFileAttributesW(HIDDEN)`; the journal hides `.db`, `-wal`, `-shm` | no-op | `nc-platform` |
| :494-500 `free_disk_space` (`statvfs`) | `GetDiskFreeSpaceExW` | statvfs | `fs4::available_space` |
| `nc-journal/src/journal/mod.rs:496-504` journal mode (`TODO(windows)`) | FAT → DELETE (`syncjournaldb.cpp:86-96`, `GetVolumeInformationW`) | `/Volumes/` → DELETE (done) | `nc-platform` |
| :147-158 symlinks, `.lnk` | `isSymLink`, `isJunction`, `.lnk` size (`filesystem.cpp:486-497`) | — | `FileType::is_symlink()` also covers junctions. |
| Missing: `openAndSeekFileSharedRead` (`filesystembase.cpp:239-311`) | read with share RWD while others write | — | `share_mode(READ\|WRITE\|DELETE)` for every upload/checksum open in `nc-sync/src/propagator/upload.rs` and `nc-journal` checksums. |
| `nc-sync/src/propagator/local.rs:70` `trash::delete` | Recycle Bin (`QFile::moveToTrash`) | Finder trash | `trash` 5.2.9 + `coinit_multithreaded` |
| byte names, `from_utf8_lossy` | UTF-16 | NFD on HFS+; upstream normalizes FSEvents and readdir names to NFC | `unicode-normalization` 0.1.26 at the same places |

#### Case and name rules

| Ours | Upstream | To do |
|---|---|---|
| `nc-journal/src/utility.rs:12-80` `fs_case_preserving()` (env `OWNCLOUD_TEST_CASE_PRESERVING`, default Windows or macOS) and its callers; `nc-sync/src/sync_file_status_tracker.rs:39` | same | already right at compile time; the suite passes with `OWNCLOUD_TEST_CASE_PRESERVING=1` |
| `nc-sync/src/propagator/mod.rs:589-611` `local_file_name_clash`: only the Linux test branch | macOS: `canonicalFilePath().normalized(NFC)`; Windows: `FindFirstFileW` real-name compare (`UP/src/libsync/owncloudpropagator.cpp:802-845`) | port both branches |
| `hasCaseClashAccessibilityProblem` returns false (`propagator/bulk.rs:325`) | Windows only (`owncloudpropagator.cpp:848-880`) | port |
| `nc-journal/src/journal/mod.rs:192-197` `get_phash` | NFC on macOS | **required before macOS ships** |
| `nc-sync/src/engine.rs:640-654` Windows name compatibility only from capabilities | always on Windows (`UP/src/libsync/syncengine.cpp:685-688`) | add `cfg!(windows)` |
| `nc-sync/src/discovery.rs:1478-1500,1559,3661-3670` trailing spaces, `maybe_rename_for_windows_compatibility` | Windows condition differs (`UP/src/libsync/discovery.cpp:283-288`) | add the Windows branch |
| `nc-journal/src/exclude/mod.rs:175-186,275-295,577` reserved words, invalid characters, `wildcards_match_slash` | `UP/src/csync/csync_exclude.cpp:162` | already under `cfg(windows)` |
| `discovery.rs` `queryEditorsKeepingFileBusy` | Restart Manager `RmGetList` (`UP/src/common/utility_win.cpp:37-100`); empty elsewhere | done (2026-12-14): `nc_platform::process::query_process_infos_keeping_file_open` (`windows-sys` `Win32_System_RestartManager`); `rust_only_editors_busy.rs` |

#### Paths and separators

There are 15 places that treat `starts_with('/')` as "is absolute", and many
`rfind('/')`. These break on `C:/…`:

- `nc-sync/src/touched_files.rs:104`, `propagator/remote.rs:341`,
  `propagator/upload.rs:391`;
- `nc-daemon/src/folder.rs:66,1647`, `folder_definition.rs:173,183,612`,
  `manage.rs:701`, `takeover.rs:149`;
- `nc-sync/src/filesystem.rs:361-367`.

Upstream writes `localPath` with forward slashes even on Windows
(`C:/Users/x/Nextcloud/` in `nextcloud.cfg`). Keep that, and add:

- `is_absolute_slash_path()` (accepts `X:/` and `//server/share`);
- `long_win_path()`;
- `isPathWindowsDrivePartitionRoot` (`UP/src/common/utility.cpp:588-607`);
- `dunce` for display.

#### Other

- `nc-dav/src/account.rs:461-467`: the User-Agent hard-codes `(Linux)`.
  Upstream uses `Windows` or `Macintosh` (`UP/src/common/utility.cpp:131-152`).
- `nc-daemon/src/connection_validator.rs:17`: macOS local-network
  permission (`LocalNetworkPermission`, macOS 15+) is not ported.
- Already portable: `rpassword`, `reqwest` `system-proxy` (Windows
  registry, macOS SystemConfiguration), `rustls-platform-verifier`
  (OS stores), `rusqlite` bundled.
- `aws-lc-rs` (through `tokio-rustls` and `rcgen`) needs CMake and NASM in
  Windows MSVC CI.
- Unix-only test helpers (`nc-testutils/src/folder.rs:483-494`, the 0o700
  restores, `/dev/zero` in `nc-journal/src/checksums/tests.rs:152`) get
  cfg gates as upstream does (`#ifndef Q_OS_WIN testPropagatePermissions`).

#### CI and release

- `.github/workflows/ci.yml` builds Linux only (its comment says so).
- Add:
  - `windows-2025` (`x86_64-pc-windows-msvc`), and `windows-11-arm` later;
  - `macos-15` (`aarch64-apple-darwin`) plus `x86_64-apple-darwin`.
- Run `clippy --all-targets --all-features -D warnings` **on each OS**:
  cfg-gated code is invisible to the Linux clippy.
- Packaging:
  - Windows: a `.zip` (and an installer later), signed through the
    existing `signing` environment (Certum);
  - macOS: a signed and notarized `.app` / `.dmg` for the GUI, and a
    `.tar.gz` for the CLI;
  - Linux: as today, plus the GUI tarball, a `.desktop` file and an icon.
- `README.md:357-366` "Linux only" must change.

---

## 7. Upstream tests that become applicable

From `docs/test-parity.md` (upstream files under `UP/test/`).

### 7.1 With Windows

| Upstream file | Function(s) | Today | With Windows |
|---|---|---|---|
| `testutility.cpp` | `testIsPathWindowsDrivePartitionRoot` | n/a | port the function + test |
| `testutility.cpp` | `testFileNamesEqual` | n/a ("GUI only") | **applicable already**: our folder watcher calls it; the case-insensitive branch matters on Windows and macOS |
| `testlongpath.cpp` | `check_long_win_path` (+ the Windows part of `initTestCase`) | n/a | port `pathtoUNC` + test |
| `testfilesystem.cpp` | `testRenameFileWithTrailingPeriod`, `testAclWithManyDeniedAces` | n/a | applicable (verbatim paths; the `setAclPermission` port) |
| `testfilesystem.cpp` | `testSetFileReadOnlyLongPath` (Windows block), `initTestCase` | ported (Unix) | add the Windows branch |
| `testlockedfiles.cpp` | `testLockDetectionUsesRealFileSystemCheck`, `testDirectoryLockChecks`, `testLockedFilePropagation`, `testPartialRecursiveRemoteRemovalNormalisesJournalPaths`, `testPartialRecursiveRemoteRemovalDoesNotDeleteRemoteFileOnNextSync` | n/a | applicable (`isFileLocked`) |
| `testlockedfiles.cpp` | `testBasicLockFileWatcher` | n/a | applicable with the `LockWatcher` port |
| `testlockedfiles.cpp` | `testLocalDirectoryDiscoveryReturnsAllEntries` (Windows block) | adapted | add the Windows part |
| `testlocaldiscovery.cpp` | the four `testCreateFileWithTrailingSpaces_*` | non-Windows branch | port the `Q_OS_WINDOWS` branches (:445,475,546,632) |
| `testexcludedfiles.cpp` | `check_csync_excluded`, `check_csync_excluded_traversal` | `cfg(windows)` blocks ported | they finally run |
| `testsyncengine.cpp` | `testInvalidFilenameRegex`, `testPropagatePermissions` | ported | gate the `#ifndef Q_OS_WIN` parts |
| `testsyncengine.cpp` | 8 `testServer_caseClash_*` / `testServer_subFolderCaseClash_*` | Linux branch | done: `nc_sync::case_clash_solver` (2026-11-03); the two `…AndSolveIt` tests run the solver on Windows and macOS since 2026-12-14 |
| `testdownload.cpp` | `testMoveFailsInAConflict` | adapted | QSKIP on Windows, as upstream |
| `testfolderman.cpp` | `testCheckPathValidityForNewFolder` | adapted | add the Windows and drive-letter rows (:272, :381) |
| `testfolder.cpp` | `test_sidebarDisplayName` | n/a | the name is the pane entry's title (§10 "Explorer navigation pane"); not ported |
| `testpermissions.cpp` | `setFileHidden` helper | — | needs `set_file_hidden` |
| `testnextcloudcmdprovisioning.cpp` | 5 provisioning tests | exit code 255 | upstream expects **-1** on Windows |
| `testfolderwatcher.cpp` | the whole file (15 functions; Windows helper variants :19-66) | inotify | run against the Windows and macOS backends; `CHECK_WATCH_COUNT` stays Linux-only |

### 7.2 With macOS

| Upstream file | Function | Today | With macOS |
|---|---|---|---|
| `testconnectionvalidator.cpp` | `localNetworkPermissionFailureReplacesTimeout` | n/a | applicable once `LocalNetworkPermission` is ported |
| `testfolderwatcher.cpp` | `testDetectLockFilesExternally` | ported | QSKIP on macOS, as upstream |
| `testsyncmove.cpp` | `testMovedWithError` | adapted | QSKIP "not reliable on macOS" |
| `testnextcloudcmdprovisioning.cpp` | `testNoArgsShowsHelp` | exit 0 | upstream expects 255 on macOS |
| `testsyncengine.cpp` | the case-clash tests | Linux branch | as on Windows |
| (derived) | NFC `get_phash` | — | add a test |
| `testutility.cpp` | `testLaunchOnStartup` | n/a (GUI) | becomes a GUI test (QSKIP on macOS upstream) |

### 7.3 Stay n/a

- macOS File Provider (`testfolderman.cpp` :736-738, `testaccountmanager.cpp`
  `testAccountFromUserId_*`, `UP/test/macOS/*`);
- CfApi VFS (`testsynccfapi.cpp`, `testcfapishellextensionsipc.cpp`, the
  `Vfs::WindowsCfApi` row of `testMovedWithError`, `testsyncvirtualfiles.cpp`);
- Linux-only tests (`testinotifywatcher.cpp`,
  `testDeletingComputeChecksumBeforeCalculationCompletionDoesNotCrash`);
- GUI-only `testSetupFavLink`. It becomes portable once the folder wizard
  creates GTK bookmarks.

Takeover on macOS must still refuse the official client's File Provider
accounts, as it already refuses VFS folders.

---

## 8. Crate choices for the GUI

### 8.1 egui stack (as in PinReady and SSR)

- `eframe = { version = "0.37", default-features = false, features =
  ["accesskit", "default_fonts", "glow", "wayland", "x11", "persistence"] }`.
- `egui = { version = "0.37", features = ["monochrome_emoji_fonts"] }`.
- An `inspection` feature that maps to `eframe/inspection`, development
  only (for `egui_mcp`).
- `egui_extras` 0.37 (`svg`, `image`) for avatars, server app icons and
  thumbnails; `resvg` 0.49 for the tray icons.
- **Theme:** a `theme.rs` module with the PinReady/SSR palette approach.
  `egui::ThemePreference::{Light, Dark, System}`. eframe follows the system
  theme through winit, and on Linux through the XDG portal setting.
  Saved in our own config group, next to the zoom.
- **Fonts and icons:** the embedded fonts have no emoji
  (`monochrome_emoji_fonts` only adds a monochrome set). Paint the icons in
  an `icons.rs` module, as clap-adn does. The safe text glyphs are
  ✓ ✂ ▶ ← → ↑ ↗ ⚠ ◐ ☀ −.
- **i18n:** `rust-i18n` 4.2 with TOML `locales/` and `sys-locale` 0.3.2
  for detection, as PinReady does (`src/i18n.rs`), plus a language
  selector. The official client ships 64 Qt Linguist files
  (`UP/translations/client_*.ts`, GPL like us). A small converter could
  seed our TOML files from them for every string we keep word for word
  (decision D6).
- **Persistence:** eframe `persistence` for the window geometry. Settings
  that upstream owns go to `nextcloud.cfg` keys, never to eframe storage.

### 8.2 Tray icon: options

| Crate | Linux | Windows | macOS | Event loop integration | Verdict |
|---|---|---|---|---|---|
| **`tray-icon` 0.26.1** (tauri) + `muda` 0.21.2 | AppIndicator (GTK 3 + libappindicator, needs a GTK loop on the thread) **or `ksni` feature (SNI over D-Bus on a worker thread, no GTK)** | Win32 `Shell_NotifyIcon`; needs a message loop on its thread (winit's) | NSStatusItem; main thread | events through `TrayIconEvent::set_event_handler` / `MenuEvent::set_event_handler` → forward to a channel + `ctx.request_repaint()`; handled in `App::logic()` | **Recommended**, with `default-features = false, features = ["ksni"]` |
| `ksni` 0.3.7 alone | SNI, tokio or async-io | — | — | own thread | already wrapped by tray-icon; use it directly only if tray-icon's snapshot menus fall short |
| tray-icon default (libappindicator) | GTK 3 + libappindicator at runtime and build time; a GTK main loop must run on the creating thread. With winit that means a second thread running `gtk::main()`. | — | — | awkward | rejected: a GTK dependency and an extra event loop just for the tray |
| `tray-item`, `systray` | older, GTK-based on Linux | — | — | — | rejected |

Why ksni: StatusNotifierItem is what KDE Plasma, GNOME (with the
AppIndicator extension, on by default in Ubuntu), XFCE (with its SNI
plugin), Cinnamon, LXQt, Sway/waybar and Hyprland show. It works the same
on X11 and Wayland, because the tray is not a window. Qt6, which upstream
uses, also uses SNI first.

Integration rule: create the `TrayIcon` inside the eframe `AppCreator`
closure (main thread, after the event loop exists). On macOS it must be
created after the app has finished launching, which this satisfies. Keep
the handle in the `App`.

### 8.3 Single instance

There is no separate crate. Use the guard lock and the control endpoint
from §2.3:

- a second launch connects and sends `Show` (with an `nc://login` link,
  `login-link`; an `nc://open` link or a virtual file is handled by the
  second launch itself through the engine's endpoint);
- if the connection fails while the lock is held, report the process named
  in the lock file.

`single-instance` 0.3.3 (a named mutex / abstract socket) would add a
second mechanism and cannot carry the message, so it is not needed.

### 8.4 Autostart

Upstream behaviour, per OS:

- **Windows:** `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, value
  = app name, data = the quoted exe path plus `--background`.
- **Linux:** `~/.config/autostart/<app id>.desktop` with
  `X-GNOME-Autostart-Delay`.
- **macOS:** `SMAppService.mainAppService` register/unregister.

Recommendation: our own module of about 100 lines.

- Windows through `windows-registry` 0.100 (safe API).
- Linux by writing the `.desktop` file.
- macOS v1: a LaunchAgent plist in `~/Library/LaunchAgents` (works for an
  unsandboxed app and for a bare binary). LATER: `SMAppService` through
  `objc2-service-management` 0.3.2 once the app is a signed bundle.
- Detect a system-wide autostart and disable the switch, as upstream does.

`auto-launch` 0.6.0 does the same three things, but with its own
naming (and AppleScript login items on macOS). It is acceptable if we do not
care about matching upstream's entry format.

The wizard turns autostart on when it finishes, as upstream does.

### 8.5 Notifications

See §5.2: `notify-rust` 4.18.2 (Linux, and macOS for v1),
`tauri-winrt-notification` 0.8.1 (Windows),
`objc2-user-notifications` 0.3.2 (macOS, LATER).

### 8.6 Browser, file manager, dialogs, clipboard

- `opener` 0.9 with the `reveal` feature:
  - `open_browser` for Login Flow, apps, help and terms of service;
  - `open` for local files and folders;
  - `reveal` for "show in folder" with the file selected (upstream
    `openfilemanager.cpp`: Explorer `/select`, `open -R`, D-Bus
    `org.freedesktop.FileManager1.ShowItems`).
- `rfd` 0.17 with `xdg-portal` + `pollster` (no GTK): folder pickers and
  the PKCS#12 picker.
- The clipboard ("Copy link") through egui's `ctx.copy_text`.

### 8.7 Others

| Need | Crate |
|---|---|
| Debug archive | `zip` 9.2.2 |
| GUI log files | own `log::Log` backend (upstream format) or `flexi_logger` 0.31.10 |
| Light/dark taskbar (Windows mono icon choice) | `windows-registry` read of `SystemUsesLightTheme` |
| Process probe (official client) | `sysinfo` 0.40.1 |
| UI tests | `egui_kittest` 0.37 |

---

## 9. Phased implementation plan

Each milestone ends with something that can be tested on its own. Engine
work (P1 to P3) comes before the GUI, because the GUI's first useful run
needs the engine on its OS.

### P0. Engine API for an embedding GUI (Linux, no GUI)

- Drain `take_requests()` (and fix ncsyncd's silent drop).
- Add the `UiEvent` broadcast.
- Move `sd_notify`, the watchdog and the signals into ncsyncd hooks.
- Add the guard lock (before setup) and hash-based endpoint names.
- Extend `control::Request` with every GUI operation and add an event
  subscription carrying `UiEvent`, so the GUI can drive ncsyncd remotely
  (D3). Define the GUI's engine interface once, with an in-process
  implementation and a remote one over the control endpoint.
- Port the aggregate tray-state and tooltip computation (§4.2) as a pure
  function.

**Done (2026-11-02):** `nc_daemon::ui_event` (the `UiEvent` broadcast and
the snapshots), `FolderMan::take_requests()` drained into
`DaemonHooks::manager_request`, ncsyncd's `SystemdHooks`
(`crates/ncsyncd/src/systemd.rs`), `nc_daemon::guard`,
`nc_daemon::operations` and the new `control::Request`s, `nc_daemon::client`
(`EngineClient`, `InProcess`, `Remote`), `nc_daemon::tray_status`, and
`ncsync events`. Left for later phases:

- The prompts that carry a reply (`NewBigFolder`, `AboutToRemoveAllFiles`,
  `SslErrors`, `ProxyAuthRequired`) and an "accept a prompt" request. The
  engine's `aboutToRemoveAllFiles` callback answers synchronously, so a
  dialog needs that callback made asynchronous first (P5, with the dialogs);
  `NewBigFolder`, `ExistingFolderNowBig` and the restored mass deletion are
  sent as notifications. There is no SSL-error or proxy-authentication path
  in the engine yet.
- `QuotaChanged` and `ConflictsChanged` as events of their own: there is no
  quota job yet (P6), and the unresolved-conflicts flag travels in
  `FolderStateChanged`.
- `ProgressInfo` keeps no transfer-rate estimates, so `eta_msecs` is always
  `None` and the tooltip never shows "(%1 left)".
- The control endpoint is still a tokio `UnixListener`; `interprocess` and
  named pipes come with P1.

**Test:**

- unit tests for the aggregate state (one per branch of
  `trayOverallStatus` and `slotComputeOverallSyncStatus`);
- a guard test (two processes on one config: the second is refused; after
  `kill -9` of the first, the lock is free again);
- a remote test: ncsyncd runs, a client subscribes over the endpoint,
  receives the events of a sync and pauses and resumes a folder;
- `tools/itest/run-daemon.sh` stays green.

### P1. `nc-platform` and the safe portable fixes (all OS compile)

- Create `nc-platform`.
- Move to `interprocess` for the control endpoint.
- `dirs` for every location.
- Fix `LockFile` (`/proc` on macOS).
- `trash` `coinit_multithreaded`.
- Per-target keyring stores.
- User-Agent per OS.
- Gate the systemd and `/proc` code with cfgs.
- Add CI jobs on `windows-2025` and `macos-15` that run `cargo build`,
  `clippy -D warnings` and the full ported test suite.

**Test:** the CI matrix is green on the three OS. The Windows-only and
macOS-only tests that need P2 stay marked as pending in
`docs/test-parity.md`.

**Status (2026-11-03): done**, except that the CI result of the new
`portable` job is reported in the commit that added it.

- `nc-platform` is the only crate with `unsafe`, with the shell extension
  DLL `nc-shellext` (`undocumented_unsafe_blocks` is a warning there;
  `unsafe_code = "deny"` stays everywhere else). It holds
  the pure path helpers (`long_win_path`, `clean_path`, `is_absolute`,
  `to_slash`, `from_native`), host name and process liveness for the lock
  file, the descriptor registration of the Linux watcher, and the Win32 calls.
- The control endpoint is an `interprocess` local socket (`nc_daemon::transport`):
  a Unix socket as before, a named pipe `\\.\pipe\ncsyncd-<USERNAME>-<hash>` on
  Windows. The blocking client side (`ncsync`, `EngineClient::Remote`) keeps
  its read timeout through a reader thread on Windows. The pipe uses the
  default security descriptor (owner-only DACL and `FILE_FLAG_FIRST_PIPE_INSTANCE`
  are not done yet, see "Left" in P2).
- `LockFile` uses `rustix` (`uname`, `test_kill_process`) or Win32.
- Config paths: `dirs` off Linux; the official client's file is looked up in
  `%APPDATA%\Nextcloud` then `%LOCALAPPDATA%\Nextcloud` (Windows) and in the
  sandbox container then `~/Library/Preferences/Nextcloud` (macOS).
- Credentials: `KeyringStore::native()` (Secret Service, Credential Manager,
  login keychain). `SecretStore::official_item` reads QtKeychain's items:
  Windows target `Nextcloud_<key>` then `<key>@Nextcloud` with `get_secret`.
- macOS: NFC `get_phash` (tested on every OS through `get_phash_with`),
  `UF_HIDDEN`. macOS has **no folder watcher** yet (it reports itself
  unreliable, so the folder rescans periodically) and nothing was run on a
  Mac: macOS is experimental (D4), validated by the `macos-15` CI job only.
- `trash` has `coinit_multithreaded`; the User-Agent still says `(Linux)`
  (**left**).
- Not part of the original list but needed: the ported tests that set POSIX
  modes (`testpermissions`, `testPropagatePermissions`, the mode half of
  `testfilesystem`, `testMoveFailsInAConflict`) are `cfg(unix)`, as upstream
  `#ifndef Q_OS_WIN` / `QSKIP`.

### P2. Windows engine parity

In order:

1. `long_win_path`, absolute-path helpers, verbatim paths;
2. readdir and stat (file index, hidden/device/offline attributes);
3. `set_file_hidden`, read-only files;
4. ACL folders;
5. `is_file_locked` + `LockMode`, then `LockWatcher`;
6. shared-read opens;
7. mtime through `filetime`;
8. FAT → DELETE journal mode;
9. the `ReadDirectoryChangesW` watcher;
10. Windows name compatibility and trailing spaces;
11. `local_file_name_clash` and `hasCaseClashAccessibilityProblem`;
12. `caseclashconflictsolver.cpp`;
13. Restart Manager editors;
14. Windows keychain takeover (`Nextcloud_<key>`, `get_secret`);
15. the Ctrl events;
16. CRLF config check.

**Status (2026-11-03).** Items 1, 2, 3 (files), 5 (`is_file_locked` and
`LockMode`), 6 (std opens already share read/write/delete), 7, 8, 9, 10 (the
`should_enforce_windows_file_name_compatibility` switch only), 14 and 15 are
done; the engine's own tests pass in the Windows VM (see the commit message for
the exact count) and a real `ncsync sync` / `ncsyncd` run against the itest
server works from the VM.

**Done since:** items 11 and 12 (2026-11-03): `local_file_name_clash` (Windows `FindFirstFileW` real-name
compare, macOS canonical NFC compare), `has_case_clash_accessibility_problem`,
`nc_sync::case_clash_solver` (port of `caseclashconflictsolver.cpp`, drives PROPFIND/MOVE), and the real
`canRemoveCaseClashConflictedCopy` (it was a stub). The 7 case-clash tests and the diverse-conflicts
solver scenario run on Windows and macOS.

**Done since (2):** item 4, folder ACLs: `nc_platform::windows::{set_acl_permission, has_access_denied_ace}`
(port of `setAclPermission` and `isFolderReadOnly`), used by `set_file_read_only` and
`set_folder_permissions_changed`; `testAclWithManyDeniedAces` and `testRenameFileWithTrailingPeriod` run on
Windows. P3: the macOS folder watcher (`nc_platform::macos`, FSEvents through `objc2-core-services`, port of
`folderwatcher_mac.cpp`: file events, `IgnoreSelf`, full rescan flags, NFC paths); it is compiled and tested only by
the `macos-15` CI job (D4).

**Left:**

- item 5: the `LockWatcher` (re-sync once a locked file is released): done 2026-12-14 (`nc_daemon::lock_watcher`; `is_file_locked` probes in `SharedRead` mode like every upstream caller);
- item 10: the Windows branches of the four `testCreateFileWithTrailingSpaces_*`
  tests and `maybe_rename_for_windows_compatibility` (those tests are
  `cfg(not(windows))` for now);
- item 13: Restart Manager editors (done 2026-12-14);
- item 16: whether QSettings writes CRLF on Windows is still unchecked
  (`ini-preserve` keeps whatever the file has);
- the named pipe has the default DACL, no `FILE_FLAG_FIRST_PIPE_INSTANCE`;
  `testfolderwatcher_native.rs` ports 10 of the 15 `testfolderwatcher.cpp`
  functions; `test_upload_while_file_is_changing` is pending on Windows;
- takeover against the official Windows client v34.0.5 (not installed in the
  VM yet).

**Test:**

- port the §7.1 tests, which become ported rows in `docs/test-parity.md`;
- run the ported suite natively in the Windows VM (`winssh 'cargo test
  …'`) and on the CI runner;
- itest against the real server from the VM (§9.2);
- takeover from the official Windows client v34.0.5 installed in the
  disposable VM, then hand-back.

### P3. macOS engine parity

- NFC for `get_phash` and the watcher and readdir names;
- `UF_HIDDEN`;
- the FSEvents watcher;
- `setFolderMinimumPermissions`;
- the sandboxed official config path;
- the Keychain takeover;
- the case-clash solver (shared with P2);
- the launchd plist for ncsyncd.

**Test:** the §7.2 tests on the `macos-15` runner. The takeover and keychain
prompt are not validated on a real Mac (decision D4: macOS is experimental).

### P4. GUI skeleton and tray (three OS)

- The `nc-gui` crate and the GUI binary.
- eframe glow with theme, zoom, i18n and the icons module.
- The engine thread, the guard and single instance (`Show`).
- `tray-icon` with our state icons and tooltip from P0, and the menu of
  §3.2 (accounts with "Local folder", Pause/Resume all, Settings, Quit;
  apps, notifications and activity come in P6).
- Hide to tray.
- No-tray fallback.
- Autostart module.

**Test:**

- `egui_kittest` (window opens, theme switch, language switch);
- **Linux tray headless:** in the Xvfb container, start a session D-Bus
  and a small test `StatusNotifierWatcher` (a zbus helper in
  `tools/guitest`) that records the registered item and reads
  `IconPixmap`, `ToolTip` and the DBusMenu `GetLayout`. Assert the icon
  state and the menu entries while the itest server syncs, pauses and goes
  offline;
- **Windows:** in the VM, screenshot the notification area (the overflow
  chevron first) and click the icon and menu with `C:\cab\input.ps1`;
- **macOS:** manual.

**Status (2026-12-09): done on Linux**, built for Windows and macOS by the
CI jobs only (not run there yet).

- `crates/nc-gui` (library) and `crates/nc-client` (the `nc-client`
  binary, `--background`, `--config`, `--logdebug`), on egui/eframe
  **0.38** (glow) and `tray-icon` **0.28** with the `ksni` backend.
- `nc_gui::engine::connect`: takes the guard and runs the engine
  in-process (`InProcess`, same setup as ncsyncd but a configuration
  without accounts is accepted) and serves the control endpoint; a second
  launch sends `show` to the first and exits (single instance through the
  guard and the endpoint, §8.3); when ncsyncd holds the configuration the
  GUI attaches to it (`Remote`, D3) and says so on the status page.
  `GuiHooks` wraps `ReloadHooks` and answers `show`.
- `nc_gui::model`: the snapshot kept current by the `UiEvent` stream
  (`Lagged` asks for the status again; `Progress::Done` recomputes the tray
  2 s later), `syncControlState()`.
- `nc_gui::icons`: our six state icons drawn from distance functions (no
  image files, no `resvg`): coloured disks with a white glyph, and mono
  variants with the glyph cut out (macOS template image).
- `nc_gui::tray`: icon and tooltip from `compute_overall_sync_status`, the
  menu of §3.2 without the P6 parts (Open, one submenu per account with
  its local folders, Add account, Pause/Resume all, Settings, Quit),
  rebuilt at most once a second; left click opens the window, double
  click (Windows) the first local folder. Close hides to the tray. **No
  tray host** (no `org.kde.StatusNotifierWatcher` on the session bus):
  no tray, the window stays visible and closing it quits; the settings page
  says how to get a tray on GNOME. Picking the tray up later is **left**.
- Window: a status page (accounts, folders with upstream's tooltip wording,
  Pause/Resume, Sync now, Open folder) and a settings page (theme
  System/Light/Dark, zoom, language, launch on startup, the configuration
  file). Theme, zoom and language are eframe storage (`Prefs`), not
  `nextcloud.cfg` keys.
- `nc_gui::i18n`: `rust-i18n`, English and French; seeding the other
  languages from upstream's `.ts` files (D6) is **left**.
- `nc_gui::autostart`: the `.desktop` file (Linux), the `HKCU\…\Run` value
  (Windows), a LaunchAgent (macOS), system entries detected and the switch
  then disabled.
- **Left for P5:** the "Add account" item only opens the window (the status
  page explains `ncsync account add`); the re-authentication window for
  `CredentialsNeeded`.

**Tests:** unit tests (model, icons, tray menu ids, autostart, language
tags); `crates/nc-gui/tests/ui.rs` (egui_kittest: pages, dark theme,
switch to French, with egui's accessibility check on);
`tools/guitest/run.sh` (Docker, Xvfb, session D-Bus, a test
StatusNotifierWatcher in Python, the itest server): the item registers,
icon and tooltip go sync → ok → pause → ok with `ncsync pause/resume`, the
menu has the account and the global actions, `--background` shows no
window and a second launch raises it, and with ncsyncd running the GUI
attaches and quitting it leaves the daemon running.

### P5. Account wizard, Settings and the folder pages (MUST core)

- The wizard (§3.5): server page with TLS fallback and client
  certificate, Login Flow v2, basic auth, sync options, advanced, proxy.
- The re-auth window and the HTTP password prompt.
- The account page (§3.4): the folder list with live progress, inline
  selective sync, the context menu, the big-folder bar, the status label,
  the SSL button, log in/out, remove.
- The folder wizard and the selective sync dialog.
- General, Advanced and Info.
- Connection settings.
- The ignore editors.
- The "Remove all files?" and big-folder prompts.
- The SSL error dialog and proxy authentication.

**Test:**

- `egui_mcp` walk-throughs (as `clap-adn-gui/walk.sh`) against the itest
  server: add an account by Login Flow v2 (the test drives the server-side
  grant with `curl`), choose what to sync, add a second folder, pause,
  resume, force sync, remove;
- after each step, compare `nextcloud.cfg` with the keys and values the
  official client writes for the same actions (a recorded fixture);
- the same walk in the Windows VM.

**Status (2026-12-10): done on Linux, except the items listed as left.**

- Engine requests added for the GUI (D3, so an attached GUI works the
  same): `list-remote` (the folder tree, `LsColJob` with `resourcetype`,
  `oc:size` and the quota), `create-remote-folder` (`MkColJob`),
  `get-settings` / `set-settings` (the General and Advanced keys of
  `nc_daemon::gui_settings`, in upstream's groups and with its defaults),
  and `ocs` (an OCS call of an account under `ocs/`, for P6).
- `nc_gui::wizard`: the server page, Login Flow v2 (the link opened at
  once, Copy link, Open browser, and the link shown for a browser on
  another machine), the password page (app password or password, through
  `add-account`), the sync options page (local folder with a free default
  like `findGoodPathForNewSyncFolder`, a folder picker, "Synchronize
  everything" with the size or "Choose what to sync", Set up later, Done);
  Done adds the folder, applies the exclusions and turns autostart on. The
  wizard opens by itself at the first start without accounts.
- Re-authentication: `CredentialsNeeded` opens the wizard's browser page
  for the account's server; the new app password replaces the old one and
  the account is signed in again.
- The window is now the settings dialog of upstream: a sidebar with the
  overview, one page per account, Add account, General, Advanced, Info.
- Account page: the connection label (with the quota when the server has
  a limit), each folder with its live progress bar and its "…" menu (Open
  folder, Edit Ignored Files, Choose what to sync, Force sync now /
  Restart sync, Pause / Resume sync, Remove folder sync connection with
  upstream's confirmation), the new big folder and external storage
  prompts (Synchronize it / Do not synchronize), the "all files were
  restored" notice, Add Folder Sync Connection, the connection settings
  (upload and download limits), Log in / Log out (D10: Pause, and Log
  out… behind a confirmation, when attached), Remove account.
- `nc_gui::folder_wizard`: local folder, remote folder tree with Create
  folder and Refresh and the already-synced warnings, then the selective
  sync tree.
- `nc_gui::selective`: the lazily loaded tri-state tree (checking a folder
  under an excluded one excludes its siblings, like `SelectiveSyncWidget`),
  the estimated size, the "will be removed locally" warning.
- `nc_gui::ignore_editor`: the user's `sync-exclude.lst` (with the global
  patterns read-only) and a folder's `.sync-exclude.lst`.
- General: theme, zoom, language, monochrome tray icons (`monoIcons`),
  launch on startup (also `launchOnSystemStartup`), the server, chat,
  call and quota notification switches. Advanced: the big folder limit
  and its two follow-ups, external storages, move to trash, the poll
  interval, the global ignore editor. Info: about and legal notice.

**Left:** the TLS fallback of the server page ("Connect without TLS",
client certificate) and the SSL error dialog with its SSL button; a manual
proxy per account and proxy authentication (the proxy follows the system
and `HTTPS_PROXY`); the HTTP password prompt (our accounts all use app
passwords); the "Sync hidden files" switch; the comparison with a recorded
`nextcloud.cfg` of the official client; the walk in the Windows VM.

**Tests:** unit tests (tree, wizard steps, warnings, settings keys, the
listing and OCS path checks); `tests/ui.rs` (account page, confirmations,
big folder prompt, folder wizard, wizard, re-authentication, Advanced,
Info, theme, French); `tools/guitest/run.sh` scenario `wizard`
(`walk.py`, egui-mcp over the inspection port, `grant.py` granting the
Login Flow on the itest server with an app password): add the account,
exclude Photos, check the files, include Photos again, change an advanced
setting, remove the folder and the account, checking `ncsyncd.cfg` after
each step. The bench container now runs gnome-keyring with an unlocked
login collection, so the wizard stores the app password in a real Secret
Service.

### P6. Activity, notifications and conflicts

- The OCS notifications and activity jobs in `nc-dav`.
- The Activity page (§3.3) with the status bar, list, actions, dismiss and
  default actions.
- The tray menu's notifications, recent activity and apps.
- Desktop notifications per §5.
- The conflict dialogs, invalid filename and case clash.
- The log browser and debug archive.
- The quota warnings.

**Test:**

- the itest server creates notifications with `occ notification:generate`;
- make conflicts with the existing bench scenarios;
- `egui_mcp` checks the list and dialogs;
- on Linux a test notification daemon on the session bus records `Notify`
  calls; on Windows check the toasts by screenshot.

**Status (2026-12-10): done on Linux, except the items listed as left.**

- The server side goes through the engine's `ocs` request (D3), so it
  works the same when attached: notifications
  (`apps/notifications/api/v2/notifications`, every 60 s like
  `notificationRefreshInterval`; a 404 turns the poll off for the
  account), the activity stream (`apps/activity/api/v2/activity`, every
  minute while the page shows, every 10 min otherwise), the navigation
  apps (hourly) and `cloud/user` for the quota.
- `nc_gui::activity`: the list model. Local problems (errors, conflicts,
  invalid names, case clashes) come from the engine's `ItemCompleted` and
  `SyncError` events and go away when the file syncs again; server
  notifications with their actions; server activities.
- The Activities page: the sync state (Sync now), one line per folder with
  unresolved conflicts, then the rows with their default action (Resolve,
  Rename, Open, reveal the file), the notification actions (WEB/GET open
  the link, the others are OCS calls under `ocs/`) and Dismiss (`DELETE`).
  The sidebar shows the number of local problems.
- `nc_gui::conflict`: conflicts found by name under the folder; the
  dialog (one or many, like `ResolveConflictsDialog`) keeps the local
  version, the server version or both (`name_1.ext`), then syncs the
  folder. The rename dialog fixes an invalid name or a case clash.
- The invalid-name dialog, as `InvalidFilenameDialog` (2026-12-13): a
  name this system refuses (`FileNameInvalid`) or the server refuses
  (`FileNameInvalidOnServer`, whose explanation lists the account's
  `forbidden_filename_*` capabilities, carried by the account snapshot);
  the daemon checks that the server lets the user rename the file
  (`check-rename`, PROPFIND of `oc:permissions`, skipped for a new local
  file), then renames it (`rename-invalid`: the new name must be free on
  the server, a MOVE when the server has the file, else a local rename);
  the space warnings and, except on Windows, "Use invalid name"
  (`accept-invalid-name`, `Folder::acceptInvalidFileName`). The new name
  is checked against the Windows characters and a final period in both
  modes, as upstream (the server lists are shown, not enforced: the
  server answers for them). Walked against the itest Nextcloud
  (`.part`/`.filepart`/`.htaccess`/`\`/`/` listed; local rename, MOVE,
  taken name, a read-only share refused).
- Desktop notifications (`nc_gui::notify`: `notify-rust` with the
  desktop entry hint, Windows toasts with the PowerShell fallback): the
  errors and conflicts of a finished sync (one line, as upstream), new big
  folders, new server notifications when `optionalServerNotifications` is
  on (not the ones already there at start), the quota at 80, 90 and 95 %
  when `showQuotaWarningNotifications` is on.
- The tray menu: per connected account its Apps submenu, the
  notifications, the recent activity and More activity….
- `nc_gui::logging`: the log goes to standard error and, with "Enable
  logging to a temporary folder" (`logToTemporaryLogDir`), to a file in
  `<temp>/nc-client-logdir`; Open log folder; Create debug archive (logs,
  configuration, exclude list, every folder's journal with `-wal`, build
  info) into a zip chosen in a save dialog.

**Left:** toasts
checked by screenshot in the Windows VM; macOS notifications through
`UNUserNotificationCenter` (2026-12-13: the authorization asked at start,
banners shown while the app is active, one "GENERAL" notification replacing
the previous one, as `systray_mac_usernotifications.mm`; outside a bundle,
`notify-rust`) are built by CI but not seen on a Mac yet.

Checked 2026-12-13: upstream (v34.0.5 and v35.0.5) has no per-file
"Sync now"/"Retry" for an errored file. An error row offers dismiss, its
default action (conflict, case clash and invalid name dialogs, otherwise
open the file) and, for names, "Rename file"; the only retry is the
folder's "Sync now" (`FolderMan::forceSyncForFolder`), which wipes the
error blacklist so every errored file is retried. Both are ported
(`folder_man.rs` `force_sync_for_folder`); nothing is left to port here.

**Tests:** unit tests (parsing of the three OCS answers, the desktop
gating, quota thresholds, conflict finding and the three choices, rename
checks, the debug archive content); `tests/ui.rs` (a conflict from the
sync shown on the Activity page and resolved from it, an invalid name
renamed); the `wizard` walk now also creates a notification with
`occ notification:generate`, waits for it on the Activity page, checks
the desktop notification recorded by `tools/guitest/notify_recorder.py`
(a recording `org.freedesktop.Notifications` on the container's bus),
dismisses it and checks it is gone on the server.

### P7. Packaging and release

- `-cli` and `-gui` archives per OS.
- Windows signed `.zip`, then an installer that creates the Start-menu
  shortcut with the AppUserModelID.
- macOS signed and notarized `.app` / `.dmg`.
- Linux tarball with `.desktop` and icon, and an AppImage (decision D7).
- README and CHANGELOG.

Release order: as for our other trees, only after the engine milestones
are released.

**Status (2026-12-10): done, waiting for the first tag.**

- `ci.yml` builds `ncsync`, `ncsyncd` and `nc-client` on Linux (x86_64,
  aarch64), Windows x86_64 and macOS (aarch64 on `macos-latest`, x86_64
  on `macos-26-intel`), after clippy and the tests on each system.
- Archives: Linux `.tar.gz` with the three programs, the systemd units,
  `share/applications/io.github.le_syl21.nc_client.desktop` and its
  256 px icon (glibc floor checked for `nc-client` too); Windows `.zip`;
  macOS `.tar.gz` with `nc-client.app` (`Info.plist`, `.icns` made by
  `iconutil` from `cargo run -p nc-gui --example app_icon`) and the two
  command-line programs.
- At a tag, behind the `signing` environment: `sign-windows`
  (Authenticode with ssign, checked with osslsigncode: digest, timestamp,
  verification) and `sign-apple` (Developer ID, hardened runtime,
  notarization, stapled `.app`); then `SHA256SUMS` of the five archives,
  provenance attestations and the release.
- README (both languages) and CHANGELOG describe `nc-client`.
- A manual run of the workflow (no signing) was green on the five systems
  on 2026-12-10, after two fixes it found (a Windows-only test file name,
  the FSEvents start-up delay on the Intel runner).

**First tag:** v0.1.0-beta.4, released 2026-12-10 with the signing
secrets copied from PinReady; both signing jobs passed on the first try.

**Windows VM walk (2026-12-10, after beta.4):** the beta.4 zip, in the
Windows 11 VM without its GPU, against the itest server.

- `ncsync sync`: upload with accented names, download, a local deletion
  pushed to the server, a both-sides edit kept as a conflicted copy: all
  as on Linux.
- `nc-client` exited at start: Windows without a GPU driver (VMs, Remote
  Desktop) only offers OpenGL 1.1, glow refuses it, and the engine went
  down with the window. Fixed: Windows draws with wgpu (Direct3D 12,
  falling back to the WARP software adapter).
- Then the whole path works: the wizard (server, password login, local
  folder), the first sync, the account page, the tray icon (in the
  overflow) and its menu, a server notification on the Activity page, the
  stored credential after a restart, a new local file uploaded about 5 s
  later.
- Toasts were never shown: Windows accepts toasts for an unknown
  AppUserModelID, files them in the history, and does not display them.
  Fixed: the client registers the id under
  `HKCU\Software\Classes\AppUserModelId\io.github.le_syl21.nc_client`
  (`DisplayName`, `IconUri` pointing at a PNG it writes) before its first
  toast. Checked: toasts then show, with the nc-client name and icon on a
  fresh id (Windows caches the name of an id at its first toast).

**Takeover walk (same VM, official client 35.0.5):**

- The official client opens no window either without a GPU driver; it needs
  `QT_QUICK_BACKEND=software`.
- Its new folders use virtual files on Windows (`FoldersWithPlaceholders`,
  `virtualFilesMode=wincfapi`, dehydrated placeholders). `ncsync takeover`
  refuses them, and nothing is touched. The message now gives the way out:
  "Disable virtual file support" in the official client, which downloads
  the files and moves the folder to `Folders`.
- Then takeover works: the app password is read from the Credential Manager
  (`Nextcloud_win_app-password:http://nc:18080/:0`) and copied to ours, and
  the journal is reused, so the first `ncsyncd` sync transfers nothing. A
  new local file is uploaded; `handback` removes our account and credential
  and keeps the official credential.
- The official client's first sync after the handback transfers nothing,
  but it showed `UPDATE_METADATA` on every file: our journal inode kept the
  64-bit file index, while upstream masks it to 48 bits
  (`csync_vio_local_win.cpp:218`). Fixed in `nc-platform` (and a Windows
  test).
- The CLI help gave Linux default paths on Windows; it now names the default
  of each system.

**Installer:** NSIS, per user (no administrator rights,
`%LOCALAPPDATA%\Programs\nc-client`), Start-menu shortcut, "Installed apps"
entry, uninstaller (removes the Run value when it starts this copy and the
AUMID registration, keeps the configuration). Built on Linux by
`sign-windows` around the signed executables, then signed. The `lint` job
compiles the script on every run. Walked in the VM: install, uninstall and
its cleanup. `nc-client.exe` carries its icon and version information
(winresource, `contrib/windows/nc-client.ico` written by the `app_icon`
example).

**Packages (2026-12-13):**

- macOS: `nextcloud-client-rs-macos-*.dmg` (`contrib/macos/make-dmg.sh`:
  the app and a link to `/Applications`). The `portable` job makes it
  unsigned; `sign-apple` makes it again around the signed and stapled
  app, then signs, notarizes and staples the disk image.
- Linux: an AppImage of `nc-client` (`contrib/linux/build-appimage.sh`,
  appimagetool 1.9.1 and runtime 20251108 pinned by SHA-256), D7 below;
  the autostart entry starts `$APPIMAGE`, as `setLaunchOnStartup`.
- Windows: the installer opens on a welcome page and ends on the finish
  page with the wizard picture (`contrib/windows/wizard.bmp`, written by
  `app_icon --wizard`). Walked in the VM: the welcome page shows it.
- Not walked here: the AppImage (running a downloaded appimagetool on
  this machine was refused) and the disk image (no Mac); the manual CI
  run builds both.

### Edit locally (2026-12-13)

`nc://` links, ported from v35.0.5 (`urischemehandler.cpp`,
`editlocallymanager.cpp`, `editlocallyverificationjob.cpp`,
`editlocallyjob.cpp`):

- `nc-client` takes `nc://` arguments (`uri_scheme::parse`, the
  `parseUri` rows of `testurischemehandler.cpp` without the server
  restriction, which this port does not have). A link given to a second
  launch is handled by that launch through the running engine; the first
  launch runs it on its own engine without showing the window.
- `nc://open/<user@host[:port]>/<path>?token=…`: the engine
  (`nc_daemon::edit_locally`, request `edit-locally`) checks the token and
  the path, finds the account by `userIdAtHostWithPort`, asks the server
  (`POST …/openlocaleditor/<token>`), finds the folder, lists the parent
  (`LsColJob`), terminates a running sync, wipes the parent's blacklist
  entry, syncs the file alone (`SyncEngine::SingleItemDiscoveryOptions`,
  now in `nc-sync`, with `Folder::startSync`'s "Going to sync just one
  file") and token-locks it when the server has `files_lock`. The GUI
  opens the file and shows the lock notification, or the error as a
  notification plus a message box, with upstream's messages.
- `nc://login/server:<url>`: the account wizard, restarted on that
  server's login page.
- Registration: `x-scheme-handler/nc` in the desktop entry (`Exec=… %U`,
  `file://` arguments are turned back into paths), `xdg-mime default`
  inside an AppImage (`registerUriHandlerForLocalEditing`), and
  `HKCU\Software\Classes\nc` written by the installer (removed at
  uninstall only while it is still ours).
- Differences: no "Opening file…" loading dialog; a sync that ends
  without the file fails with "Could not find a file for local editing"
  where upstream waits forever; the lock failure title names the file
  (upstream misses its `.arg`). Walked against the itest Nextcloud
  (files_lock enabled): a file in a folder not synced yet (the parent is
  created, the file alone comes down), a root file, a file already locked,
  a removed file, and the refusals (token, path, user, token of another
  file). On macOS the scheme is declared in `Info.plist`
  (`CFBundleURLTypes`) and the "get URL" Apple event (Qt's
  `QFileOpenEvent` upstream) is handled through `NSAppleEventManager`
  (`nc_platform::macos_url_events`); built by CI, not tried on a Mac.

### Sharing (2026-12-13)

The share dialog, ported from v35.0.5 (`sharemodel.cpp`,
`shareemodel.cpp`, `sortedsharemodel.cpp`, `sharemanager.cpp`,
`sharee.cpp`, `ocssharejob.cpp`, `ocsshareejob.cpp`; the QML of
`src/gui/filedetails/` redrawn in egui):

- The engine answers `share-info` for a local path
  (`nc_daemon::share_info`): the folder's server path (without a suffix
  virtual file's suffix), the resharing right from the journal, the item
  type, then the `PROPFIND` of `share-permissions`/`fileid`
  (`slotPropfindReceived`) and the private link
  (`Account::internalLinkUrl`), plus the sharing capabilities
  (`Capabilities::share*`, new in `nc-dav`).
- The models (`nc_gui::share`) do no I/O: each action returns OCS
  requests, sent through the generic `ocs` request (which now also
  returns the server's `ocs.meta.message` of a refused request, as
  `OcsJob::ocsError`). `ShareModel` keeps upstream's rules: shares of
  other owners left out, the placeholder link share, the internal link,
  duplicate display names with the user id, the password and expiration
  enforcement, `createShare`'s "shared with me" lookup, the permission
  modes, generated passwords; `ShareeModel` the search (500 ms rate
  limit in the dialog), the blocklist, "Search globally";
  `compare_shares` is `SortedShareModel::lessThan` as a total order.
- Tests: `testsharemodel.cpp` (19), `testshareemodel.cpp` (7) and
  `testsortedsharemodel.cpp` ported over a port of `sharetestutils.cpp`'s
  fake server; a kittest walk of the dialog in `tests/ui.rs`;
  `tests/share_e2e.rs` against the itest server through a running
  `ncsyncd` (links, label, note, expiration, password, hide download, a
  user share found by the search, folder permission modes, a password the
  server's policy refuses, deletion).
- Entry point: "Share…" on a server activity about a synced file
  (`ShowFileDetailsRole`, `FolderMan::findFileInLocalFolders`). The
  Explorer/Nautilus/Dolphin "Share options" menu comes with the file
  manager extensions.
- Differences: no file details header (size, modification time, tags,
  lock state), no activity tab; no E2EE (secure file drop, encrypted
  folder metadata); a failed permission or "hide download" change
  re-enables its controls (upstream leaves them disabled); creating or
  deleting a share does not schedule the folder's remote discovery
  (`updateFolder`), so the shared state reaches the journal at the next
  sync.

### Unified search (2026-12-13)

The search, ported from v35.0.5 (`unifiedsearchresultslistmodel.cpp`,
`unifiedsearchpeoplemodel.cpp`, `unifiedsearchresult.cpp`; the QML of
`src/gui/search/` redrawn in egui):

- The models (`nc_gui::search`) do no I/O: every action returns OCS GET
  requests (`ocs/v2.php/search/providers`, `…/providers/<id>/search`,
  the sharees of the person filter) sent through the engine's `ocs`
  request; an answer the model no longer waits for (a replaced term,
  `abortSearchJobs`) is dropped. The 300 ms edit debounce and the 1 s
  reveal window are deadlines the page fires (`tick`) and repaints for.
- Kept from upstream: providers ordered by app then `order` then
  discovery; the reveal order (a fast provider waits for slower ones
  above it until the window closes); three rows per provider with a
  "Show more" detail view and its cursor paging (10 per page, capped for
  non-conforming servers); "Partial matches" for providers that cannot
  apply every filter, without the URLs the full matches already show;
  type, date (presets and custom range, local midnight to 23:59:59.999
  sent in UTC) and person filters; connected (external) services off
  until asked; per-provider failure, "Retry", and the
  "all sources failed" error; keyboard selection (Up/Down/Enter in the
  search field); a file result with `dir`/`scrollto` opens its synced
  folder (`findFileInLocalFolders`), anything else the browser; the
  navigation app icons of the "Apps" provider.
- Tests: `testunifiedsearchlistmodel.cpp` (22 of 23; the Qt slot
  introspection does not apply) and `testunifiedsearchpeoplemodel.cpp`
  (5 of 6, same) over a port of `FakeSearchResultsStorage`, with a virtual
  clock; a kittest walk in `tests/ui.rs`; `tests/search_e2e.rs` against
  the itest server through a running `ncsyncd` (provider discovery, a
  synced file found by name, the Files type and date filters, nothing
  found, a user found by the person filter).
- Entry point: "Search" in the window's sidebar (an account picker when
  there are several). Upstream's tray window search field has no
  counterpart: the tray here is a native menu.
- Differences: icons and thumbnails are computed (as upstream) but not
  drawn; no skeleton animation (a spinner); the accessibility status is
  shown as a line under the results.

### User status (2026-12-13)

The status window, ported from v35.0.5 (`userstatusconnector.cpp`,
`ocsuserstatusconnector.cpp`, `userstatusselectormodel.cpp`; the QML of
`UserStatusWindow.qml` redrawn in egui):

- `nc_gui::userstatus` has no I/O: `OcsConnector` returns the OCS
  requests (`apps/user_status/api/v1/user_status`, `…/status`,
  `…/message/custom`, `…/message/predefined`, `DELETE …/message`,
  `predefined_statuses`) and turns their answers into the connector's
  signals, which `SelectorModel` takes after each call as Qt's direct
  connections would deliver them. Kept: a second save refused while one
  runs, the online status sent at once with the whole status, the
  message fetched again after a predefined one, the clear times ("end of
  day" and "end of week" as local midnight, sent as timestamps), the
  `finished` rules of the window (`finishOnOnlineStatusSet: false`), the
  error messages, writes disabled until a status is loaded.
- The engine now puts the `user_status` capabilities in each account's
  snapshot (`UserStatusCaps`); the account page shows the status (a
  coloured dot, the emoji and message) and "Set status…" when the server
  has the app. The status is polled with the notifications (every minute)
  and fetched again when the window closes.
- Tests: `testsetuserstatusdialog.cpp` ported over
  `FakeUserStatusConnector`, plus the connector's requests and answers; a
  kittest walk in `tests/ui.rs`; `tests/userstatus_e2e.rs` against the
  itest server (away, a custom message cleared in 30 minutes, a
  predefined message, do not disturb, cleared, online again).
- Differences: no emoji picker (`EmojiPicker.qml`, `emojimodel.cpp`): the
  emoji is a text field, and the egui fonts have no emoji, so they draw
  as boxes; no status dot on the tray icon (a native menu). As upstream,
  an account that never had a status (the server answers 404 until the
  web interface sets one) shows "Could not fetch status" and cannot set
  one.

### Explorer navigation pane (2026-12-13)

`navigationpanehelper.cpp` and `navigationpaneentrypolicy.h` (v35.0.5):

- `nc_platform::navigation_pane` decides without the registry which of
  the `HKCU\…\Explorer\Desktop\NameSpace` entries are ours
  (`ApplicationName` "Nextcloud", or a legacy entry without it whose icon
  is our executable and whose target is a current folder) and which go,
  and lists the values of an entry (the 12 steps, `CLSID` and
  `Wow6432Node\CLSID`, `HideDesktopIcons`, `ApplicationName` last);
  `update_cloud_storage_registry` applies it on Windows.
- `FolderMan` gives a folder a CLSID when the option is on and it has
  none (new or loaded folders; saved at once, where upstream's folder
  wizard makes it before the first save), remakes or drops them all when
  the option changes (on reload after `set-settings`), and schedules the
  update 500 ms after a folder is added or removed. A taken-over folder
  keeps the official client's CLSID (text or `@Variant(QUuid)`).
- The option (`showInExplorerNavigationPane`, on by default on Windows,
  off elsewhere) is a control setting, shown in the Advanced settings on
  Windows only.
- Tests: `testnavigationpaneentrypolicy.cpp` (15 rows), the removal plan
  and the entry values (`nc-platform`), the CLSID life cycle over
  `FolderMan` (`tests/rust_only_navigation_pane.rs`), and
  `nc-platform/tests/navigation_pane_windows.rs` against the real registry
  (Windows 11 VM: the entry shows above OneDrive, opens the folder, and
  goes away with the option off).
- As upstream, the entries of the official client (same
  `ApplicationName`) for folders we do not have are removed: only one of
  the two clients should run.

### Windows policies (2026-12-13)

`ConfigFile::getPolicySetting` of v34.0.5 (the engine's base; v35's
managed settings framework, `src/libsync/settings/`, is not ported): a
value under `HKCU\Software\Policies\Nextcloud GmbH\Nextcloud`, else
under `HKLM\…`, wins over the configuration file for
`newBigFolderSizeLimit`, `useNewBigFolderSizeLimit`,
`confirmExternalStorage`, `notifyExistingFoldersOverLimit` and
`stopSyncingExistingFoldersOverLimit`, and `skipUpdateCheck` and
`autoUpdateCheck` for the updater. The key is the official
client's (`Theme::appNameGUI()` "Nextcloud"), whose configuration we
share, so an administrator's policies reach both. As in v34, the
settings page shows the enforced value but does not lock the control.
`nc_platform::policies` reads `REG_DWORD`/`REG_QWORD` as numbers and
`REG_SZ` as text with QVariant's conversions; tested with fixed policies
in `config_file.rs` and against the real registry in
`nc-platform/tests/policies_windows.rs` (Windows 11 VM, user and machine
policies).

### libcloudproviders (2026-12-13)

`cloudprovidermanager.cpp` and `cloudproviderwrapper.cpp` (v35.0.5),
without libcloudproviders (zbus speaks its protocol):

- `nc_gui::cloud_providers` has no D-Bus: the view of each folder (name
  `shortGuiLocalPath`, path, status idle/syncing/error and its details
  "account state - text" with the progress line, the `pause` state), the
  "Recently changed" files from the completed items (6 at most; upstream
  lets the gone files pile up), the menu (5 sections, the recent files
  submenu) and what each action asks of the application.
- `cloud_providers::dbus::Exporter` (Linux and BSD) owns the bus name
  `io.github.le_syl21.nc_client` (not the official client's
  `com.nextcloudgmbh.Nextcloud`, so both can run) and exports an object
  manager at `/io/github/le_syl21/nc_client`, the provider at
  `…/Provider` and each folder at `…/Folder<n>` (upstream: `Folder/<n>`;
  zbus would list an empty `Folder` node) with the `Account` interface,
  `org.gtk.Menus` and `org.gtk.Actions` written by hand, and their change
  signals. The GUI starts it with the tray and updates it with the tray.
- Files finds it through `share/cloud-providers/io.github.le_syl21.nc_client.ini`
  in the Linux archives: libcloudproviders reads only the system data
  directories (`$XDG_DATA_DIRS`), so the file must be copied to
  `/usr/share/cloud-providers/` (or `/usr/local/share/…`); the AppImage
  cannot do it.
- New tray actions for the menu: show a file (its folder opens), log out
  without confirmation (`signOutByUi`), pause or resume one folder.
- Tests: the views, menu and actions (`cloud_providers/tests.rs`); the
  export on a private `dbus-daemon` read as GDBusMenuModel and
  GDBusActionGroup read it, activations and change signals included
  (`tests/cloud_providers_dbus.rs`); and a bench check with
  libcloudproviders itself (Ubuntu 24.04 container,
  `gir1.2-cloudproviders-0.3`, the key file installed): the collector
  lists provider "nc-client" and the folder with its status and icon,
  the menu comes out whole, `openwebsite` and `showfile` reach the
  application, and pausing changes the status and the `pause` state.
  GNOME Files itself was not run.

### Updater (2026-12-13)

`updater.cpp` and `ocupdater.cpp` (v35.0.5), as `PassiveUpdateNotifier`
on every system:

- `nc_gui::updater` has no I/O: `UpdaterScheduler` (a check 3 s after the
  start, then every `updateCheckInterval`, 10 h, at least 5 min, skipped
  when `skipUpdateCheck` or not `autoUpdateCheck`, and once an update is
  known), "Check for updates now" (`updateCheckAllowed(true, …)`), the
  download states and their texts, the "Update Check" notification when
  an update becomes known (again after a check by hand, as upstream).
- The source is ours: this project's GitHub releases
  (`api.github.com/repos/Le-Syl21/nextcloud-client-rs/releases`), not
  `updates.nextcloud.com` (it offers the official client). The channel
  "stable" takes releases, "beta" pre-releases too; the default follows
  the running version (a pre-release reads "beta"). Versions compare as
  semver. Nothing is sent but the request (upstream sends the OS and its
  version).
- Settings: `autoUpdateCheck` (written in the connection group, as
  `setAutoUpdateCheck`), `skipUpdateCheck` (read only), `updateChannel`
  ("stable" or "beta"; the official client's "daily" reads as "beta"),
  `updateCheckInterval`, with the Windows policies; the Info page shows
  the status, the download page link, the auto check box, the channel and
  "Check for updates now".
- Not ported: the NSIS/MSI download and silent install (Windows) and
  Sparkle (macOS): the update is announced with its page only.
- Tests: `testupdater.cpp` testUpdateCheckGating (6 rows), the release
  choice by channel, the scheduler and states (`updater/tests.rs`), the
  settings keys (`gui_settings.rs`), a kittest walk of the Info page, and
  a check against the real GitHub answer (`NCRS_UPDATER_LIVE=1`; run:
  0.1.0-beta.6 is the newest pre-release, nothing newer).

### Talk (2026-12-13)

`notificationhandler.cpp`, `talkreply.cpp`, `callstatechecker.cpp`,
`CallNotificationDialog.qml`, `notificationsoundplayer*.cpp`,
`User::slotBuildIncomingCallDialogs` (v35.0.5):

- `nc_gui::talk` has no I/O. A `chat`, `call` or `room` notification
  carries its conversation token and, for a chat message (server 24+), the
  message id (`object_id` = `token/messageId`), and gets a "Reply" action
  (primary, but after the server's own action for a call with a caller).
- Reply: the button opens a field under the notification; the message is
  posted to `spreed/api/v1/chat/<token>` with `replyTo` (JSON body, where
  upstream uses query parameters), and the posted message shows as
  "You: …" in place of the field (`messageSent`).
- Desktop notification of a single chat message only with
  `showChatNotifications`.
- Calls: a `call` notification younger than 2 minutes, `shouldNotify`, not
  shown before, with `optionalServerNotifications` and
  `showCallNotifications` on and the user status not "Do not disturb",
  opens a small always-on-top window (an egui viewport): the subject, the
  account, "Answer call" (the `WEB` action: the browser) and "Decline".
  `CallStateChecker`: every 5 s `spreed/api/v4/call/<token>` (`v1` before
  server 22); the window closes when nobody is left in the call, when this
  user is in it, or after a minute.
- Ringtone (`nc_platform::ringtone`): upstream's CC0
  `call-notification.wav`, 9 loops. Windows: `PlaySoundW` from memory;
  Linux: libcanberra's `phone-incoming-call` through `canberra-gtk-play`,
  else the WAV through `pw-play`, `paplay`, `aplay` or `ffplay`; macOS:
  `afplay`. No player: a silent window.
- Not ported: the caller's avatar, the macOS actionable TALK_MESSAGE
  notification (reply from the banner).
- Tests: parsing and actions, `testtalkreply.cpp` (with and without
  `replyTo`), the call filter, `CallStateChecker` (v1/v4, abandoned,
  joined, failed request), the dialog timers (`talk/tests.rs`); a kittest
  walk (reply field, POST, "You: …", call window, Decline, no second
  window for the same call, closed once joined); the ringtone's player
  started and killed on stop (`NCRS_RINGTONE_PLAY`, ffplay on the bench);
  `tools/itest/run-talk.sh`: Nextcloud 34 with spreed, bob writes to
  admin and calls them; the notifications parse (token, message id 2),
  the reply is posted as an answer to that message, the call rings while
  only bob is in it and stops once admin joined (`talk_e2e.rs`).

### Import from the official client (2026-12-13)

Upstream's legacy import (`AccountManager::restoreFromLegacySettings`,
`LegacyAccountSelectionDialog`, v35.0.5) reads an older client's
configuration (ownCloud's `owncloud.cfg`, an unbranded `nextcloud.cfg`)
at first start and imports its accounts. Ours is a separate application
next to the official client, so the "legacy" configuration is the
official client's `nextcloud.cfg`, imported through our takeover:

- At first start without an account (and before the account wizard), the
  GUI asks the daemon (`official-folders`) for the official client's
  folders that ours does not sync, with their account ("displayName -
  url", the dialog's label) and the official client's running processes.
- The dialog lists them by account with a check box each ("A folder was
  detected…" for one, "Select the folders to import…" for several).
  While the official client runs, Import is disabled with the reason and
  "Check again" (it rewrites its configuration when it exits).
- Import sends one `take-over` per selected folder (`ncsync takeover`:
  the folder and its account move into ours, the journal is kept, the
  folder leaves the official file, its app password is copied from the
  official keyring item when found), then the daemon reloads. A refusal
  stays in the dialog next to its folder; once all succeeded the dialog
  closes with "N folder(s) imported", plus "log in again" when the app
  password was not found. Skip or Import: not offered again
  (`legacy_import_asked` in the window's preferences); `ncsync takeover`
  stays for later imports.
- Not ported: ownCloud's `owncloud.cfg` (no keyring for its accounts in
  ours, and the official client imports it already); the general and
  advanced settings upstream copies (ours keep their own file, D2).
- Tests: `takeover/tests.rs` (`importable`: labels, folders already ours
  left out, no file), `operations.rs` (a first start without an account:
  `official-folders`, `take-over`, the account and folder loaded, the
  official file emptied, nothing offered after), kittest (asked before
  the wizard, running client, Check again, one folder unchecked, two
  `take-over`, the message, offered once, a refusal shown, Skip).

### Assistant (2026-12-13)

`src/gui/assistant/` (v35.0.5: `AssistantController`, its four models,
`AssistantUtils`, `AssistantClient` and `OcsAssistantConnector`):

- `nc_gui::assistant::Controller` has no I/O: each user action starts a
  request generation (`beginRequest`), the requests are queued as `Op`s
  (one running per kind, as the client's jobs) and sent as `ocs`
  requests; the answers of an older generation are dropped. Task types
  (chat, translations and single text → text types; chat first), tasks
  (the Assistant's, of the selected type; statuses mapped), the chat
  conversations and messages, the 2 s task poll (60 at most) and the 4 s
  chat poll (30 at most, then "No response yet" and "Retry response
  generation"), `417` as "still generating".
- Requests: `taskprocessing/tasktypes`, `tasks?taskType=`, `schedule`
  (JSON body where upstream posts a form; the chat type gets the system
  prompt and the first history entry), `task/<id>` DELETE;
  `apps/assistant/chat/sessions`, `messages`, `new_session` and
  `new_message` (PUT), `generate`, `check_generation`, `check_session`.
- `Capabilities::ncAssistantEnabled()` (enabled, 1.0.9 or later) in the
  account snapshot; the account page shows "Assistant" when connected and
  enabled, which opens the Assistant page of that account: the task type,
  then the conversations and messages (chat) or the tasks with Retry and
  Delete, the errors and states, and the input.
- Tests: testassistantmodels.cpp (4) and testassistantcontroller.cpp
  (13, the fake client being the queue of ops) plus task polling,
  "not available" and "busy" (`assistant/tests.rs`); the capability
  (`nc-dav`); a kittest walk of the chat workflow; and
  `tools/itest/run-assistant.sh`: Nextcloud 34 with the assistant app and
  no provider: the types it offers are all filtered out (sticker,
  audio chat, context agent), a session and its message are created,
  `generate` answers 400 (no provider: shown as the error), the session
  is listed again with its message and its title (`assistant_e2e.rs`).
- Not verified: a real answer from a language model (no provider on the
  bench), the non-chat task workflow against a server.

### LATER (after v1)

File
manager extensions (socket API), and VFS/E2EE if they are ever in scope.

### 9.1 Linux GUI test bench

Reuse the pattern of `~/.cache/claude-work/clap-adn-gui`:

- a container with Xvfb and `LIBGL_ALWAYS_SOFTWARE=1`, running under the
  host uid, with `--network host`;
- the debug binary built with `--features inspection`, run with
  `EGUI_INSPECTION=1`;
- `egui_mcp` (or the stdio client `guitest/mcp.py`) on 127.0.0.1:5719.

Additions for this project:

- `dbus-daemon --session` inside the container, plus the test SNI watcher
  and notification recorder, so the tray and notifications are asserted
  without a desktop;
- a Secret Service for the keyring (`gnome-keyring-daemon --unlock` with
  an empty password, or a file-backed store in test builds).

### 9.2 Windows VM bench

The disposable `winvm` container (with or without the GTX 1080
passthrough: Windows draws with wgpu, which falls back to WARP), driven through `~/.cache/claude-work/winvm/winssh` (SSH on
127.0.0.1:2222), `winui` (the interactive desktop session) and
`C:\cab\{input,shot}.ps1`.

- **Build:**
  - a quick check with `cargo check --target x86_64-pc-windows-gnu` on the
    host (the cross-platform probe trick);
  - real binaries from the `windows-2025` CI job, or built natively in the
    VM.
- **Server:** the itest server listens on 127.0.0.1:18080 only and must
  stay that way. Attach the VM container to the itest network
  (`docker network connect ncrs-itest-net <vm container>`) and map `nc` to
  the server's address in the VM's `hosts` file: `http://nc:18080` is
  already a trusted domain. Nothing is exposed on the host.
- **Takeover tests:** install the official v34.0.5 Windows client in the
  VM (it is disposable), set up a classic folder, then
  `ncsync takeover` / GUI takeover and hand-back.
- **Tray:** new icons land in the overflow, so click the chevron first, or
  set "always show" through the `NotifyIconSettings` registry key for the
  test.

### 9.3 Integration server

`tools/itest` (compose project `ncrs-itest`: `nextcloud:34-apache`, redis,
notify_push profile, nginx; 127.0.0.1:18080) stays the single test server.
It is separate from the production Nextcloud and nginx containers on the
same machine, and those must never be used for tests.

GUI tests add:

- a fixture user with an app password;
- `occ notification:generate` for server notifications;
- `files_lock` for lock tests;
- a self-signed TLS variant (an nginx profile with an `rcgen`
  certificate) to drive the SSL error dialog and the "Connect without TLS"
  path.

---

## 10. Decisions

Taken by Sylvain on 2026-11-02.

| # | Question | Decision |
|---|---|---|
| D1 | Product name, binary name, app id | **nc-client**, as the rest of the project already says "nc" for Nextcloud. Downloads `nc-client-cli-<target>` (`ncsync`, `ncsyncd`) and `nc-client-gui-<target>` (`nc-client`). App id `io.github.le_syl21.nc_client` (underscores, so it is also a valid D-Bus name), display name "nc-client", "for Nextcloud" in the descriptions only. |
| D2 | Which configuration file the GUI uses | **The ncsyncd file**: one configuration, the GUI and the daemon are interchangeable on a machine. |
| D3 | When ncsyncd holds the configuration | **Attach, designed in from the start.** The GUI talks to the engine through one interface with two implementations: in-process (it owns the lock) or remote (ncsyncd owns it, the GUI drives it over the control endpoint). The control protocol therefore carries every GUI operation and an event subscription (the `UiEvent` stream) from P0 on, and the GUI never reaches into the engine by another path. |
| D4 | macOS testing | **No Mac will be bought or rented** (revised 2026-11-03). macOS ships as **experimental**: built, signed and unit/integration-tested in CI on GitHub's macOS runners, which is the validation level. Not validated by hand on a real Mac, and said so in the README and docs: the GUI window, the menu-bar tray, the Keychain access prompt and the takeover from the sandboxed official app. No work item depends on a real Mac. |
| D5 | Windows tray right-click | One menu on both clicks. |
| D6 | Translations | Seed from upstream's `client_*.ts` (GPL, attribution) for the strings kept word for word. |
| D7 | Installers | **Binaries first** (archives with the binary, plus the `.desktop` file on Linux); installers later. Without an installer, Windows toasts carry a generic origin until the AppUserModelID is registered by one. 2026-12-13, Linux: **AppImage**, not Flatpak: it is what the official client ships; a sync client must reach any folder the user picks and start at login, which a Flatpak sandbox would have to be opened up for (`--filesystem=host`, autostart portal); and the engine runs inside `nc-client`, so one binary is enough. |
| D8 | macOS notifications | Deprecated `NSUserNotification` path for v1. 2026-12-13: `UNUserNotificationCenter` (`nc_platform::macos_notifications`, `objc2-user-notifications`) in `nc-client.app`, `notify-rust` outside a bundle. |
| D9 | MSRV | Bump to 1.89 for `File::try_lock`. |
| D10 | Sign-out from a GUI attached to ncsyncd | Signing out forgets the stored app password (upstream's invalidateToken), so a headless daemon could only come back through a Login Flow. **When the GUI drives a remote ncsyncd, its "Sign out" action is replaced by "Pause"**; signing out stays available behind an explicit confirmation that says the daemon will need a new login. The in-process GUI keeps upstream's sign-out. |
