# Virtual files (VFS) plan

Status: study, 2026-12-11. V0 to V5 are done (2026-12-11 to 2026-12-12); the
next beta waits for Sylvain's go.

Goal: virtual files, the way the official client does them, so that a user
can switch between the official client and ours (`ncsync takeover` /
`ncsync handback`) on a virtual-files folder **without downloading or
uploading anything**. In order of priority:

1. **Windows Cloud Files API** (`wincfapi`): the only real VFS. The kernel
   minifilter (`cldflt.sys`) shows placeholders in Explorer and calls the
   provider when a program opens a dehydrated file. The official client 35
   creates its Windows folders in this mode, and `ncsync takeover` refuses
   them today (see §1.3).
2. **Suffix mode** (`suffix`) on Linux, and on macOS as experimental: a
   dehydrated file is a 1-byte `name.nextcloud` file. There is no kernel
   help: the user hydrates by opening the `.nextcloud` file through our
   binary, or by an explicit action.
3. **xattr mode** and **macOS File Provider**: out of scope (§2.5).

Same rule as the rest of the port: ISO semantics with the official client.
That means the same journal (`metadata.type`, the `flags.pinState` table),
the same on-disk shapes (placeholders, suffix files, cfapi pin and in-sync
states), the same `nextcloud.cfg` keys (`virtualFilesMode`,
`FoldersWithPlaceholders`), and the same reactions to pin changes. Crates
follow [crates-vs-port.md](crates-vs-port.md): use a reputable crate at its
latest version when it gives the exact upstream behaviour, otherwise port.
Tests follow [test-parity.md](test-parity.md): the upstream test functions
are ported under their snake_case names.

Reference: [nextcloud/desktop](https://github.com/nextcloud/desktop) tag
**v34.0.5** (commit `62ebad6043b1e7c8e319f41be25d41f5a2c733e5`). `UP/` below
means that tree (shallow clone at
`~/.cache/claude-work/nextcloud-desktop-34.0.5`). Our paths are relative to
the repository root. Crate versions were checked on crates.io on 2026-12-11.

Contents:

1. [Summary](#1-summary)
2. [Upstream architecture](#2-upstream-architecture)
3. [What already exists in our code](#3-what-already-exists-in-our-code)
4. [Windows Cloud Files API in detail](#4-windows-cloud-files-api-in-detail)
5. [Suffix mode in detail](#5-suffix-mode-in-detail)
6. [User actions without a file manager extension](#6-user-actions-without-a-file-manager-extension)
7. [Crate choice for cfapi](#7-crate-choice-for-cfapi)
8. [Test strategy](#8-test-strategy)
9. [Phased implementation plan](#9-phased-implementation-plan)
10. [Decisions](#10-decisions)
11. [Risks](#11-risks)

---

## 1. Summary

### 1.1 Shape of the work

Upstream splits VFS into an engine-side interface (`OCC::Vfs`, `UP/src/common/vfs.h`)
and one plugin per mode. The sync engine calls the interface in about 250
places (discovery, propagation, metadata updates), and the GUI `Folder` drives
the mode switches and pin states. Our engine was ported with `VfsOff` built
in: every VFS-only branch upstream was either left out or reduced to its
`VfsOff` outcome, with a comment where it was. So the work is:

- **V0**: put the interface back into `nc-sync` (a `Vfs` trait, `VfsOff`
  default) and restore the VFS branches of discovery, propagation and the
  engine. No behaviour change with `VfsOff`.
- **V1**: port the suffix plugin and the `Folder` logic (mode switches, pin
  states, implicit hydration). It is fully testable on Linux CI with the
  upstream FakeFolder tests (`testsyncvirtualfiles.cpp`).
- **V2**: the user actions that replace the file manager extension: GUI
  actions, `ncsync` subcommands, control requests, and the `.nextcloud`
  double-click handler.
- **V3 to V5**: the cfapi plugin. First the Win32 layer in `nc-platform`,
  then `VfsCfApi`, the hydration job and folders on demand, then Windows
  integration and the takeover/handback acceptance in the VM.

### 1.2 Recommended decisions (details in §10)

| Topic | Recommendation |
|---|---|
| cfapi bindings | **Port `cfapiwrapper.cpp` on `windows-sys` 0.101.0** (feature `Win32_Storage_CloudFilters`) inside `nc-platform`, the only crate allowed `unsafe` besides the shell extension DLL (`nc-shellext`). Not `cloud-filter` 0.1.0 (§7). |
| Where VFS lives | `nc_sync::vfs`: the `Vfs` trait, `VfsOff`, `VfsSuffix`, and `VfsCfApi` behind `cfg(windows)` on top of `nc_platform::cfapi`. |
| Who hosts the hydration callbacks | The process that owns the folder's engine: `nc-client` in-process, or `ncsyncd` running as the logged-in user. No Windows service. |
| Hydration data path | In-process channels between the cfapi callback thread and the engine thread, instead of upstream's two `QLocalServer`s per request. Nothing visible changes. |
| Order | Engine + suffix first (V0–V2, Linux CI proves the shared engine branches), cfapi next (V3–V5). V3 can start in parallel with V1. |
| Folders on demand | **Included** in the cfapi phase. Official journals contain `ItemTypeVirtualDirectory` (7) rows, so a takeover needs them. |
| Windows sync-root identity | Register under our own provider name and move the official client's `SyncRootManager` key at takeover (restore it at handback). Verify in the VM, and fall back to reusing the official identity if Windows refuses (§10 D5). |
| Shell extensions (thumbnails, custom states) | Done 2026-12-13 (§9 "cfapi shell extensions"): `nc_shellext.dll`, our own classes. |
| xattr, macOS File Provider | Out (§2.5). |

### 1.3 The takeover gap today

In the Windows VM bench (2026-12-10, [gui-plan.md §9.2](gui-plan.md)), the
official client 35.0.5 created its folder with `virtualFilesMode=wincfapi`
in the `FoldersWithPlaceholders` group, with dehydrated placeholders on disk.
`ncsync takeover` refuses it through `FolderDefinition::check_supported`
(`crates/nc-daemon/src/folder_definition.rs:208-218`, called from
`crates/nc-daemon/src/takeover.rs:226`). `ncsyncd` startup skips such folders
too (`crates/nc-daemon/src/startup.rs:353,525`). The only way out is
"Disable virtual file support" in the official client, which downloads
everything. This plan closes that gap: a wincfapi folder becomes a normal
takeover target on Windows, and a suffix folder on Linux and macOS.

Refusing is right until then. With VFS off, a dehydrated placeholder looks
like a full-size file that cannot be read when no provider is connected, so
the engine would fail on it or treat it as a local change.

---

## 2. Upstream architecture

### 2.1 The `Vfs` interface (`UP/src/common/vfs.h`, `vfs.cpp`)

- `Vfs::Mode` (`vfs.h:113`): `Off`, `WithSuffix`, `WindowsCfApi`, `XAttr`.
  The configuration strings are `off`, `suffix`, `wincfapi`, `xattr`
  (`vfs.cpp:28-42`). **`modeFromString` does not know `xattr`**
  (`vfs.cpp:44-55`), so a configuration that says `xattr` loads as `Off`
  (with a warning in `FolderDefinition::load`). We already mirror this
  (`crates/nc-daemon/src/folder_definition.rs:73-80`).
- `VfsSetupParams` (`vfs.h:50-90`): the folder's local path (ends with `/`),
  display name and alias, the Explorer navigation pane CLSID, the remote
  path, the account, the journal, and the provider name and version
  (`Theme::appNameGUI()`, `Theme::version()`, `UP/src/gui/folder.cpp:585-595`).
- The virtual methods (`vfs.h:162-296`): `mode`, `fileSuffix`, `stop`,
  `unregisterFolder`, `socketApiPinStateActionsShown`, `isHydrating`,
  `updateMetadata`, `updatePlaceholderMarkInSync`, `isPlaceHolderInSync`,
  `createPlaceholder(s)`, `dehydratePlaceholder`, `needsMetadataUpdate`,
  `convertToPlaceholder`, `isDehydratedPlaceholder`, `statTypeVirtualFile`
  (overrides the local stat type during discovery), `setPinState`,
  `pinState`, `availability`, `fileStatusChanged`. There are also the
  signals `beginHydrating`, `doneHydrating`, `failureHydrating`.
- The db-backed helpers that suffix uses (`vfs.cpp:88-131`):
  `setPinStateInDb` (wipe the subtree, then set), `pinStateInDb`
  (`effectiveForPath`), and `availabilityInDb`, which combines
  `effectiveForPathRecursive` with `hasHydratedOrDehydratedFiles`.
- `VfsOff` (`vfs.h:328-369`): does nothing, `pinState` answers `AlwaysLocal`.
- Plugin selection (`vfs.cpp:156-271`): `bestAvailableVfsMode()` is
  cfapi > suffix > xattr > off. On Linux and macOS that means suffix.
- `checkAvailability` (`vfs.cpp:57-80`): for cfapi, the path must not be a
  drive root, must be NTFS, and must not be a network drive.

### 2.2 Pin states and availability (`UP/src/common/pinstate.h`)

- `PinState` (`pinstate.h:34`): `Inherited`, `AlwaysLocal`, `OnlineOnly`,
  `Unspecified`, `Excluded`. It mirrors `CF_PIN_STATE`.
- `VfsItemAvailability` (`pinstate.h:93`): `AlwaysLocal`, `AllHydrated`,
  `Mixed`, `AllDehydrated`, `OnlineOnly`. This is what the UI shows.
- Storage depends on the mode. **Suffix (and Off) keep pin states in the
  journal's `flags` table** (`UP/src/common/syncjournaldb.cpp:536-538`,
  `internalPinStates()` `syncjournaldb.h:352,388`). **cfapi keeps them in
  the file system**, as NTFS cloud pin attributes set with `CfSetPinState`
  and read back from `CfGetPlaceholderInfo`
  (`UP/src/libsync/vfs/cfapi/vfs_cfapi.cpp:312-346`). For cfapi the journal
  `flags` table holds no pin state. This matters for takeover: a cfapi pin
  state travels with the files, not with the journal.

### 2.3 Journal item types (`UP/src/csync/csync.h:180-191`)

| `metadata.type` | Name | Meaning |
|---:|---|---|
| 0 | `ItemTypeFile` | a hydrated file (with cfapi, still a full placeholder) |
| 2 | `ItemTypeDirectory` | a populated directory |
| 4 | `ItemTypeVirtualFile` | a dehydrated file |
| 5 | `ItemTypeVirtualFileDownload` | a dehydrated file the user wants hydrated (set by `markVirtualFileForDownloadRecursively`, `implicitlyHydrateFile`, the cfapi "pinned + sparse" stat) |
| 6 | `ItemTypeVirtualFileDehydration` | a hydrated file that should be dehydrated (normally a transient discovery type) |
| 7 | `ItemTypeVirtualDirectory` | a cfapi "folder on demand", not populated yet |

### 2.4 How the engine uses the interface

**Local discovery.** `csync_vio_local_readdir` passes every entry to
`vfs->statTypeVirtualFile` (`UP/src/csync/vio/csync_vio_local_unix.cpp:116`,
`csync_vio_local_win.cpp:139`). The local info then gets `isVirtualFile` and
`isMetadataMissing` (`UP/src/libsync/discoveryphase.cpp:404-413`).

**Reconcile** (`UP/src/libsync/discovery.cpp`, about 130 VFS references):

- The pin state is inherited per directory job: `computePinState`
  (`:2496-2504`) and `setupDbPinStateActions` (`:2506-2528`). For suffix,
  that function turns db `File` + `OnlineOnly` into `VirtualFileDehydration`
  and `VirtualFile` + `AlwaysLocal` into `VirtualFileDownload`.
- New remote items: `postProcessServerNew` (`:680-735`). A new remote file
  becomes `ItemTypeVirtualFile` unless the effective pin is `AlwaysLocal`
  or the name is an exclude file. With cfapi, a new remote directory
  becomes `ItemTypeVirtualDirectory` (`:688-696`), and discovery does not
  recurse into it (`:1989-1992`).
- The suffix name juggling: `addVirtualFileSuffix` / `hasVirtualFileSuffix` /
  `chopVirtualFileSuffix` (`:2312-2340`), plus the db wipe of non-virtual
  `.nextcloud` rows in `process()` (`:130-200`).
- Server changes on a local virtual file decay to `UPDATE_METADATA`
  (`:1216` and around). Dehydration and hydration requests come from local
  state (`:1323-1424`). Stale virtual directories without a db row are
  removed (`:1609-1652`). "Placeholder not in sync" becomes
  `UPDATE_VFS_METADATA` (`:1917-1931`).
- `DiscoveryPhase::activeFolderSizeLimit` and the external-storage
  confirmation are off when VFS is on (`discoveryphase.cpp:57,93`).

**Propagation**:

- `PropagateDownloadFile::startAfterIsEncryptedIsChecked`
  (`UP/src/libsync/propagatedownload.cpp:484-545`): a `VirtualFileDehydration`
  item calls `dehydratePlaceholder`, a `VirtualFile` item calls
  `createPlaceholder`, and neither downloads anything.
- `startDownload` (`:637-646`): a `VirtualFileDownload` item drops the
  suffix from the target name. `downloadFinished` (`:1212`, `:1254-1355`):
  convert the temp file to a placeholder, move the suffix pin state, and
  reset an `OnlineOnly` pin to `Unspecified`.
- `OwncloudPropagator::staticUpdateMetadata`
  (`UP/src/libsync/owncloudpropagator.cpp:1108-1132`) calls
  `vfs->convertToPlaceholder` after every completed item.
  `PropagateVfsUpdateMetadataJob` (`:1847`) handles `UPDATE_VFS_METADATA`.
- cfapi only: new virtual files are created in batches by
  `BulkPropagatorDownloadJob` (`owncloudpropagator.cpp:693-704`,
  `UP/src/libsync/bulkpropagatordownloadjob.cpp`).
- Uploads reset an `OnlineOnly` pin after upload
  (`propagateupload.cpp:852-870`, `bulkpropagatorjob.cpp:552-567`). Local
  renames move pin states (`propagatorjobs.cpp:387-608`). Remote moves of
  suffix files rename the suffix twin (`propagateremotemove.cpp:116-150,262-302`).
  Moving to the trash is cfapi only (`propagatorjobs.cpp:162`).

**Sync engine** (`UP/src/libsync/syncengine.cpp`):

- `UPDATE_METADATA` (`:376-415`): a plain file in a VFS folder is converted
  to a placeholder, and a virtual file gets its on-disk metadata updated.
- `shouldRestartSync` (`:1151`) is a cfapi-only safety net against lost
  local renames.
- `wipeVirtualFiles` (`:1411-1441`, used when VFS is switched off or suffix
  is upgraded to cfapi) and `switchToVirtualFiles` (`:1443-1462`, which
  converts every journal entry to a placeholder).

**GUI `Folder`** (`UP/src/gui/folder.cpp`):

- `startVfs` (`:571-626`) calls `checkAvailability`, starts the plugin and
  marks the db temporaries as excluded.
- The suffix → cfapi upgrade at construction (`:140-158`).
- `slotWatchedPathChanged` (`:652-735`): an ignored path gets `Excluded`
  pin. A notification without an mtime or size change is not spurious when
  the pin state contradicts the record, or when the placeholder is not in
  sync. This is how Explorer's pin and unpin actions reach the engine. The
  Windows watcher listens to `FILE_NOTIFY_CHANGE_ATTRIBUTES` for exactly
  this (`UP/src/gui/folderwatcher_win.cpp:65-68`).
- `implicitlyHydrateFile` (`:845-883`) sets the db type to
  `VirtualFileDownload`, resets an `OnlineOnly` pin and schedules a sync.
  It is used for suffix double-clicks.
- `setVirtualFilesEnabled` (`:887-916`): wipe, stop, unregister, swap the
  plugin, start, then `switchToVirtualFiles` when turning it on.
  `setRootPinState` (`:918-927`). `correctPlaceholderFiles` (`:1233-1245`,
  run once, with the `placeholders_corrected` key-value).
- Hydration UI hooks (`:1667-1700`).

**Settings and wizards.** The folder menu offers "Availability" (keep on
device / free up space) and "Enable/Disable virtual file support"
(`UP/src/gui/accountsettings.cpp:815-845`, slots `:1099-1260`). Turning VFS
on wipes the selective-sync blacklist, sets the root pin to `Unspecified`
and makes the old blacklisted folders `OnlineOnly`. Turning it off sets
`AlwaysLocal`, which downloads everything. New VFS folders start with the
root pin `OnlineOnly` (`accountsettings.cpp:966-970`,
`wizard/accountwizardcontroller.cpp:1613`, `folderman.cpp:398`). The
checkbox is checked by default only for cfapi. **Suffix is shown only with
`showExperimentalOptions`** (`UP/src/libsync/theme.cpp:1051-1055`).

**Socket API** (file manager extensions). `MAKE_AVAILABLE_LOCALLY` and
`MAKE_ONLINE_ONLY` (`UP/src/gui/socketapi/socketapi.cpp:1017-1060`) set the
pin state and schedule a local discovery. `GET_MENU_ITEMS` builds the
availability submenu from merged `VfsItemAvailability` (`:1495-1560`).
Ported on Linux since 2026-12-13 (`nc-daemon/src/socket_api.rs`, see
"Socket API for the Linux file managers" below); §6 lists the other ways
in.

**Suffix double-click.** `Application` treats a command-line argument
ending in `.nextcloud` as "open this virtual file"
(`UP/src/gui/application.cpp:1078-1080`). `openVirtualFile`
(`:1375-1395`) hydrates the file, waits for the sync to finish, then opens
the real file. Linux registers the MIME type `application/vnd.nextcloud`
with the glob `*.nextcloud` (`UP/src/gui/owncloud.xml.in`) in the
`.desktop` file (`UP/mirall.desktop.in:11`). Windows and macOS register a
file association in the installer and Info.plist.

### 2.5 Modes in and out

| Mode | Upstream platforms | Here | Why |
|---|---|---|---|
| `wincfapi` | Windows 10 1709+ (plugin built `if (WIN32)`, `UP/src/libsync/vfs/cfapi/CMakeLists.txt:3`) | **IN** (priority) | The only real VFS, the official default on Windows, and needed for takeover. |
| `suffix` | every OS (no CMake condition); shown only with `showExperimentalOptions` | **IN**: Linux, and macOS as experimental | Same code everywhere. Linux users of the official client can have suffix folders, so takeover needs it. |
| `xattr` | Linux only (`vfs/xattr/CMakeLists.txt:3`), and `modeFromString` cannot even load it | **OUT** | A config can never select it in v34.0.5. `testsyncxattr.cpp` is n/a. |
| macOS File Provider | `BUILD_FILE_PROVIDER_MODULE`, a Swift app extension + NextcloudFileProviderKit | **OUT** | A separate sandboxed, signed extension architecture with nothing in common with the `Vfs` plugins. It cannot be tested without a Mac (gui-plan D4). |
| cfapi shell extensions (thumbnail provider, custom state provider DLL, `UP/src/libsync/vfs/cfapi/shellext/`, `UP/src/gui/shellextensionsserver.cpp`) | Windows | **IN** (2026-12-13) | A COM DLL (`crates/nc-shellext`) that Explorer runs in a surrogate and that asks the engine over a pipe. |

---

## 3. What already exists in our code

Found with `grep -rniE "pinstate|virtual|\bvfs\b|ItemType" crates`.

**Ready (ported and tested):**

| Piece | Where | State |
|---|---|---|
| `PinState`, `VfsItemAvailability` | `crates/nc-journal/src/pinstate.rs` | Complete. The doc comment says the engine "only reads them back". |
| `ItemType` including 4–7 | `crates/nc-journal/src/csync.rs:20-46` | Complete. |
| `SyncJournalFileRecord::is_virtual_file`, `is_directory` (7 counts) | `crates/nc-journal/src/journal/record.rs:91-106` | Complete. |
| `flags` table, `PinStateInterface` (`raw_for_path`, `effective_for_path`, `effective_for_path_recursive`, `set_for_path`, `wipe_for_path_and_below`, `raw_list`) | `crates/nc-journal/src/journal/mod.rs:3215-3360`, `effective_pin_for_path` `:1562-1590` | Complete; `test_pin_state` ported (`journal/tests.rs:412`). |
| `has_hydrated_or_dehydrated_files` | `journal/mod.rs:2143-2180` | Complete. |
| `mark_virtual_file_for_download_recursively` | `journal/mod.rs:3101-3150` | Complete. |
| `get_files_below_path`, key-value store, `force_remote_discovery_next_sync`, `schedule_path_for_remote_discovery` | `journal/mod.rs:1919,2288,2819-2829` | Complete. |
| `VfsMode` + `virtualFilesMode` load/save, `FoldersWithPlaceholders`, `version=3` for cfapi, the `usePlaceholders` migration | `crates/nc-daemon/src/folder_definition.rs:20-80,220-272` | Complete. Note `upgrade_vfs_mode` (`:98-99`). |
| `LocalInfo::is_virtual_file`, `is_metadata_missing`; `FileStat::is_metadata_missing` | `crates/nc-sync/src/discovery.rs:80-95`, `crates/nc-sync/src/filesystem.rs:47-56` | Fields exist; nothing sets them. |
| `Instruction::UpdateVfsMetadata` | `crates/nc-sync/src/item.rs:52-53` | Enum value only. |
| `--isvfsenabled` provisioning flag | `crates/ncsync/src/provisioning.rs:52,73-79,246-251` | Parsed, and `1` is refused. |
| Windows watcher with `FILE_NOTIFY_CHANGE_ATTRIBUTES` | `crates/nc-platform/src/windows.rs:326-329` | Ready for pin changes. |
| Windows inode masked to 48 bits | `nc-platform` (fixed 2026-12-10) | Needed for ISO journals. |

**Stubbed (`VfsOff` baked in, each place has a comment):**

| Place | What it does now | What V0 restores |
|---|---|---|
| `crates/nc-sync/src/options.rs:7-8` | "the VFS is always off" | `SyncOptions::vfs: Rc<dyn Vfs>` (upstream `_vfs`). |
| `crates/nc-sync/src/discovery.rs:30-33` (module doc), `:634` `active_folder_size_limit`, `:1809` "(Virtual files are off: new remote files are always downloaded.)", `:2086` E2EE+VFS branch, `:3231` "virtual items become plain files again" | `VfsOff` outcomes | `postProcessServerNew`, `setupDbPinStateActions`, `computePinState`, the suffix helpers, the `processFileFinalize` VFS branches, the stat hook. (`:697-704`, `:1732-1770`, `:2040-2047`, `:2177-2236`, `:2454` already carry the type-independent parts.) |
| `crates/nc-sync/src/engine.rs:790` (`shouldRestartSync`), `:918-919`, `:1411` (UPDATE_METADATA "virtual file metadata: the VFS is off") | skipped | `syncengine.cpp:376-415,1151`. |
| `crates/nc-sync/src/propagator/download.rs:479-481` ("ignored virtual file type"), `:1097` | downgrades `VirtualFile` to `File` | `propagatedownload.cpp:484-545,637-646,1212,1254-1355`. |
| `crates/nc-sync/src/propagator/mod.rs:671` (`updateMetadata` = `staticUpdateMetadata` with VFS off) | no `convertToPlaceholder` | `owncloudpropagator.cpp:1108-1132,1847`. |
| `crates/nc-sync/src/propagator/bulk.rs:1046` (online-only pin reset) | skipped | `bulkpropagatorjob.cpp:552-567`. |
| `crates/nc-sync/src/propagator/local.rs:123` (trash is cfapi-only) | skipped | `propagatorjobs.cpp:162`. |
| `crates/nc-sync/src/filesystem/unix.rs`, `filesystem/windows.rs:36-60` | no `statTypeVirtualFile` hook. Windows uses `fs::read_dir` + `symlink_metadata`, which gives neither the reparse tag (`dwReserved0`) nor the pinned/unpinned attributes in one call | Windows readdir over `FindFirstFileExW` like `csync_vio_local_win.cpp`, plus the hook. |
| `crates/nc-daemon/src/folder.rs:740-741` (ignored path → `Excluded` pin "which VfsOff ignores"), `:771-779` (spurious-notification rule reduced to `!is_virtual_file()`), `:888` (`updatePlaceholderMarkInSync` no-op), `:912` (lock imposed) | `VfsOff` outcomes | `folder.cpp:652-735` in full. |
| `crates/nc-daemon/src/folder_definition.rs:208-218` `check_supported` | refuses every mode except `off` | Accept `suffix` everywhere and `wincfapi` on Windows. Refuse `wincfapi` on other OSes (a config copied from Windows). |
| `crates/nc-daemon/src/folder_definition.rs:236-238` | `save()` **removes `navigationPaneClsid`** | **A takeover bug on Windows, VFS or not**: the official client loses its navigation pane CLSID after a handback. Keep the value (upstream `folder.cpp:1915-1919`). Fix in V5, or earlier as a standalone fix. |
| `crates/nc-testutils/src/lib.rs:45` | `switchToVfs` "pending" | FakeFolder `switch_to_vfs` (`UP/test/syncenginetestutils.cpp:1303-1336`). |
| `docs/test-parity.md:21,398` | VFS test files "out of scope"; the `WithSuffix`/`WindowsCfApi` rows of `testMovedWithError` n/a | Ported in V1/V4. |

Nothing exists for: the `Vfs` trait, any plugin, hydration, cfapi bindings,
the control requests or CLI for pin states, or the GUI actions.

---

## 4. Windows Cloud Files API in detail

Source: `UP/src/libsync/vfs/cfapi/` (`vfs_cfapi.cpp` 660 lines,
`cfapiwrapper.cpp` 1259, `hydrationjob.cpp` 384) and
`UP/src/libsync/bulkpropagatordownloadjob.cpp`.

### 4.1 Registration (`cfapiwrapper.cpp:775-951`)

- **Sync root id** (`:787-789`): `providerName!<user SID>!<account
  displayName>!<folder alias>`, for example
  `Nextcloud!S-1-5-21-…-1001!win@nc:18080!1`. `displayName` is
  `user@host[:port]` (`UP/src/libsync/account.cpp:181-195`). We have the
  same formula in `crates/nc-daemon/src/account_setup.rs:200`.
- **Registry keys** (`createSyncRootRegistryKeys`, `:775-829`), written under
  **`HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager\<id>`**:
  `Flags` (34 = full, including the cfapi context menu; 2 = without it,
  `:44-45`), `DisplayNameResource` (`Folder::sidebarDisplayName`),
  `IconResource` (`<exe>,0`), `UserSyncRoots\<SID>` = path,
  `CustomStateHandler` / `ThumbnailProvider` (shell extension CLSIDs), and
  `NamespaceCLSID` (the navigation pane CLSID). The shell extension COM
  classes go to `HKCU\Software\Classes\CLSID` and `AppID`
  (`vfs_cfapi.cpp:34-114`).
- **`CfRegisterSyncRoot`** (`:862-899`) with `CF_REGISTER_FLAG_UPDATE`.
  Policies: hydration `FULL`, population `PARTIAL`, in-sync
  `PRESERVE_INSYNC_FOR_SYNC_ENGINE`, hardlinks `NONE`.
- **`CfConnectSyncRoot`** (`:939-951`) with `REQUIRE_PROCESS_INFO |
  REQUIRE_FULL_FILE_PATH | BLOCK_SELF_IMPLICIT_HYDRATION`, and the callback
  table of `:650-659`.
- `unregisterFolder` (`vfs_cfapi.cpp:157-168`) deletes the registry key,
  calls `CfUnregisterSyncRoot` (`cfapiwrapper.cpp:920-937`), and removes the
  shell extension classes when no sync root is left. `stop()` only
  disconnects (`vfs_cfapi.cpp:147-155`).

### 4.2 Callbacks (`cfapiwrapper.cpp:223-659`)

All callbacks run on OS thread-pool threads. Only these are registered:

| Callback | Upstream behaviour |
|---|---|
| `FETCH_DATA` (`:223-404`) | Refuse when `ProcessInfo` is missing, or when the requester is our own PID (deadlock guard). Post `requestHydration` to the main thread and block until "ready" or "failed". Then connect to two local sockets named after the request id (`<transferKey hex>` and `<id>:cancellation`). Forward the received bytes with `CfExecute(TRANSFER_DATA)` in **multiples of 4096**, only the last block shorter (`:346-363`), and report progress with `CfReportProviderProgress` (`:94-132`). At the end call `finalizeHydrationJob` (blocking queued), and on failure send `STATUS_UNSUCCESSFUL`. |
| `CANCEL_FETCH_DATA` (`:452-472`) | Post `cancelHydration(requestId)`. |
| `FETCH_PLACEHOLDERS` (`:522-632`) | **Folders on demand.** Same PID guard. Map the path to the server path, run `Account::listRemoteFolder` (a PROPFIND depth 1 that skips names already in the journal, `UP/src/libsync/account.cpp:1233-…`), answer with `CfExecute(TRANSFER_PLACEHOLDERS)` with `DISABLE_ON_DEMAND_POPULATION` and every entry `MARK_IN_SYNC` (`:134-221`), then `finalizeNewPlaceholders` writes the journal rows (type 7 for directories, 4 for files, 5 for exclude files) and sets the directory's own row to type 2 (`vfs_cfapi.cpp:533-607`). |
| `CANCEL_FETCH_PLACEHOLDERS`, `NOTIFY_FILE_OPEN_COMPLETION`, `NOTIFY_FILE_CLOSE_COMPLETION`, `VALIDATE_DATA` | Log only. |

**Not registered**: `NOTIFY_DELETE`, `NOTIFY_RENAME`, `NOTIFY_DEHYDRATE`
and their completions. Explorer deletes, renames and dehydrates on its own,
and the engine sees the result through the watcher and discovery. This is
the main reason against `cloud-filter` (§7).

### 4.3 Placeholders and states

| Operation | Upstream | Win32 |
|---|---|---|
| create (one or a batch) | `createPlaceholderInfo` / `createPlaceholdersInfo` (`:1071-1178`) | `CfCreatePlaceholders` with `MARK_IN_SYNC`, the file id as `FileIdentity`, size and the four times = remote mtime. Directories get `DISABLE_ON_DEMAND_POPULATION`. Then the pin is set to `UNPINNED` when the parent is unpinned, otherwise `INHERIT`. Items with mtime ≤ 0 are skipped. |
| convert a local file | `convertToPlaceholder` (`:1219-1245`) | `CfConvertToPlaceholder` with `MARK_IN_SYNC`. Directories also get `ENABLE_ON_DEMAND_POPULATION` (type 7) or `ALWAYS_FULL`. **The identity here is the file id as a NUL-terminated UTF-16 string**, unlike create (raw bytes). Port that quirk as is. Then copy the pin from `replacesPath` or set `Inherited`. |
| update metadata / mark in sync | `updatePlaceholderState` (`:409-450`) | `CfUpdatePlaceholder` with `MARK_IN_SYNC` (+ `ENABLE_ON_DEMAND_POPULATION` for unencrypted directories). The pin is **restored after every update** because Windows tends to lose it. |
| dehydrate | `dehydratePlaceholder` (`:1185-1217`) | Set `OnlineOnly`, then `CfUpdatePlaceholder(DEHYDRATE | MARK_IN_SYNC)` over `[0,size)`. When the file is not a placeholder: `CfConvertToPlaceholder(DEHYDRATE)`. |
| pin state | `setPinState` (`:1057-1069`), mapping `:75-92`, `:670-702` | `CfSetPinState` with `NONE` / `RECURSE` / `RECURSE_ONLY`. |
| in sync? | `isPlaceHolderInSync` (`:1252-1259`) | `CfGetPlaceholderInfo(BASIC).InSyncState`. |
| dehydrated? | `isSparseFile` (`:990-995`) | `FILE_ATTRIBUTE_SPARSE_FILE`. |
| handle | `handleForPath` (`:997-1031`) | `CfOpenFileWithOplock` / `CfCloseHandle`. |

`statTypeVirtualFile` (`vfs_cfapi.cpp:273-310`) works on the
`WIN32_FIND_DATA` of the readdir:

- a directory with a cloud reparse tag is `VirtualDirectory` (and the
  reparse flag is cleared);
- sparse + pinned is `VirtualFileDownload`;
- not sparse + unpinned (and not an exclude file) is
  `VirtualFileDehydration`;
- sparse is `VirtualFile`;
- `is_metadata_missing` = no cloud tag.

This is how Explorer's "Always keep on this device" and "Free up space"
become sync work with no extension at all.

### 4.4 Hydration job (`hydrationjob.cpp`, `vfs_cfapi.cpp:401-531`)

- `requestHydration` (`vfs_cfapi.cpp:426-462`): the record must exist and
  be virtual. A dehydrated placeholder whose record says otherwise is fixed
  to `VirtualFileDownload`.
- `scheduleHydrationJob` (`:470-500`): refuse duplicates, emit
  `beginHydrating`, start the job, emit `hydrationRequestReady`.
- `HydrationJob::start` (`hydrationjob.cpp:139-181`): two `QLocalServer`s.
  On connection it runs `GETFileJob` (`:352-362`) streaming
  `remoteRoot + path` straight into the socket. There is no temp file and
  no checksum check. E2EE files take another path (see "E2EE + VFS"
  under §9).
- `finalize` (`:244-286`): on success the record type becomes `File` (0), on
  error or cancel `VirtualFile` (4). The size is updated from disk. On
  cancel the partial file is removed and a fresh placeholder created.
- Errors are reported with `DownloadError_Virtual_File_Hydration_Failure`
  (client status reporting) and shown in the GUI (`folder.cpp:1692-1700`).

The two local sockets are an in-process mechanism between the callback
thread and the main thread. Nothing outside the process uses them. In Rust:
the callback thread sends a request over the engine's event channel and
receives `Ready | Failed`, then data chunks, on a std channel. A
cancellation flag is shared. The engine side runs the existing streaming
GET (`nc-dav` jobs, as in `propagator/download.rs`) and pushes chunks into
the channel. D4.

### 4.5 Who must be running

- A dehydrated placeholder can be **listed** without any provider, but
  **opening** it needs a process connected to the sync root
  (`CfConnectSyncRoot`). Otherwise Windows answers "the cloud file provider
  is not running" and nothing is lost.
- The connection belongs to the process that owns the folder's engine:
  - **`nc-client` in-process** (the normal Windows setup). The GUI's
    autostart (`crates/nc-gui/src/autostart.rs`) should be on by default
    once a folder uses virtual files.
  - **`ncsyncd`**, when it owns the configuration. It must run in the
    user's session (logon autostart). A Windows service in session 0 cannot
    serve a user's sync roots, so a service stays out (gui-plan "Windows
    service later").
  - A GUI attached to a remote `ncsyncd` (gui-plan D3) does not connect.
    It sends pin and hydration requests over the control endpoint (§6).
- Only one connection per sync root is possible. The official client and
  ours can never both serve a folder, which matches the guard and the "stop
  the official client first" rule of takeover.
- `ncsync` (CLI, a separate process) never connects. It sets pin states
  directly with `CfSetPinState`, which is allowed for any process just like
  Explorer does it. The running engine sees the attribute change through
  its watcher. Opening a dehydrated file from `ncsync` would hydrate it
  through the engine, so the CLI must not read file contents there.
- Self-hydration: our own engine must never read a dehydrated file
  (checksums, conflict comparison). `BLOCK_SELF_IMPLICIT_HYDRATION` plus the
  PID check turn a mistake into an error instead of a deadlock. The engine
  thread must never block waiting for a callback.

### 4.6 Takeover and handback of a wincfapi folder

What must survive a switch: the journal (types 0/2/4/5/7, file ids,
etags), the placeholders (identity = file id, in-sync flags, sparse state),
the cfapi pin attributes, and the configuration (`FoldersWithPlaceholders`,
`virtualFilesMode=wincfapi`, `version=3`, `navigationPaneClsid`).

- **Takeover** (official client stopped, so its connection is gone):
  1. Move the folder definition as today, and keep `navigationPaneClsid`.
  2. Sync root: `CfRegisterSyncRoot(UPDATE)` with our provider name and
     version, then move the official `SyncRootManager\Nextcloud!…` key to
     ours (backed up in `[ncsyncdTakeover]` like the configuration). Drop
     the `CustomStateHandler` / `ThumbnailProvider` values, which point to
     the official DLL that talks to the official client; our registration
     then writes our own classes when `nc_shellext.dll` is installed. D5,
     D6.
  3. Connect. The first sync must transfer nothing and hydrate nothing:
     every journal row matches.
- **Handback**: disconnect (`stop()`), restore the official key, and
  **never call `CfUnregisterSyncRoot`**, because what Windows does with
  dehydrated placeholders of an unregistered root is exactly what we must
  not risk. The official client's `startImpl` re-registers
  (`CF_REGISTER_FLAG_UPDATE`), rewrites its keys and shell extension
  classes, and connects (`vfs_cfapi.cpp:127-145`).
- `upgrade_vfs_mode` (suffix → cfapi, `folder.cpp:140-158`) is ported as is
  for old Windows configurations.

---

## 5. Suffix mode in detail

Source: `UP/src/libsync/vfs/suffix/vfs_suffix.cpp` (191 lines) plus the
suffix branches of discovery and propagation.

- Suffix: `APPLICATION_DOTVIRTUALFILE_SUFFIX` = `"." + "nextcloud"`
  (`UP/NEXTCLOUD.cmake:87`, `UP/config.h.in:36`). The journal row of a
  dehydrated file is **`name.nextcloud`** with type 4. Its pin state is
  stored at the hydrated path (`implicitlyHydrateFile` comment,
  `folder.cpp:873-875`).
- Placeholder (`vfs_suffix.cpp:80-109`): a 1-byte file containing `" "`,
  mtime = remote mtime. Refuse to overwrite an existing non-placeholder.
  `isDehydratedPlaceholder` = name ends with the suffix and size is 1
  (`:166-172`). `statTypeVirtualFile` = name ends with the suffix
  (`:174-181`).
- Dehydration (`:126-157`): create `name.nextcloud`, remove `name`, move a
  non-inherited pin, and turn a contradictory `AlwaysLocal` into
  `Unspecified`.
- `startImpl` (`:37-56`): delete journal rows for non-virtual paths that
  end with `.nextcloud` (real files synced before VFS was enabled).
- Pin states: journal only (`setPinStateInDb`, `availabilityInDb`).
- Hydration: no kernel callback. The user hydrates through:
  - our binary as the handler of `*.nextcloud` (`nc-client file.nextcloud`,
    a second instance forwards to the running one like `show`), which runs
    `implicitlyHydrateFile` then opens the real file after the sync, like
    `Application::openVirtualFile`;
  - `ncsync hydrate PATH` / the GUI's "Availability → Make always
    available locally";
  - pinning a parent `AlwaysLocal`.
- Linux desktop integration: ship a shared-mime-info XML (glob
  `*.nextcloud`) and add the MIME type to our `.desktop` file, as upstream
  does with `application/vnd.nextcloud`. The MIME name is D11.
- Upstream shows suffix only with `showExperimentalOptions=true` (a
  `[General]` key of `nextcloud.cfg`). We do the same in the GUI. The CLI
  allows it with an "experimental" note (D8).
- macOS: the same code. Upstream does not run `testsyncvirtualfiles` on
  Apple (`UP/test/CMakeLists.txt:68-71`), so ours runs it on macOS CI too
  but ships macOS suffix as experimental (gui-plan D4).

---

## 6. User actions without a file manager extension

Upstream reaches pin states through the socket API (Dolphin, Nautilus,
Finder, the Windows shell extension) and the settings folder menu. On
Linux the socket API and the Nautilus/Nemo/Caja and Dolphin extensions are
ported (2026-12-13); Finder has none. The other ways in:

| Upstream | Replacement |
|---|---|
| Explorer cloud-files menu (Windows, sync root `Flags=34`) | Unchanged: it is Windows'. Explorer sets the pin attributes, and our watcher plus `statTypeVirtualFile` do the rest. |
| `MAKE_AVAILABLE_LOCALLY` / `MAKE_ONLINE_ONLY` (`socketapi.cpp:1017-1060`) | `ncsync availability PATH... --always-local` / `--online-only`; control request `SetPinState { path, state }`; GUI folder page "Availability" on the folder and on any subfolder in the tree (`slotSetSubFolderAvailability`, `accountsettings.cpp:1252`). |
| `GET_MENU_ITEMS` availability text (`socketapi.cpp:1495-1560`, `guiutility.cpp:87-110`) | `ncsync availability PATH` (no flag) prints the merged `VfsItemAvailability`; the GUI shows it in the folder row tooltip. |
| "Enable / Disable virtual file support" (`accountsettings.cpp:1099-1233`) | `ncsync folder vfs FOLDER on|off`; control request `SetVirtualFiles { alias, enabled }`; the same GUI menu entries and the same confirmation text. |
| Folder wizard "Use virtual files…" (`folderwizard.cpp:589-644`) | `ncsync folder add … --virtual-files` (root pin `OnlineOnly`); GUI checkbox, checked by default on Windows, shown on Linux and macOS only with `showExperimentalOptions`. `--isvfsenabled 1` provisioning is accepted (`crates/ncsync/src/provisioning.rs:246-251`). |
| Double-click a `.nextcloud` file (`application.cpp:1375-1395`) | `nc-client FILE.nextcloud` and `ncsync hydrate FILE.nextcloud [--open]`. |
| Hydration errors dialog (`vfsdownloaderrordialog`, `folder.cpp:1692-1700`) | A desktop notification plus an Activity entry (`UiEvent`). |

Every request works the same in-process and over the control endpoint
(gui-plan D3). When no engine runs, `ncsync` applies what is
process-independent itself: a suffix pin goes into the journal (picked up
at the next start, which runs a full local discovery), and a cfapi pin goes
through `CfSetPinState`. It says so in its output.

`ncsync sync` (the nextcloudcmd mode) stays VFS-off, like `nextcloudcmd`
(D9).

---

## 7. Crate choice for cfapi

### 7.1 Candidates (crates.io, 2026-12-11)

| Crate | Latest | Notes |
|---|---|---|
| **`windows-sys`** | **0.101.0** (2026-11-30), MSRV 1.85 | Raw bindings from Microsoft's metadata. Feature `Win32_Storage_CloudFilters` has **every function upstream uses**: `CfRegisterSyncRoot`, `CfUnregisterSyncRoot`, `CfConnectSyncRoot`, `CfDisconnectSyncRoot`, `CfExecute`, `CfReportProviderProgress`, `CfCreatePlaceholders`, `CfConvertToPlaceholder`, `CfUpdatePlaceholder`, `CfSetPinState`, `CfGetPlaceholderInfo`, `CfOpenFileWithOplock`, `CfCloseHandle` (checked in the 0.101.0 sources). Already a dependency of `nc-platform`, at 0.61.2 (bump to 0.101.0). |
| `windows` | 0.101.0 | Same metadata with COM/WinRT wrappers. Not needed (no WinRT on upstream's path). |
| `cloud-filter` | 0.1.0 (2026-11-26), MSRV **1.93**, MIT, depends on `windows` **0.62.2** | Fork of `wincs` by one maintainer. Safe wrapper, actively developed. |
| `wincs` | 0.1.1 (2026-04-09) | The abandoned-then-revived original; superseded by `cloud-filter`. |
| `aster_forge_cloud_files_windows` | 0.1.0-alpha.3 | Alpha, product-specific. |

### 7.2 Why not `cloud-filter` 0.1.0

Read in its 0.1.0 sources:

- **Registration** goes through WinRT `StorageProviderSyncRootManager::Register`
  (`src/root/sync_root_id.rs:162-192`), not `CfRegisterSyncRoot` + the
  `SyncRootManager` keys upstream writes by hand. The registry layout would
  differ from what the official client writes and expects to update at
  handback.
- **The callback table is fixed** (`src/filter/proxy.rs:45-86`): it always
  registers `NOTIFY_DELETE`, `NOTIFY_RENAME`, `NOTIFY_DEHYDRATE` and their
  completions. The default handlers answer "not supported"
  (`src/filter/sync_filter.rs:95-145`). Explorer deletes and renames of
  placeholders would wait for, or be refused by, our process. Upstream
  registers none of them (§4.2).
- **`connect` always spawns its own `ReadDirectoryChangesW` thread**
  (`src/root/session.rs:49-51`, `src/root/state_watcher.rs`). That
  duplicates our ported watcher, with different buffer and overflow
  semantics.
- MSRV 1.93 is above ours (1.89, gui-plan D9), and it is on `windows` 0.62,
  not the latest.
- It does cover every flag we need (convert `ALWAYS_FULL` /
  `ENABLE_ON_DEMAND_POPULATION` / `DEHYDRATE`, update `DEHYDRATE` /
  `ENABLE_ON_DEMAND_POPULATION`, transfer-placeholders
  `DISABLE_ON_DEMAND_POPULATION`, pin recurse modes). Coverage is not the
  problem; the imposed behaviour is.

**Choice: port `cfapiwrapper.cpp` onto `windows-sys` 0.101.0** as
`nc_platform::cfapi`. It gives a safe API: `register_sync_root`,
`connect(path, Arc<dyn CfCallbacks>)` returning a `Connection` that
disconnects on drop, `create_placeholders`, `convert_to_placeholder`,
`update_placeholder`, `dehydrate`, `set_pin_state`, `placeholder_info`,
`transfer_data`, `transfer_placeholders`, and `report_progress`. Every
`unsafe` block carries a `SAFETY` comment (the crate's lint rules). The
registry part uses `windows-registry` 0.101.0, already in the workspace
(`Cargo.toml:76`). Bumping `windows-sys` from 0.61.2 to 0.101.0 for the
whole workspace follows the "latest version" rule and is a small task of
its own.

`docs/crates-vs-port.md` gets a "VFS" table with these rows (V3).

---

## 8. Test strategy

### 8.1 Upstream tests to port

Counting as in test-parity.md (a `_data` function counts with its test):

| Upstream file | Functions | Runs on | Phase |
|---|---:|---|---|
| `test/testsyncvirtualfiles.cpp` (suffix, FakeFolder) | 33 | Linux, Windows, macOS CI (upstream: not Apple) | V1 |
| `test/testsyncmove.cpp` `testMovedWithError` rows `WithSuffix`, `WindowsCfApi` | 2 rows (`docs/test-parity.md:398`) | suffix: all; cfapi: Windows | V1 / V4 |
| `test/testsynccfapi.cpp` (real cfapi on an NTFS temp dir, provider `OC-TEST`, `syncenginetestutils.cpp:1313-1336`) | 35 | Windows CI (`windows-latest`). Upstream runs it on `windows-2022` through `ctest` (`UP/.github/workflows/windows-build-and-test.yml:130-142`), so GitHub runners have the minifilter. | V4 |
| `test/testcfapishellextensionsipc.cpp` | 4 | Linux (the server over a Unix socket); the DLL in the Windows VM | ported 2026-12-13 |
| `test/testsyncxattr.cpp` | 15 | — | n/a (xattr out) |
| `test/testsyncjournaldb.cpp` pin-state tests | — | already ported | — |

Infrastructure: FakeFolder `switch_to_vfs` (V0) and the readdir stat hook
in the fake disk. `testsynccfapi` needs the real Windows disk under
FakeFolder, which our harness already uses on Windows CI.

Rust-only additions: the 4096-byte alignment of transferred data, cancel
mid-transfer, the deadlock guard (a fetch from our own PID fails fast), the
registry key move and restore at takeover/handback (against a test registry
root), `check_supported` per OS, and the CLI parsing of the new
subcommands.

### 8.2 Linux bench (real server, `tools/itest`)

A new `tools/itest/run-vfs.sh` against the throw-away Nextcloud
(`127.0.0.1:18080`, compose project `ncrs-itest`):

1. `ncsync folder add --virtual-files`, then `ncsyncd`. Every remote file
   appears as `name.nextcloud` (1 byte, remote mtime), the journal has type 4
   rows, and nothing is downloaded (server access log: no GET).
2. `ncsync hydrate a.txt.nextcloud`: one GET, `a.txt` appears, the row
   becomes type 0, and the suffix file is gone.
3. `ncsync availability dir --online-only`: hydrated files under `dir`
   become suffix files. `--always-local` downloads them back.
4. A new remote file arrives as a placeholder; a local edit of a hydrated
   file is uploaded; a remote change of a dehydrated file only updates
   metadata (no GET).
5. `ncsync folder vfs F off`: all files are downloaded, and no type 4/5 row
   is left. `on` again: placeholders are kept as files (`Unspecified` root).
6. **ISO check against the official Linux client**: the official 34.0.5
   AppImage in the `tools/guitest` container with
   `showExperimentalOptions=true` creates a suffix folder. Round trip
   `ncsync takeover` → our sync (0 transfers) → `ncsync handback` → the
   official client's next sync shows `CSYNC_INSTRUCTION_NONE` everywhere.
   The `metadata` and `flags` tables must be identical before and after.

### 8.3 Windows VM bench

The setup from 2026-12-10: VM **`winvm-old`** (no GPU passthrough),
`docker network connect ncrs-itest-net winvm-old`, `nc` in the Windows
hosts file → `http://nc:18080`. The official client **35.0.5** is installed
with the account **`win`** and runs with `QT_QUICK_BACKEND=software`.
Programs start through `explorer.exe <exe>` (not `winui`, which hides them).

**Acceptance: takeover / handback round trip on an official wincfapi
folder.**

1. With the official client: a wincfapi folder containing dehydrated files,
   one file pinned "Always keep on this device", one hydrated-but-unpinned
   file, a subfolder never opened (journal type 7), and a file in a
   subfolder that was opened (on-demand populated). Record the journal
   (`metadata.type`, file ids), `attrib` / `CfGetPlaceholderInfo` of every
   entry, and the `SyncRootManager` keys.
2. Quit the official client. Run `ncsync takeover <path>`: accepted, and the
   message lists the sync-root change.
3. Start `nc-client`. First sync: **0 GET, 0 PUT, 0 hydration**. The journal
   rows are unchanged. Explorer shows the same states and a single
   navigation-pane entry.
4. Open a dehydrated file in Notepad: it hydrates through our process (the
   row becomes type 0). Explorer "Free up space" dehydrates it (type 4).
   "Always keep on this device" on a folder downloads it. Open the type-7
   folder: it populates (new rows 4/7, the folder becomes 2). A new remote
   file appears as a placeholder without a GET. Cancel a large hydration
   (close the program): the placeholder is restored.
5. Quit `nc-client` and open a dehydrated file: Windows says the provider is
   not running, and nothing changes.
6. `ncsync handback`. Start the official client: its first sync shows
   `CSYNC_INSTRUCTION_NONE` everywhere, with no `UPDATE_METADATA` and no
   hydration. It hydrates on open, and its pins are kept. The registry has
   its keys back and none of ours.
7. Repeat steps 2 to 6 with `ncsyncd` (user logon process) instead of
   `nc-client`, and with a GUI attached to that `ncsyncd`.

---

## 9. Phased implementation plan

Each phase ends with something testable on its own.

### V0. The `Vfs` interface in the engine (all OS, no behaviour change)

- `nc_sync::vfs`: the `Vfs` trait (port of `vfs.h:104-325`),
  `VfsSetupParams`, `ConvertToPlaceholderResult`, `UpdateMetadataType`,
  `AvailabilityResult`, the db-backed helpers (`vfs.cpp:88-131`), `VfsOff`,
  `VfsMode` (move it from `nc-daemon` or re-export it), and
  `best_available_vfs_mode()` per OS.
- `SyncOptions::vfs` (default `VfsOff`). Pass the VFS to local discovery.
  Add the `stat_type_virtual_file` hook to the Unix and Windows readdir.
  The Windows readdir moves to `FindFirstFileExW` (`nc-platform`) to get
  the reparse tag and the attributes in one call, like upstream.
- Restore every VFS branch listed in §3 "Stubbed" in discovery, engine and
  propagator, faithful to the lines cited in §2.4. With `VfsOff` they reduce
  to today's code.
- FakeFolder `switch_to_vfs`.

**Acceptance:** the 384 ported tests stay green on the three CI OSes;
`tools/bench` (side by side with `nextcloudcmd` 34.0.5) still shows 0
differences on its 19 scenarios; `tools/itest/run.sh` and `run-daemon.sh`
stay green.

**Done (2026-12-11):** commits 4f33c25, 1881045, ae53c36, ec2e85a, 2d0ceff,
9488363 (and 7ebdc32 for the itest stack).

- `nc_sync::vfs`: the trait (with `fmt::Debug`), `VfsMode` (moved from
  `nc-daemon`, which re-exports it), the result and setup types, the
  db-backed pin and availability helpers, `VfsOff` (its params in a
  `RefCell`), `create_vfs_from_plugin` and `best_available_vfs_mode()`
  (always `Off` until V1). `SyncOptions::vfs: Rc<dyn Vfs>`.
- Discovery: `csync_vio_local_readdir` and the local directory job take
  `Option<&dyn Vfs>` and call `stat_type_virtual_file`; `_pinState` /
  `computePinState`, `setupDbPinStateActions`, the suffix helpers and every
  VFS branch of `processFile*`, `postProcessServerNew`,
  `postProcessLocalNew`, the folder size limit and external storage check.
- Propagator: `staticUpdateMetadata` (journal and then
  `convertToPlaceholder`) with the `Locked` branch in every caller, the
  download placeholder, dehydration and pin branches, upload pin resets,
  rename pin carry-over, the suffix in remote moves and deletes,
  `PropagateVfsUpdateMetadataJob`.
- Engine: the UPDATE_METADATA placeholder and virtual-file branches
  (`syncengine.cpp:355-420`), the poll cleanup through
  `staticUpdateMetadata`, the empty-suffix check, `shouldRestartSync`,
  `wipe_virtual_files` / `switch_to_virtual_files`.
- `FakeFolder::switch_to_vfs` (the constructor starts its `VfsOff` that
  way, and drop stops it).
- One behaviour difference with VFS off: `createCaseClashConflict` on a
  `VirtualFileDownload` item now uses `file + suffix` as upstream does,
  where it used to take an empty name. The suffix is empty with `VfsOff`.

Checks: `cargo test --workspace` gives 643 passed and 1 ignored (640
before, plus the 3 `vfs` unit tests); clippy is clean. `tools/itest/run.sh`
and `run-daemon.sh` are green. `run-daemon.sh` needed `REDIS_URL` for
notify_push with the 2026-12-10 server image. `tools/bench` matched
nextcloudcmd 34.0.5 on its first 16 scenarios, then hit a 40 min timeout
because the server was slow. The only difference left was the `sub`
folder's `quotaBytesUsed`, and which side had the newer value flipped
between runs: the server's folder size is updated late. In the first run
the oracle itself also failed its initial sync once.

**Deferred:** the Windows readdir still passes the directory path to
`stat_type_virtual_file`; the move to `FindFirstFileExW` comes in V3, with
`checkAvailability`. The trash for cfapi dehydration, the bulk download job
and the hydration signals come in V1/V4. The edit to
`filesystem/windows.rs` has not been compiled: there is no Windows cross
build on the host.

### V1. Suffix VFS (all OS)

- `VfsSuffix` (port of `vfs_suffix.cpp`).
- `nc-daemon` `Folder`: `start_vfs`, `set_virtual_files_enabled`,
  `set_root_pin_state`, `switch_to_virtual_files`, `wipe_virtual_files`,
  `implicitly_hydrate_file`, `correct_placeholder_files`, the full
  `slotWatchedPathChanged` pin logic, and the hydration signals as
  `UiEvent`s. `FolderMan` migrations (`folderman.cpp:369-398`).
- `check_supported`: accept `suffix`. `ncsyncd` startup and `takeover`
  accept suffix folders.
- Port `testsyncvirtualfiles.cpp` (33) and the `WithSuffix` row of
  `testMovedWithError`. Update `docs/test-parity.md`.

**Acceptance:** all ported VFS tests pass on Linux, Windows and macOS CI.
A suffix folder created by the official client loads in `ncsyncd`, and its
first sync is a no-op (FakeFolder test with a recorded official journal).

**Done (2026-12-12):** commits 2542078, ac37f80, 0a0fec9, 7abfa5d, d816965,
e9ada33, 8a586d7 (and this note).

- `nc_sync::vfs::VfsSuffix` (`vfs_suffix.cpp`), returned by
  `create_vfs_from_plugin(WithSuffix)`; `best_available_vfs_mode()` is now
  `WithSuffix` on every OS (cfapi comes with V4).
- `nc-daemon` `Folder`: `start_vfs`, `set_virtual_files_enabled`,
  `set_root_pin_state`, `switch_to_virtual_files`,
  `implicitly_hydrate_file`, `correct_placeholder_files` (before each
  sync), the pin rules of `slotWatchedPathChanged`,
  `updatePlaceholderMarkInSync` on lock changes, stop/unregister on wipe
  and drop; `initializeSyncOptions` passes the folder's vfs. `FolderMan`
  saves vfs folders in `FoldersWithPlaceholders`, migrates
  `usePlaceholders` (version 1) to an `OnlineOnly` root, and switches vfs
  on/off like `AccountSettings` (after the running sync, without the
  dialogs). `check_supported`, startup and `takeover` accept suffix.
- D8: `ConfigFile::show_experimental_options()` and
  `show_virtual_files_option()` (`Theme::showVirtualFilesOption`) are
  ready for the V2 GUI entries; the CLI will not be gated.
- Tests: `testsyncvirtualfiles.cpp` 32/33 (initTestCase n/a), the
  `WithSuffix` row of `testMovedWithError`, two `VfsSuffix` unit tests, a
  rust_only daemon test (suffix folder → placeholders → vfs off →
  hydrated), takeover of a suffix folder. `cargo test --workspace`: 679
  passed, 1 ignored (643 before). Clippy is clean on Linux and, cross-built
  in Docker (mingw-w64), on `x86_64-pc-windows-gnu` (which also compiles
  V0's `filesystem/windows.rs` edit). `tools/itest/run.sh` and
  `run-daemon.sh` are green.

**Deferred:** the hydration signals and their `UiEvent`s (only cfapi
emits them, V4); the suffix → cfapi upgrade of `usePlaceholders` folders
(`folder.cpp:140-158`: the folder is only saved, V4/V5);
`isSwitchToVfsNeeded` (a branding flag, always false here); the
recorded-official-journal no-op acceptance, which needs a suffix folder
from the official client (V2, §8.2 step 6); `--isvfsenabled 1` and every
user action (V2).

### V2. User actions, CLI and GUI (suffix end to end)

- Control requests `SetPinState`, `Availability`, `Hydrate`,
  `SetVirtualFiles`, and `AddFolder { virtual_files }`. Events for
  hydration start, finish and failure.
- `ncsync`: `availability`, `hydrate [--open]`, `folder vfs on|off`,
  `folder add --virtual-files`; `--isvfsenabled 1` provisioning. Offline
  fallbacks as in §6.
- GUI: the folder menu "Availability" and "Enable/Disable virtual file
  support" with upstream's texts and confirmation; availability on
  subfolders in the folder tree; the folder wizard checkbox (behind
  `showExperimentalOptions` off Windows); the availability tooltip.
- `nc-client FILE.nextcloud` (forwarded to the running instance), the
  shared-mime-info XML and the `.desktop` `MimeType`.
- `tools/itest/run-vfs.sh` (§8.2, steps 1–5).

**Acceptance:** `run-vfs.sh` green. The official-client round trip of §8.2
step 6 shows identical `metadata`/`flags` tables and `NONE` everywhere.
`egui_kittest` tests for the new menu entries and dialogs.

**Done (2026-12-12):** see `git log 788dbbc..` (this note is the last
commit of the series).

- Control requests `set-virtual-files`, `set-pin-state`, `availability`,
  `hydrate`, and `add-folder` with `virtual_files`. Paths are absolute local
  paths, resolved like `SocketApi`'s `FileData::get`
  (`socketapi.cpp:1329-1350`); pin changes follow
  `MAKE_AVAILABLE_LOCALLY` / `MAKE_ONLINE_ONLY` (`:1017-1060`), the
  hydration follows `Application::openVirtualFile` (`application.cpp:1375-1395`).
  `FolderSnapshot` carries `virtual_files`, `vfs_switch_pending` and the
  root `availability`; the engine settings carry `showExperimentalOptions`,
  `showVirtualFilesOption` and `bestAvailableVfsMode` for the GUI.
- `ncsync folder add --virtual-files` (the root pin `OnlineOnly` goes
  straight into the new journal, so it works with and without a daemon),
  `ncsync folder vfs F on|off` (needs the running engine),
  `ncsync availability PATH... [--always-local|--online-only] [--json]`,
  `ncsync hydrate FILE... [--wait|--open]`. Without a daemon, availability
  and pin changes write the journal and `hydrate` marks the record
  `VirtualFileDownload` (§6). `--isvfsenabled 1` writes `isVfsEnabled` and
  creates a suffix folder with an `OnlineOnly` root
  (`accountsetupfromcommandlinejob.cpp:280-298`).
- GUI, behind `showVirtualFilesOption` (so `showExperimentalOptions` off
  Windows, D8): the folder menu "Availability" and "Enable/Disable virtual
  file support" (`accountsettings.cpp:815-845`, slots `:1099-1260`, with
  `askExperimentalVirtualFilesFeature`, `guiutility.cpp:87-146`); "Choose
  what to sync" is hidden on virtual files folders; the availability
  tooltip on the folder name; a "Subfolders" tree with the "Availability"
  menu on each subfolder; the folder wizard checkbox (`folderwizard.cpp:589-684`).
  Upstream texts and their French translations.
- `nc-client FILE.nextcloud`: a second launch hands the file to the running
  instance's engine (hydrate, wait for the sync, open with the default
  application) without raising the window; a first launch does the same
  with its own engine. `contrib/linux/io.github.le_syl21.nc_client.xml`
  (`application/vnd.nc-client`, `*.nextcloud`, D11), `MimeType=` and
  `Exec=nc-client %F` in the `.desktop` file, packaged in
  `share/mime/packages`.
- `tools/itest/run-vfs.sh`: §8.2 steps 1-5, and step 6 with the official
  engine. The official GUI is not needed: `tools/itest/build-vfs-oracle.sh`
  builds the official suffix plugin and `nextcloudcmd-vfs`, nextcloudcmd
  34.0.5 plus the 25 lines of `Folder::startVfs` that hand its engine the
  plugin and set pins (`tools/itest/nextcloudcmd-vfs.patch`). It creates a
  suffix folder (67 placeholders, one hydrated `AlwaysLocal` directory),
  `ncsync takeover`, `ncsyncd`'s first sync transfers nothing, `ncsync
  handback`, and the official engine's next sync is
  `CSYNC_INSTRUCTION_NONE` on every item; the `metadata` and `flags` tables
  are identical at each step. This is the deferred V1 acceptance.
- Tests: `rust_only_daemon_virtual_files_control_requests`,
  `rust_only_provisioning_virtual_files_folder` (replaces the refusal
  test), and the virtual files part of the `egui_kittest` window test.
  `cargo test --workspace`: 680 passed, 1 ignored (679 before). Clippy is
  clean on Linux and on `x86_64-pc-windows-gnu` (Docker, mingw-w64).
  `tools/itest/run.sh`, `run-daemon.sh` and `run-vfs.sh` are green.
  "Consistency check failed" did not show up again (`run-vfs.sh` fails if
  it does).

**Divergence:** upstream's folder wizard only honours its checkbox for
cfapi (`folderwizard.cpp:644`, `useVirtualFiles = mode == WindowsCfApi &&
checked`), so with suffix the checkbox does nothing there. Ours creates a
suffix folder when it is checked; the experimental question is asked first.

**Deferred:** the hydration start/finish/failure events (only cfapi emits
them, V4); the GUI's `.nextcloud` launch has not been run from a real
file manager (its `hydrate_and_wait` is the one `ncsync hydrate --wait`
runs in `run-vfs.sh`);
the subfolder tree shows remote folders, without upstream's per-subfolder
availability text.

**V3 needs first:** the `windows-sys` 0.101 bump (D13) with
`Win32_Storage_CloudFilters`, and the Windows VM checks of §11 (standard
user registration, the 4096-byte `FETCH_DATA` alignment) before any
`VfsCfApi` code.

### V3. cfapi platform layer (`nc-platform`, Windows)

- Bump `windows-sys` to 0.101.0 in the workspace and add
  `Win32_Storage_CloudFilters` (+ the registry and security features
  needed for the SID).
- `nc_platform::cfapi`: port `cfapiwrapper.cpp` (§4.1–4.3) without the Qt
  parts. The callbacks are a trait object called on the OS threads. The
  user SID comes from `retrieveWindowsSid` (`cfapiwrapper.cpp:729-773`).
  Add `check_availability` (NTFS, not a drive root, not a network drive).
- Windows-only tests in CI: register a temp sync root, create, convert,
  update and dehydrate placeholders, pin round trips, and in-sync state;
  connect with a test callback and read a dehydrated file from a child
  process to see `FETCH_DATA` with the 4096-byte alignment; the
  `FETCH_PLACEHOLDERS` round trip.
- Add the "VFS" rows to `docs/crates-vs-port.md`.

**Acceptance:** the Windows CI job runs these tests green. `cargo clippy -D
warnings` is clean on all targets. Every `unsafe` block is documented.

**Done (2026-12-12):** commit 64b5b14. `nc_platform::cfapi` on windows-sys
0.101.0 and windows-registry 0.101.0; the Windows readdir now lists with
`FindFirstFile` (`csync_vio_local_win.cpp`), so `statTypeVirtualFile` gets
the find data. Seven `rust_only` tests run against the real API: run in the
Windows VM (Windows 11 25H2, build 26200), not yet on a GitHub runner
(no push CI). Findings:
- Our executables start in `PHCM_DISGUISE_PLACEHOLDERS`: a dehydrated
  placeholder then shows neither `FILE_ATTRIBUTE_SPARSE_FILE` nor the cloud
  reparse tag, and `isSparseFile` / `statTypeVirtualFile` would never see a
  virtual file. `cfapi::expose_placeholders` sets
  `PHCM_EXPOSE_PLACEHOLDERS` for the process (upstream does not call it).
- Listing a sync root that is populated on demand fails with
  `ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING` (362) while no provider is
  connected.
- A pin state set to `CF_PIN_STATE_INHERIT` reads back as
  `CF_PIN_STATE_UNSPECIFIED`.
- §11 risk 1: the `SyncRootManager` ACL gives `BUILTIN\Users` SetValue and
  CreateSubKey, and CREATOR OWNER full control of the subkeys, so a
  standard user can write its own sync root keys. Only checked on the ACL
  so far: the VM user is an administrator.

### V4. `VfsCfApi`, hydration, folders on demand (Windows)

- `VfsCfApi` (port of `vfs_cfapi.cpp`), the hydration job over channels
  (§4.4, D4), `finalizeNewPlaceholders`, `listRemoteFolder` on the nc-dav
  PROPFIND, `BulkPropagatorDownloadJob` (batched placeholder creation),
  `shouldRestartSync`, move-to-trash for cfapi, and client status
  reporting of hydration failures.
- Port `testsynccfapi.cpp` (35) and the `WindowsCfApi` row of
  `testMovedWithError`.

**Acceptance:** the 35 + 1 tests pass on `windows-latest`. A manual check
in the VM with our own fresh folder: browse, hydrate, free up space, pin,
and populate a type-7 folder.

**Done (2026-12-12):** commits 3c610ea, 9060945 (a Windows-only discovery
fix the VM run found), 79e37bf (the rest of `testsynccfapi`) and 413ffd1
(registration values, found by the manual check). `VfsCfApi`, the
hydration job (GET on a process-wide thread with its own event loop, data
streamed to the callback), `listRemoteFolder` / `finalizeNewPlaceholders`,
`BulkPropagatorDownloadJob`, move-to-trash for cfapi, the hydration
signals to the folder, `Vfs::checkAvailability`, and the cfapi row of
`testMovedWithError`.

Tests: `testsynccfapi` 33 of 35 upstream functions (the other 2 are n/a:
`initTestCase` and a test upstream skips with `QSKIP`) plus
`rust_only_hydration_on_open`, 34/34 in the VM and on `windows-latest`
(workflow_dispatch run 49019518628). The same binaries pass when run as a
local standard user (medium integrity, not an administrator) in the VM:
registration writes the HKLM `SyncRootManager` keys without elevation.

Manual check in the VM (Windows 11, our `ncsyncd` with a fresh wincfapi
folder against the `tools/itest` server; screenshots kept outside the
repository):
- browse: the root lists placeholders with their remote sizes, the Status
  column shows "Available when online";
- folder on demand: opening a type-7 folder populates it (FETCH_PLACEHOLDERS);
- hydrate on open: Notepad opens a placeholder and shows the server's
  content, the file turns "Available on this device";
- "Free up space" on a file and on a folder dehydrates it (O + U
  attributes, cloud icon back);
- "Always keep on this device" on a populated folder hydrates its files
  within seconds (watcher → spurious-notification check → download).

Found by the manual check:
- an empty `NamespaceCLSID` hides the sync root from the shell (no Status
  column, no context menu entries). `start_vfs` now passes the null QUuid
  like upstream for a folder without a navigation pane entry, and
  `sidebarDisplayName()` as the display name (413ffd1);
- pinning a folder that was never opened (not yet populated): the shell
  populates it and sets the pins, but the watcher only sees a "modified"
  event on the folder, which upstream also skips, and the new placeholders
  produce no event. Their download waits for the next full local discovery
  (hourly, or the daemon's start), which hydrated them. Same logic as
  upstream; to compare with the official client in V5.

Left as known divergences:
- (end-to-end encrypted files were not hydrated until the "E2EE + VFS"
  item below was done on 2026-12-14);
- `nextcloudcmd --isvfsenabled` writes the root pin state to the journal;
  with cfapi upstream sets it on the folder through `Folder::setRootPinState`
  (file system). To align in V5 with the Windows integration;
- the hydration failure dialog (`VfsDownloadErrorDialog`) is a sync error
  event for the UI.

### V5. Windows integration, takeover and handback

- `Folder::start_vfs` on Windows: provider name and version, display name
  (`sidebarDisplayName`) and the null navigation pane CLSID are done (V4,
  413ffd1); left: the suffix → cfapi upgrade, and the `navigationPaneClsid` fix in
  `folder_definition.rs:236-238`.
- Takeover/handback of wincfapi folders with the sync-root handling of
  §4.6 (D5, D6). `check_supported` accepts `wincfapi` on Windows only.
- GUI on Windows: virtual files checked by default in the folder wizard
  (like upstream), and autostart on when a VFS folder exists.
- Before the acceptance: diff `src/libsync/vfs/`, `discovery.cpp` and
  `syncjournaldb.cpp` between v34.0.5 and **v35.0.5**, the official version
  in the VM. Port what changes on-disk behaviour, and record the diff in
  this file.
- The VM acceptance of §8.3 (steps 1–7).

**Acceptance:** §8.3 passes in full. Then update README, CHANGELOG,
gui-plan (remove the VFS N/A rows), and test-parity totals. Release as the
next beta (with Sylvain's go).

**Done (2026-12-12):**
- Registration under our own provider name `nc-client` (D5 verified in the
  VM: re-registering a root under another provider keeps the placeholders,
  their identity and pins), `sidebarDisplayName`, and the official folder's
  navigation CLSID when there is one (decoded from its `@Variant(QUuid)`),
  else the null UUID (db8439e, 1b2c60c, 88ae67e).
- Takeover moves the official `SyncRootManager` key into
  `[ncsyncdTakeover]` (hex-encoded values) and removes it; handback removes
  ours and writes the official key back byte for byte (0f88301).
- Suffix → cfapi upgrade at start (`wipeVirtualFiles` with the suffix
  plugin, then `wincfapi`), the journal root pin applied with
  `setRootPinState` once (1b2c60c, fixed in 88ae67e: only a real row).
- GUI: a drive root disables virtual files (upstream text), adding a VFS
  folder turns autostart on (ebbbc4d).
- v34.0.5 → v35.0.5 diff: see the note below.

**§8.3 acceptance in `winvm-old` (official 35.0.5, account `win`, folder
`C:\Users\pm\NcAccept` → `/Accept`):**
1. Official wincfapi folder: dehydrated, pinned, hydrated, large (40 MB)
   files, an opened subfolder, a never-opened one (type 7, `Never2`).
2. `ncsync takeover`: accepted; the official key moves to the backup.
3. `nc-client`: first sync with 0 GET/PUT on files (one PROPFIND), journal
   and `attrib` identical, our key registered with the official CLSID.
4. Open → hydrated by us; `attrib +U` → dehydrated; `+P` → downloaded;
   the type-7 folder populates on listing; a new remote file arrives as a
   placeholder. Pins and states survive a restart of `nc-client` and of
   `ncsyncd` (after 88ae67e; before, the root files lost their pins).
5. `nc-client` stopped: opening a placeholder fails with "The cloud file
   provider exited unexpectedly."
6. `ncsync handback`: the official key is back, identical; the official
   client's first sync propagates nothing (0 transfers), journal and
   `attrib` identical, and it keeps the pins across its own restart.
7. Same round trip with `ncsyncd` alone: identical results.

Not verified: cancelling a hydration. Windows sent no
`CANCEL_FETCH_DATA` when the reading process was killed (throttled server,
reader killed at 4 s of 20 s); the download finished and the file stayed
hydrated. The callback table is upstream's, so the official client behaves
the same; the cancel path is only covered by the ported tests.

### V5 note: v34.0.5 → v35.0.5 (2026-12-12)

Diffed (statements compared without the clang-format reflow that makes
most of the raw diff): `src/libsync/vfs/`, `src/common/vfs.{h,cpp}`,
`pinstate.h`, `csync.h`, `discovery.cpp`, `syncjournaldb.cpp`,
`folder.cpp`, `folderman.cpp`, `syncengine.cpp`, `owncloudpropagator.cpp`,
`propagatedownload.cpp`.

What changes on disk or in a shared journal:
- cfapi `statTypeVirtualFile`: a directory with the cloud tag is
  `ItemTypeVirtualDirectory` only when `CfGetPlaceholderStateFromAttributeTag`
  says `PARTIALLY_ON_DISK`, else `ItemTypeDirectory` (v34: always virtual).
- cfapi `updatePlaceholderState`: `CF_UPDATE_FLAG_ENABLE_ON_DEMAND_POPULATION`
  only for `ItemTypeVirtualDirectory` items (v34: every directory).
- `discovery.cpp` `processFileAnalyzeRemoteInfo`: a remote change keeps
  the virtual type of the local entry, else of the journal row (v34:
  file/directory from the server only).
- New `ItemTypeSkipError = 8` for local entries that cannot be stat'ed;
  such items are ignored, so the value never reaches the journal.
- `syncjournaldb.cpp`: drops a `metadata_unique_inode` index (never created
  by v34 or by this port); `hasFileIds` matches notify_push file ids with
  the instance id.

Not about VFS: symlink hardening (no download, rename or folder metadata
through a symlinked path), the macOS sandbox bookmark, the new `openvfs`
plugin (`Vfs::hydrateFile`, `PluginFactory::prepare`, `socketPath`).

Decision: this port stays on v34.0.5. The two cfapi changes only change
how directories are classified; both versions read and write the same
journal types (2/7), and v35's tests relax the same areas
(`QEXPECT_FAIL`/`QSKIP` "folders on-demand breaks existing tests"), so
porting them means porting v35's tests too. The acceptance round trip
with the official 35.0.5 checks that a journal written by one is read by
the other without any transfer. The symlink hardening is ported on its own
(2026-12-13, all modes): `FileSystem::pathContainsSymlink`, the propagator
guards (local remove/mkdir/rename, upload, download, bulk placeholder
creation, folder metadata), the three discovery changes, the folder watcher
and v35's tests (testfilesystem, testlocaldiscovery, testsynccfapi).

### cfapi shell extensions (2026-12-13)

`UP/src/libsync/vfs/cfapi/shellext/` and `UP/src/gui/shellextensionsserver.cpp`
(v35.0.5):

- `crates/nc-shellext` builds `nc_shellext.dll` (`windows` 0.62 with
  `#[implement]`; the second crate allowed `unsafe`, every block
  documented): the class factory, `DllGetClassObject`/`DllCanUnloadNow`,
  the custom state provider (`IStorageProviderItemPropertySource`: the
  locked and shared states, their icons from the DLL's own resources, the
  Material icons of upstream's theme) and the thumbnail provider
  (`IInitializeWithItem` + `IThumbnailProvider`, the image decoded with
  GDI+). Its `protocol` module is upstream's JSON (version "2.0") and is
  shared with the engine's server. Our own CLSIDs and AppID: the official
  client's classes stay its own.
- The pipe is `\\.\pipe\nc-client-<user SID>:VfsShellExtensionsServer`:
  upstream's name plus the user's SID, which the DLL reads from its token
  (in the `dllhost.exe` surrogate, `USERNAME` can be the machine account).
- `nc_daemon::shellext`: the server (in `nc-client` with its own engine
  and in `ncsyncd`), requests `ShellCustomStates` and `ShellThumbnail` on
  the event queue (the control endpoint takes them too). Custom states
  come from the journal; a share state older than 2 minutes is refreshed
  by a listing of the file's directory first (one at a time per
  directory). Thumbnails are the server's `index.php/core/preview`.
  Upstream maps the listing's server paths straight to journal paths,
  which only holds for folders synced from the server's root; ours strips
  the folder's remote path.
- `VfsCfApi::start` registers the classes per user (`registerShellExtension`:
  `HKCU\Software\Classes\CLSID`, `AppID` with `DllSurrogate`) when the DLL
  is next to the executable and writes `CustomStateHandler` /
  `ThumbnailProvider` in the sync root key; the last folder unregistered
  removes the classes. The installer ships the DLL (renamed aside when the
  surrogate holds it) and signs it with the executables.
- Tests: `nc-shellext` protocol tests; `testcfapishellextensionsipc.rs`
  (Linux): thumbnails (#1 every image, #2 no record, #3 no size) and
  custom states (fresh from the journal without any PROPFIND, no record,
  then old share states refreshed by one listing per directory) through
  the server's socket against the FakeFolder server;
  `rust_only_com.rs` in the Windows VM: the DLL registered per user, a
  fake engine on the pipe, both classes created in process and in the
  `dllhost.exe` surrogate (`CLSCTX_LOCAL_SERVER`, Explorer's way): states
  with their `<dll>,0` / `<dll>,1` icons, a 2×1 ARGB thumbnail, nothing
  for the journal file or a file without a preview;
  `rust_only_shell_extension_registration` (registry).
- Not verified: Explorer itself showing the states and thumbnails (the VM
  has no interactive desktop session), and the release build of the DLL
  (MSVC, signed) until the next tag.

### Socket API for the Linux file managers (2026-12-13)

Upstream's `SocketApi` (`src/gui/socketapi/socketapi.cpp`) for the
extensions of `shell_integration/nautilus` and `shell_integration/dolphin`.

- Server: `nc-daemon/src/socket_api.rs`, at
  `$XDG_RUNTIME_DIR/nc-client/socket`, started by `nc-client` and
  `ncsyncd` (not on Windows, where the cfapi shell extensions have their
  pipe, nor on macOS). Each connection is a task; each command runs on the
  engine as `Request::SocketApi` and answers the lines to send.
- Commands: `VERSION` (socket API 1.1), `RETRIEVE_FILE_STATUS` and
  `RETRIEVE_FOLDER_STATUS` (the folder's status tracker, else the journal:
  `OK`, `OK+SWM`), `GET_STRINGS`, `SHARE_MENU_TITLE`, `GET_MENU_ITEMS`
  (activity, open in browser, share options, copy internal link, the
  availability entries of a virtual files folder), `OPEN_PRIVATE_LINK`
  (the browser, from the engine), `SHARE`, `ACTIVITY`,
  `COPY_PRIVATE_LINK`, `EMAIL_PRIVATE_LINK` (a `UiEvent::ShellAction` for
  the window: the file's details, the clipboard, a `mailto:`),
  `MAKE_AVAILABLE_LOCALLY`, `MAKE_ONLINE_ONLY`. Others answer `ERROR:` as
  upstream does for an unknown command.
- Pushes: `REGISTER_PATH` for each folder that can sync on connection and
  when a folder appears, `UNREGISTER_PATH` when it goes, `STATUS` of a
  completed item to the connections that asked about its directory
  (`sendMessageIfDirectoryMonitored`), `STATUS` of the root and
  `UPDATE_VIEW` when a folder's state changes (`slotUpdateFolderView`).
- The private link comes from the journal's numeric file id
  (`Account::internalLinkUrl`), without upstream's PROPFIND.
- Extensions: `contrib/linux/file-manager/syncstate.py` is upstream's
  Nautilus extension with `appname = 'nc-client'` (the socket's directory
  and the emblems' prefix) and the class names changed; its `install.sh`
  installs it for Nautilus, Nemo and Caja (the last two renamed as
  upstream's scripts do) with upstream's emblems, per user or under a
  prefix. `contrib/linux/dolphin` is upstream's Dolphin plugin, unchanged
  but for a CMake prologue and a `config.h.in` that give it the names; it
  builds against KDE Frameworks 6 (or 5). The Linux archive carries the
  file manager directory; the AppImage cannot install either.
- Since 2026-12-14, the menu entries of v35.0.5 that were missing: lock
  owner and expiry, `LOCK_FILE`/`UNLOCK_FILE` (the folder's
  `set_lock_file_state`, then a discovery of the file), `LEAVESHARE` (a
  `DELETE` of the received share, then a sync; refused in an encrypted
  folder), `ENCRYPT` (an empty top-level folder, with the E2EE
  capability), `FILE_ACTIONS` (the `client_integration` capability:
  the window lists the server's actions for the file's MIME type and runs
  one as an OCS request, port of `FileActionsWindow.qml` and
  `fileactionsmodel.cpp`), and for conflicts and files the server will
  not take `RESOLVE_CONFLICT`, `MOVE_ITEM` and `DELETE_ITEM`. Texts are
  title case, sentence case on Windows, as v35.0.5's `contextMenu*Text`.
  Two deliberate differences: `MOVE_ITEM` really moves the file (upstream
  builds a solver it never runs), and `LEAVESHARE` deletes the server
  path of the file (upstream uses the DAV path plus the folder-relative
  path, wrong for a folder synced below the root).
- Windows: the socket API listens on `\\.\pipe\nc-client-<USERNAME>`
  and `nc_shellext.dll` carries a port of upstream's `NCContextMenu`
  (`IShellExtInit` + `IContextMenu`, CLSID
  `{9365518D-67FF-43BB-A8FF-16CCC1DB6FB2}`, registered for
  `AllFileSystemObjects` by the installer or `regsvr32`): the Explorer
  right-click menu gets the client's submenu, Share included. Before it
  there was no context menu handler at all, which is why Explorer showed
  no "Share" entry.
- Not ported: labels, the `ASYNC_`/`V2/` and test commands, the macOS
  FinderSync channel.
- Verified on Windows (2026-12-14, Windows 11 VM against the itest
  server): `nc-client` listens on `\\.\pipe\nc-client-pm` and answers
  `GET_MENU_ITEMS` in sentence case; Explorer's "Show more options" menu has
  the `nc-client` submenu (Activity, Open in browser, Lock file, Share
  options, Copy internal link, File actions disabled), and "Share options"
  opens the client's share dialog. Two fixes came out of it: the client
  that only sends a command (`SendRequest`) may be gone before the
  registered paths are written, and its command is still read; paths
  sent on Windows use backslashes (`QDir::toNativeSeparators`).
- Known limit: the installer registers the handler for the user (HKCU).
  With UAC disabled Explorer runs elevated and ignores per-user COM
  classes, so the menu needs the keys under HKLM there (upstream's MSI
  writes HKCR for the machine). Explorer also caches a failed handler
  under `Shell Extensions\Cached` until that value is removed.
- Verified: `rust_only_socket_api.rs`: the protocol as the extension
  speaks it (registered path, version, strings, statuses with and without
  the trailing slash, menus of one file and of files of two folders, the
  window's action with the internal link, the push to a watched
  directory only, unknown command, unregistration), and
  `syncstate.py` itself driven with a stand-in for GObject and Nautilus
  (`tests/data/fake_nautilus.py`): emblems `nc-client_ok` and
  `nc-client_a_shared`, the four menu entries, "Share Options" reaching
  the window. The extension also loads under the real Nautilus 4 bindings
  (Debian 13 container, `python3-nautilus`), and the Dolphin plugin
  builds there against KDE Frameworks 6. The nc-gui kittest opens the
  file's details on a `ShellAction`.
- Not verified: a running Nautilus, Nemo, Caja or Dolphin showing the
  emblems and the menu (no file manager on this machine).

### E2EE + VFS (done 2026-12-14)

What upstream does (v34.0.5), read before porting. There is no special
case that keeps encrypted files out of virtual files: they are
placeholders like any other file, and the hydration decrypts.

- Discovery (`discovery.cpp`): a new remote encrypted file becomes a
  virtual file (`postProcessServerNew`, `:715-732`) whose size is the
  server size minus the 16-byte GCM tag, so the placeholder has the
  plaintext size and an explicit hydration does not see "file has changed
  during sync"; an existing E2EE placeholder whose journal size still has
  the tag is migrated (`:832-836`, `:885-892`), and an encrypted folder
  whose sizes add up to the server's is queried again for that
  (`:894-918`). Encrypted folders never become virtual folders on cfapi
  (`:688-696`), and `cfapiwrapper.cpp:438` never sets
  `ENABLE_ON_DEMAND_POPULATION` on them: they are listed by the sync, not
  on demand. Moves of online-only encrypted items on cfapi are a remove
  plus a new placeholder (`:1610-1640`). All of this was ported with the
  E2EE read path (E4) and is unchanged.
- Propagation: `PropagateDownloadFile::start` fetches the parent's
  metadata before `startAfterIsEncryptedIsChecked` creates or dehydrates
  the placeholder; an explicit hydration (`VirtualFileDownload`, suffix
  mode or a pin change) is the normal encrypted download, GET of the
  mangled path then `decryptFile`. Encrypted items are kept out of the
  cfapi bulk download (`owncloudpropagator.cpp:697-698`). Already ported.
- cfapi implicit hydration (`vfs_cfapi.cpp:493-495`,
  `hydrationjob.cpp:233-240,289-320,364-384`): the job knows the record is
  encrypted and its mangled name; it looks up the top-level encrypted
  folder record, fetches the containing folder's metadata
  (`EncryptedFolderMetadataHandler`, `NonEmptyMetadata`), finds the file
  by its mangled name and runs `GETEncryptedFileJob` on the mangled path,
  which decrypts the body as it streams to the placeholder
  (`propagatedownload.cpp:392-441`). `finalize` stores the size on disk,
  the plaintext size.
- GUI: "Encrypt" on a folder of a cfapi virtual files folder first shows
  `showEnableE2eeWithVirtualFilesWarningDialog`
  (`accountsettings.cpp:94-115,584-587`), which advises making the
  encrypted folder "Always available locally".

Done: our cfapi hydration takes the same path
(`crates/nc-sync/src/vfs/cfapi.rs` `handle_new_connection_for_encrypted_file`,
`EncryptedFileDevice` in `propagator/download.rs` for
`GETEncryptedFileJob::writeToDevice`, with a `set_content_length` hook on
`GetFileDevice` for its `_contentLength`); the refusal is gone. The Encrypt
dialog shows the warning for a cfapi folder (`FolderSnapshot` now carries
the folder's `virtual_files_mode`). Its text says what to do rather than
upstream's "it is not possible to implicitly download" sentence, which
the hydration job above contradicts. One deviation: when the metadata
has no entry for the file, upstream starts nothing and the request waits
for Windows' timeout; ours fails the hydration at once.

A second deviation, found on the real Windows run: a folder opened in
Explorer before the first sync is listed on demand
(`Account::listRemoteFolder`, `account.cpp:1233-1316`), and upstream lists
encrypted items there like any other, so the encrypted folder's children
appear under their mangled names with the encrypted size; the sync then
renames them, but a hydration before the size migration writes the
plaintext into a placeholder 16 bytes too long. Our `list_remote_folder`
skips end-to-end encrypted items and leaves them to the sync engine.

Windows key storage: `ncsync e2ee setup` failed on Windows because the
`keyring` crate stores a password as UTF-16 and the PEM private key goes
over the Credential Manager's 2560-byte limit. QtKeychain writes raw bytes
(`setBinaryData`); `SecretStore::get_raw`/`set_raw` now do the same on
Windows (`KeyringStore` uses `get_secret`/`set_secret`) and `E2eeVault`
uses them.

Proof: `rust_only_e2ee.rs` (suffix on Linux, cfapi on Windows, see
[test-parity.md](test-parity.md)) and `tools/e2ee/run-vfs-interop.sh`
against a real server: the official engine with suffix virtual files and
ncsyncd sync the same encrypted folder, written by the official client,
and show the same files and journal rows after the first sync (no GET of
an encrypted body), one hydration, "always available locally", "online
only", and a remote edit; a file created in our virtual files folder is
read by the official client. On Windows (VM, real server, ncsyncd.exe
with a cfapi folder, keys in the Credential Manager): the encrypted folder
stays a normal folder, its files are placeholders of the plaintext size,
and opening a.txt, sub/b.txt and a 2 MB file hydrates and decrypts them
(SHA-256 equal to the originals).

### LATER

- macOS File Provider.

---

## 10. Decisions

Open, with a recommendation for each.

| # | Question | Options | Recommendation |
|---|---|---|---|
| D1 | Order of work | (a) engine + suffix first, then cfapi; (b) cfapi first | **(a)**. The suffix tests exercise the shared engine branches on Linux CI, where we iterate fastest, and they de-risk cfapi. V3 (Win32 layer) has no dependency on V1 and can run in parallel. |
| D2 | cfapi bindings | (a) port onto `windows-sys` 0.101.0 in `nc-platform`; (b) `cloud-filter` 0.1.0 | **(a)** (§7.2: fixed callback table with delete/rename/dehydrate notifications, WinRT registration, its own watcher thread, MSRV 1.93). |
| D3 | Where VFS code lives | (a) `nc_sync::vfs` + `nc_platform::cfapi`; (b) a new `nc-vfs` crate | **(a)**. The trait is used by discovery and propagation (`nc-sync`), and `unsafe` stays confined to `nc-platform`. |
| D4 | Hydration data path | (a) in-process channels; (b) local sockets / named pipes like upstream | **(a)**. Upstream's `QLocalServer`s are internal to the process and invisible to the official client; channels avoid a pipe namespace and their permissions. |
| D5 | Windows sync-root identity at takeover | (a) our provider name, move the official key and restore it at handback; (b) keep the official provider name `Nextcloud` and its key | **(a)**: consistent with gui-plan D1 (we do not present ourselves as "Nextcloud"). Verified in the VM (2026-12-12, `rust_only_update_registration_to_another_provider`): `CfRegisterSyncRoot(UPDATE)` under another provider name is accepted, the root then reports the new provider, and a dehydrated pinned placeholder keeps its state, identity and pin; registering back restores the first provider. Our provider name is `nc-client` (`APP_NAME_GUI`). Never `CfUnregisterSyncRoot` at handback. |
| D6 | cfapi shell extensions | (a) out, remove their registry values while we own the root; (b) port them | **(b)** since 2026-12-13 with our own classes (first (a)). The official client rewrites its own at start (`vfs_cfapi.cpp:34-75`, `cfapiwrapper.cpp:807-808`). |
| D7 | Who hosts VFS on Windows | (a) the engine-owning process (`nc-client` or user-session `ncsyncd`); (b) a Windows service | **(a)**. A session-0 service cannot serve user sync roots. Autostart on by default once a VFS folder exists. |
| D8 | Exposure of suffix mode | (a) GUI behind `showExperimentalOptions` like upstream, CLI always (marked experimental); (b) always shown | **(a)**. |
| D9 | `ncsync sync` (nextcloudcmd mode) and VFS | (a) stays VFS-off; (b) support suffix | **(a)**, as `nextcloudcmd` has no VFS. It does not use configured folders anyway. |
| D10 | Folders on demand (type 7, `FETCH_PLACEHOLDERS`) | (a) in V4; (b) later | **(a)**. Official journals already contain type-7 rows, so takeover depends on it. |
| D11 | Linux MIME type for `*.nextcloud` | (a) our own (`application/vnd.nc-client`, same glob); (b) reuse `application/vnd.nextcloud` | **(a)**. Both clients can be installed; the desktop picks the default handler, and the user chooses. Same reasoning as D5. |
| D12 | macOS | (a) suffix as experimental, no File Provider; (b) nothing on macOS | **(a)**. Same code, CI-tested; README says experimental (gui-plan D4). |
| D13 | `windows-sys` bump to 0.101.0 | now (V3) / separately | **Separately, just before V3** (latest-version rule; it touches every Windows call of `nc-platform`). |

---

## 11. Risks

- **Sync-root registration details (Windows).** Upstream writes
  `SyncRootManager` keys under **HKLM** from the user process
  (`cfapiwrapper.cpp:813-822`). It is unverified whether a standard (non-admin)
  user can do that, or whether only the keys created by
  `CfRegisterSyncRoot` are writable. A provider-name change on an existing
  root (D5) is also unverified. Both are checked first in V3 in the VM,
  with the `win` account as a standard user.
- **Unregistering placeholders.** What Windows does with dehydrated
  placeholders when a root is unregistered is not something we can afford
  to discover on user data. Hence "never `CfUnregisterSyncRoot` at
  handback", and only on explicit folder removal, after upstream's wipe.
- **Deadlocks.** Callbacks block OS threads while the engine (a
  single-threaded `LocalSet`, `FolderMan` is `!Send`) does the work. The
  engine thread must never wait on a callback. Any read of a dehydrated
  file by our own process (checksum, conflict check, file info opened with
  read access) is a bug. `BLOCK_SELF_IMPLICIT_HYDRATION` and the PID guard
  catch it. Test it explicitly.
- **v34.0.5 vs v35.0.5 drift.** The VM runs 35.0.5. Changes in cfapi or
  discovery between the two could make the first sync after takeover
  non-empty. Mitigation: the diff task in V5, before acceptance.
- **Third parties hydrating files.** Antivirus, Windows Search indexer,
  thumbnailers. Upstream lives with this, and so do we. Upstream only logs
  the requesting process (`cfapiwrapper.cpp:259-260`); we log the same.
- **Pin loss on update.** Windows drops pin states on `CfUpdatePlaceholder`;
  upstream restores them every time (`cfapiwrapper.cpp:443-447`). Easy to
  forget in a port, and covered by `testsynccfapi` pin tests.
- **Paths starting with `#`** cannot be placeholders
  (`cfapiwrapper.cpp:47,54-68`). Port the error message. Long paths go
  through the existing `long_win_path`.
- **Data safety when dehydrating.** Dehydration must only apply to in-sync
  files, never to local edits that are not uploaded yet. The discovery
  rules (`discovery.cpp:1395-1400`) and `testSyncDehydration` (both test
  files) guard this. Do not adapt those tests.
- **Size of the restored branches.** About 130 references in
  `discovery.cpp` alone. V0 must land with zero behaviour change, which the
  existing 384 tests plus the nextcloudcmd bench prove.
- **CI.** `testsynccfapi` needs the Cloud Files minifilter on the Windows
  runner. Upstream runs it on `windows-2022`. If `windows-latest` lacks it,
  pin the job to `windows-2022`.
