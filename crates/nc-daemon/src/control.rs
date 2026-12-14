// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The control endpoint of the engine: `ncsync status|pause|resume|sync-now`
//! and the GUI's operations (decision D3 of `docs/gui-plan.md`: a GUI
//! attached to a running `ncsyncd` drives it with the same requests it
//! sends to its own engine, see [`crate::client`]).
//!
//! A local socket ([`crate::transport`]: a Unix stream socket, or a named
//! pipe on Windows), named after the configuration it serves
//! ([`crate::guard::default_endpoint`]); each connection carries one
//! request, a JSON object on one line, and gets one JSON object on one line
//! back. A Unix socket is created with mode 0600 in the daemon's runtime
//! directory, so only its user (or root) can drive it.
//!
//! Requests: `{"command":"status"}`, `{"command":"pause","folder":"1"}`,
//! `{"command":"resume"}` (no folder: all folders),
//! `{"command":"sync-now","folder":"1"}`,
//! `{"command":"reload","config":"/path/ncsyncd.cfg","wipe":["2"]}`,
//! `{"command":"selective-sync","folder":"1","exclude":["Photos/"],"include":[]}`.
//! `pause`/`resume` are `Folder::setSyncPaused`, `sync-now` is
//! `FolderMan::forceSyncForFolder` (or `scheduleAllFolders` for all),
//! `reload` re-reads the configuration ([`crate::startup::reload`], handled
//! by the event loop, answered once the removed folders stopped syncing),
//! `selective-sync` edits a folder's selective sync lists
//! (`FolderStatusModel::slotApplySelectiveSync`) and answers with its
//! blacklist (no change when both lists are empty).
//!
//! The virtual files requests replace the file manager extension
//! (`docs/vfs-plan.md` §6): `set-virtual-files` is "Enable / Disable
//! virtual file support" (`AccountSettings::slotEnableVfsCurrentFolder`,
//! `slotDisableVfsCurrentFolder`), `set-pin-state` is the socket API's
//! `MAKE_AVAILABLE_LOCALLY` / `MAKE_ONLINE_ONLY` (and "Availability" of
//! the folder menu for a folder's root), `availability` is the current
//! availability the socket API shows in its menu, and `hydrate` is
//! `Application::openVirtualFile` without the opening (the requester opens
//! the file once the folder's sync is done).
//!
//! The GUI's operations change the configuration file and reload it, the
//! way the official client's dialogs change `AccountManager` and
//! `FolderMan` (handled by the event loop's
//! [`crate::daemon::DaemonHooks::control`], see [`crate::operations`]):
//! `add-account`, `start-login` / `cancel-login` (Login Flow v2),
//! `remove-account`, `sign-in` / `sign-out`, `add-folder`,
//! `remove-folder` and `set-network-limits`. `show` raises a GUI's window
//! (single instance); `ncsyncd` has none.
//!
//! `{"command":"subscribe"}` turns the connection into an event stream:
//! after `{"ok":true}`, every [`crate::ui_event::UiEvent`] is written as one
//! JSON line until the client disconnects.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::broadcast;
use tokio::sync::mpsc::UnboundedSender;

use crate::event::Event;
use crate::folder_man::FolderMan;
use crate::ui_event::UiEvent;

const LOG: &str = "nextcloud.daemon.control";

/// A control request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "kebab-case")]
pub enum Request {
    Status,
    Pause {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<String>,
    },
    Resume {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<String>,
    },
    SyncNow {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<String>,
    },
    /// Re-read the configuration.
    Reload {
        /// The configuration file the requester changed: refused when the
        /// daemon uses another one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config: Option<String>,
        /// Removed folders whose journal is deleted (`removeFolder`); the
        /// other removed folders keep theirs (`unloadFolder`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        wipe: Vec<String>,
    },
    /// Exclude and include folders of the selective sync ("Choose what to
    /// sync") of a folder.
    SelectiveSync {
        /// The folder's alias or local path.
        folder: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        exclude: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        include: Vec<String>,
    },
    /// Stream the [`crate::ui_event::UiEvent`]s on this connection.
    Subscribe,
    /// Raise the main window (a second GUI launch, like
    /// KDSingleApplication's message).
    Show,
    /// An `nc://login/server:<url>` link given to a second GUI launch: the
    /// running GUI starts the account wizard on that server
    /// (`OwncloudSetupWizard::runWizardForLoginFlow`).
    LoginLink {
        server_url: String,
    },
    /// Add an account with an app password, or replace the credentials of
    /// the account with the same server and login name (`ncsync account
    /// add --app-password-file`).
    AddAccount {
        server_url: String,
        login_name: String,
        app_password: Secret,
    },
    /// Start a Login Flow v2 (`Flow2Auth`): answered with the login link
    /// and an id at once; once the user granted access, the account is
    /// added (or its credentials replaced) and
    /// [`crate::ui_event::UiEvent::LoginFinished`] is sent.
    StartLogin {
        server_url: String,
    },
    /// Stop waiting for a login started with [`Request::StartLogin`].
    CancelLogin {
        login: u64,
    },
    /// `AccountManager::deleteAccount`: the account leaves the
    /// configuration (refused while it has folders, unless `force`: they
    /// are removed too, their files kept), its app password is revoked on
    /// the server (unless the official client may share it) and its stored
    /// credentials are forgotten.
    RemoveAccount {
        account: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        force: bool,
    },
    /// `AccountState::signIn()`, then the stored credentials are read again.
    SignIn {
        account: String,
    },
    /// `AccountState::signOutByUi()`: the credentials are forgotten (also
    /// the stored ones, like `HttpCredentials::invalidateToken`) and the
    /// account signed out.
    SignOut {
        account: String,
    },
    /// "Add Folder Sync Connection" (`AccountSettings::slotFolderWizardAccepted`).
    AddFolder {
        local_path: String,
        #[serde(default = "root_path")]
        remote_path: String,
        /// The account id (may be left out when there is one account).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
        /// "Use virtual files instead of downloading content immediately":
        /// the folder uses the best available virtual files mode and its
        /// root starts online only.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        virtual_files: bool,
    },
    /// Enable or disable the virtual files of a folder (deferred until its
    /// running sync is terminated).
    SetVirtualFiles {
        /// The folder's alias or local path.
        folder: String,
        enabled: bool,
    },
    /// Set the pin state of a file or folder inside a synced folder (its
    /// local path; the folder's own path sets the root pin state), then
    /// sync.
    SetPinState {
        path: String,
        state: PinStateArg,
    },
    /// The availability of a file or folder inside a synced folder (its
    /// local path).
    Availability {
        path: String,
    },
    /// Hydrate a virtual file (its local path, `name.nextcloud` in suffix
    /// mode): it is downloaded by the folder's next sync.
    Hydrate {
        path: String,
    },
    /// "Remove folder sync connection" (`FolderMan::removeFolder`): the
    /// files are kept, the journal deleted. A folder taken over from the
    /// official client is refused unless `force` (its journal is then
    /// kept).
    RemoveFolder {
        /// The folder's alias or local path.
        folder: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        force: bool,
    },
    /// The subfolders of a remote folder of an account (the folder wizard's
    /// tree and the selective sync dialog, `LsColJob` with `resourcetype`
    /// and `oc:size`): answered with `entries` (`path` relative to the DAV
    /// root, `size`) and the folder's own `size` and quota.
    ListRemote {
        account: String,
        #[serde(default = "root_path")]
        path: String,
    },
    /// The folder wizard's "Create folder" (`MkColJob`).
    CreateRemoteFolder {
        account: String,
        path: String,
    },
    /// An OCS request of an account (`JsonApiJob`): the server
    /// notifications, the activity, the navigation apps and the user's
    /// quota of the tray and the Activities window. `path` is relative to
    /// the account URL and must start with `ocs/`; answered with the HTTP
    /// status, the OCS status code and the JSON document.
    Ocs {
        account: String,
        #[serde(default = "get_verb")]
        method: String,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<Value>,
    },
    /// `InvalidFilenameDialog::checkIfAllowedToRename`: whether the server
    /// lets the user rename `file` (relative to the folder `folder`, an
    /// alias). Answered with `allowed`; `reason` is `permission` when the
    /// server refuses it, `status` carries the HTTP status of a failed
    /// check (a 404, a file the server does not have, is allowed).
    CheckRename {
        folder: String,
        file: String,
    },
    /// `InvalidFilenameDialog::accept`: renames `file` (relative to the
    /// folder) to `new_name` in the same directory, on the server (`MOVE`)
    /// when the server has it, else locally. A refusal carries `reason`:
    /// `exists` (the new name is taken on the server), `move` (the `MOVE`
    /// failed) or `local` (the local rename failed, `error` says why).
    RenameInvalid {
        folder: String,
        file: String,
        new_name: String,
    },
    /// `ConflictSolver::deleteLocalVersion` of the file manager's "Delete"
    /// and "Delete local changes" (`DELETE_ITEM`), once the user confirmed:
    /// the local file or folder `path`, which must be inside a synced
    /// folder, is removed and the folder syncs.
    DeleteLocal {
        path: String,
    },
    /// The file actions window (`FileActionsModel::parseEndpoints`): the
    /// server's `client_integration` actions for the type of the local file
    /// `path`. Answered with `actions` (`name`, `url`, `method`, `params` as
    /// `[name, value]` pairs, `icon`), `account`, and `response` (`label`,
    /// `url`) when there are none or the file cannot have any.
    FileActions {
        path: String,
    },
    /// `CaseClashFilenameDialog` opening (`checkIfAllowedToRename` of its
    /// `CaseClashConflictSolver`): `file` (relative to the folder) is the
    /// name the server has and the local file system cannot hold next to
    /// another one. Answered with `conflict`, the case-clash copy (relative
    /// to the folder, from the journal's record; empty without one), and
    /// `allowed`; `error` is the solver's error string when it is refused.
    CaseClashCheck {
        folder: String,
        file: String,
    },
    /// `CaseClashFilenameDialog::accept`: `CaseClashConflictSolver::
    /// solveConflict` renames `file` on the server to `new_name` (in the same
    /// directory), then the conflict record and the case-clash copy go.
    /// A refusal carries `error`, the solver's error string.
    SolveCaseClash {
        folder: String,
        file: String,
        new_name: String,
    },
    /// The import from the official client (the GUI's
    /// `restoreFromLegacySettings`): its folders that ours does not sync
    /// (`folders`: alias, local and remote path, virtual files mode,
    /// account URL, user and label) and its running processes (`running`:
    /// pids; the import refuses while it runs).
    OfficialFolders,
    /// The custom states of a file (`ShellExtensionsServer`'s custom state
    /// request): `states`, 0 locked and 1 shared.
    ShellCustomStates {
        path: String,
    },
    /// One socket API command (`SocketApi`, [`crate::socket_api`]):
    /// `lines` to send, and `monitor`, a directory whose status pushes the
    /// connection now wants.
    SocketApi {
        name: String,
        argument: String,
    },
    /// The server's preview of a file (`ShellExtensionsServer`'s thumbnail
    /// request): `thumbnail`, the image in base64.
    ShellThumbnail {
        path: String,
        width: u32,
        height: u32,
    },
    /// Takes the official client's folder `folder` (its alias) over with
    /// its account, as `ncsync takeover`, then reloads. `credentials` is
    /// `existing`, `official-client` (its app password copied) or
    /// `missing` (the account must log in again).
    TakeOver {
        folder: String,
    },
    /// "Use invalid name" (`Folder::acceptInvalidFileName`): the next syncs
    /// upload `file` (relative to the folder) under its name anyway.
    AcceptInvalidName {
        folder: String,
        file: String,
    },
    /// "Edit locally" of the server's web interface
    /// (`nc://open/<user>/<path>?token=<token>`, `EditLocallyManager`):
    /// the server confirms the token, the file is synced (one file only,
    /// `SingleItemDiscoveryOptions`) and locked when the server supports
    /// locks; answered with the local `path` to open, or `ok` false with
    /// an `error` id ([`crate::edit_locally`]).
    EditLocally {
        /// `userIdAtHostWithPort` of the account (`user@host[:port]`).
        user: String,
        /// The file, relative to the user's root on the server.
        path: String,
        token: String,
    },
    /// What the share dialog needs to know about the local file `path`
    /// (`ShareModel::updateData()`): its account, server path, sharing
    /// permissions and private link ([`crate::share_info::ShareInfo`]).
    ShareInfo {
        path: String,
    },
    /// The client-wide settings the GUI edits ([`crate::gui_settings`]).
    GetSettings,
    /// Change client-wide settings ([`crate::gui_settings::KEYS`]; other
    /// keys are refused), then reload.
    SetSettings {
        values: serde_json::Map<String, Value>,
    },
    /// The bandwidth limits of an account ("Connection settings"); a limit
    /// left out is unchanged.
    SetNetworkLimits {
        account: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        upload: Option<TransferLimit>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        download: Option<TransferLimit>,
    },
    /// The end-to-end encryption state of an account (the encryption
    /// message of `AccountSettings`).
    E2eeStatus {
        account: String,
    },
    /// Sets end-to-end encryption up: the keys stored on the server, read
    /// with `mnemonic`, or new keys (`generate`, first device; the answer
    /// carries the new mnemonic, to show once). The encrypted folders then
    /// leave the blacklist and sync.
    E2eeSetup {
        account: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mnemonic: Option<Secret>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        generate: bool,
    },
    /// The stored mnemonic of an account ("Display mnemonic").
    E2eeMnemonic {
        account: String,
    },
    /// Forgets the keys on this device (`forgetSensitiveData`): the
    /// encrypted folders go back to the blacklist (`removeLocalE2eFiles`).
    E2eeForget {
        account: String,
    },
    /// "Encrypt" on an empty synced folder (absolute local path).
    EncryptFolder {
        path: String,
    },
    /// Adds a user to (or removes one from) the metadata of an encrypted
    /// top-level folder (absolute local path): the first step of sharing it
    /// (`ShareManager::createE2EeShareJob`, `slotDeleteE2EeShare`).
    E2eeFolderUser {
        path: String,
        user: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        remove: bool,
    },
}

/// The pin states a user can set (`PinState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PinStateArg {
    /// "Make always available locally".
    AlwaysLocal,
    /// "Free up local space".
    OnlineOnly,
    /// No decision: keep what is there.
    Unspecified,
    /// Like the parent folder.
    Inherited,
}

impl From<PinStateArg> for nc_sync::vfs::PinState {
    fn from(s: PinStateArg) -> Self {
        match s {
            PinStateArg::AlwaysLocal => Self::AlwaysLocal,
            PinStateArg::OnlineOnly => Self::OnlineOnly,
            PinStateArg::Unspecified => Self::Unspecified,
            PinStateArg::Inherited => Self::Inherited,
        }
    }
}

fn root_path() -> String {
    "/".to_owned()
}

fn get_verb() -> String {
    "GET".to_owned()
}

/// One direction's bandwidth limit: `Account::{upload,download}LimitSetting`
/// (`NoLimit` or `ManualLimit`) and the limit in KB/s.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferLimit {
    /// `ManualLimit` when true, `NoLimit` otherwise.
    pub manual: bool,
    /// KB/s (kept even without a limit, like upstream).
    pub kbps: u32,
}

/// A secret in a request: serialized as is, never shown by `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

impl Request {
    /// The `command` name.
    pub fn command(&self) -> String {
        serde_json::to_value(self)
            .ok()
            .and_then(|v| v["command"].as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    /// Whether the folder manager answers the request by itself
    /// ([`handle`]); the others go to the event loop's hooks.
    pub fn is_folder_man_request(&self) -> bool {
        matches!(
            self,
            Self::Status
                | Self::Pause { .. }
                | Self::Resume { .. }
                | Self::SyncNow { .. }
                | Self::SelectiveSync { .. }
                | Self::SetVirtualFiles { .. }
                | Self::SetPinState { .. }
                | Self::Availability { .. }
                | Self::Hydrate { .. }
                | Self::AcceptInvalidName { .. }
        )
    }
}

/// A control response: `{"ok":true,...}` or `{"ok":false,"error":...}`.
pub type Response = Value;

/// An error answer.
pub fn error(message: impl Into<String>) -> Response {
    json!({"ok": false, "error": message.into()})
}

/// The default socket of the daemon using `location`'s configuration:
/// see [`crate::guard::default_endpoint`].
pub fn default_socket_path(location: &crate::config_file::ConfigLocation) -> PathBuf {
    crate::guard::default_endpoint(location)
}

/// Answers a request (on the daemon's event loop).
pub fn handle(fm: &mut FolderMan, request: Request) -> Response {
    match request {
        Request::Status => status(fm),
        Request::Pause { folder } => set_paused(fm, folder.as_deref(), true),
        Request::Resume { folder } => set_paused(fm, folder.as_deref(), false),
        Request::SyncNow { folder } => sync_now(fm, folder.as_deref()),
        Request::SelectiveSync {
            folder,
            exclude,
            include,
        } => selective_sync(fm, &folder, &exclude, &include),
        Request::SetVirtualFiles { folder, enabled } => set_virtual_files(fm, &folder, enabled),
        Request::SetPinState { path, state } => {
            match fm.set_pin_state_for_path(&path, state.into()) {
                Ok(d) => json!({"ok": true, "folder": d.alias, "path": d.relative_path}),
                Err(e) => error(e),
            }
        }
        Request::Availability { path } => match fm.availability_for_path(&path) {
            Ok((d, availability)) => json!({
                "ok": true,
                "folder": d.alias,
                "path": d.relative_path,
                "availability": crate::ui_event::Availability::from(availability),
            }),
            Err(e) => error(e),
        },
        Request::Hydrate { path } => match fm.hydrate_path(&path) {
            Ok((d, file)) => json!({
                "ok": true,
                "folder": d.alias,
                "path": d.relative_path,
                "file": file,
            }),
            Err(e) => error(e),
        },
        Request::AcceptInvalidName { folder, file } => match fm.folder_mut(&folder) {
            Some(f) => {
                let path = format!("{}{}", f.path(), file.trim_start_matches('/'));
                f.accept_invalid_file_name(&path);
                f.schedule_this_folder_soon();
                json!({"ok": true})
            }
            None => error(format!("no folder {folder}")),
        },
        // The event loop's hooks answer the others (they need the
        // configuration); a subscription is a connection of its own.
        r => error(format!("{} is not available here", r.command())),
    }
}

fn selective_sync(
    fm: &mut FolderMan,
    folder: &str,
    exclude: &[String],
    include: &[String],
) -> Response {
    let alias = match aliases(fm, Some(folder)) {
        Ok(a) => a[0].clone(),
        Err(e) => return e,
    };
    match fm.apply_selective_sync(&alias, exclude, include) {
        Some(Ok(change)) => json!({
            "ok": true,
            "folder": alias,
            "blacklist": change.black_list,
            "changes": change.changes,
            "whitelist_added": change.white_list_added,
        }),
        Some(Err(e)) => error(e.to_string()),
        None => error(format!("no such folder: {folder}")),
    }
}

fn set_virtual_files(fm: &mut FolderMan, folder: &str, enabled: bool) -> Response {
    let alias = match aliases(fm, Some(folder)) {
        Ok(a) => a[0].clone(),
        Err(e) => return e,
    };
    match fm.set_virtual_files_enabled(&alias, enabled) {
        Ok(pending) => json!({"ok": true, "folder": alias, "pending": pending}),
        Err(e) => error(e),
    }
}

fn aliases(fm: &FolderMan, folder: Option<&str>) -> Result<Vec<String>, Response> {
    match folder {
        Some(a) if fm.folder(a).is_some() => Ok(vec![a.to_owned()]),
        Some(a) => {
            // Also accept the local path of a folder.
            match fm.folder_for_path(a) {
                Some(f) if f.clean_path() == nc_sync::touched_files::clean_path(a) => {
                    Ok(vec![f.alias().to_owned()])
                }
                _ => Err(error(format!("no such folder: {a}"))),
            }
        }
        None => Ok(fm.map().keys().cloned().collect()),
    }
}

fn set_paused(fm: &mut FolderMan, folder: Option<&str>, paused: bool) -> Response {
    let aliases = match aliases(fm, folder) {
        Ok(a) => a,
        Err(e) => return e,
    };
    for alias in &aliases {
        if let Some(id) = fm.folder(alias).map(|f| f.id()) {
            if paused && let Some(f) = fm.folder_mut(alias) {
                // Pausing stops a running sync (FolderStatusModel::slotSetSyncPaused).
                f.slot_terminate_sync();
            }
            fm.set_folder_sync_paused(id, paused);
        }
    }
    json!({"ok": true, "folders": aliases})
}

fn sync_now(fm: &mut FolderMan, folder: Option<&str>) -> Response {
    let aliases = match aliases(fm, folder) {
        Ok(a) => a,
        Err(e) => return e,
    };
    if folder.is_some() {
        fm.force_sync_for_folder(&aliases[0]);
    } else {
        fm.schedule_all_folders();
    }
    json!({"ok": true, "folders": aliases})
}

/// `status`: the accounts and the folders (a
/// [`crate::ui_event::Snapshot`] with `"ok": true`).
pub fn status(fm: &FolderMan) -> Response {
    let mut v =
        serde_json::to_value(crate::ui_event::Snapshot::of(fm)).unwrap_or_else(|_| json!({}));
    v["ok"] = Value::Bool(true);
    v
}

/// Listens on `path` and posts every request to the event queue; a
/// `subscribe` connection gets the events of `ui` (see
/// [`FolderMan::ui_sender`]).
pub fn serve(
    path: &Path,
    tx: UnboundedSender<Event>,
    ui: broadcast::Sender<UiEvent>,
) -> std::io::Result<()> {
    let listener = crate::transport::bind(path)?;
    log::info!(target: LOG, "control socket listening on {}", path.display());
    tokio::task::spawn_local(async move {
        loop {
            let Ok(stream) = listener.accept().await else {
                continue;
            };
            let tx = tx.clone();
            let ui = ui.clone();
            tokio::task::spawn_local(async move {
                let mut write = &stream;
                let mut line = String::new();
                let mut reader = BufReader::new(&stream);
                if reader.read_line(&mut line).await.is_err() {
                    return;
                }
                let response = match serde_json::from_str::<Request>(line.trim()) {
                    Ok(Request::Subscribe) => {
                        stream_events(ui.subscribe(), &mut write).await;
                        return;
                    }
                    Ok(request) => {
                        let (otx, orx) = tokio::sync::oneshot::channel();
                        if tx.send(Event::Control(request, otx)).is_err() {
                            error("the daemon is shutting down")
                        } else {
                            orx.await
                                .unwrap_or_else(|_| error("the daemon is shutting down"))
                        }
                    }
                    Err(e) => error(format!("invalid request: {e}")),
                };
                let _ = write_line(&mut write, &response).await;
            });
        }
    });
    Ok(())
}

async fn write_line(
    write: &mut (impl tokio::io::AsyncWrite + Unpin),
    value: &impl Serialize,
) -> std::io::Result<()> {
    let mut text = serde_json::to_string(value).map_err(std::io::Error::other)?;
    text.push('\n');
    write.write_all(text.as_bytes()).await
}

/// A `subscribe` connection: `{"ok":true}`, then one event per line until
/// the client goes away or the engine stops.
async fn stream_events(
    mut events: broadcast::Receiver<UiEvent>,
    write: &mut (impl tokio::io::AsyncWrite + Unpin),
) {
    if write_line(write, &json!({"ok": true})).await.is_err() {
        return;
    }
    loop {
        let event = match events.recv().await {
            Ok(e) => e,
            Err(broadcast::error::RecvError::Lagged(missed)) => UiEvent::Lagged { missed },
            Err(broadcast::error::RecvError::Closed) => return,
        };
        if write_line(write, &event).await.is_err() {
            return;
        }
    }
}

/// Sends one request to a running daemon (`ncsync status` & co).
pub fn request(path: &Path, request: &Request) -> std::io::Result<Response> {
    use std::io::{BufRead, Write};
    let mut stream = crate::transport::connect(path)?;
    // A reload waits for the syncs of removed folders to stop; "edit
    // locally" waits for the file's sync.
    let timeout = match request {
        Request::EditLocally { .. } => crate::client::HYDRATION_TIMEOUT,
        _ => crate::daemon::SHUTDOWN_GRACE * 2,
    };
    stream.set_read_timeout(Some(timeout))?;
    let mut text = serde_json::to_string(request).map_err(std::io::Error::other)?;
    text.push('\n');
    stream.write_all(text.as_bytes())?;
    let mut line = String::new();
    std::io::BufReader::new(stream).read_line(&mut line)?;
    serde_json::from_str(line.trim()).map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derived_request_json() {
        assert_eq!(
            serde_json::to_string(&Request::SyncNow {
                folder: Some("1".into())
            })
            .unwrap(),
            r#"{"command":"sync-now","folder":"1"}"#
        );
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"command":"pause"}"#).unwrap(),
            Request::Pause { folder: None }
        );
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"command":"status"}"#).unwrap(),
            Request::Status
        );
        assert_eq!(
            serde_json::to_string(&Request::Reload {
                config: None,
                wipe: vec!["2".into()]
            })
            .unwrap(),
            r#"{"command":"reload","wipe":["2"]}"#
        );
        assert_eq!(
            serde_json::from_str::<Request>(
                r#"{"command":"selective-sync","folder":"1","exclude":["A"]}"#
            )
            .unwrap(),
            Request::SelectiveSync {
                folder: "1".into(),
                exclude: vec!["A".into()],
                include: Vec::new()
            }
        );
        assert_eq!(
            serde_json::from_str::<Request>(
                r#"{"command":"add-folder","local_path":"/home/a/Nextcloud"}"#
            )
            .unwrap(),
            Request::AddFolder {
                local_path: "/home/a/Nextcloud".into(),
                remote_path: "/".into(),
                account: None,
                virtual_files: false
            }
        );
        assert_eq!(
            serde_json::to_string(&Request::SetPinState {
                path: "/home/a/Nextcloud/Photos".into(),
                state: PinStateArg::OnlineOnly
            })
            .unwrap(),
            r#"{"command":"set-pin-state","path":"/home/a/Nextcloud/Photos","state":"online-only"}"#
        );
        assert_eq!(
            serde_json::from_str::<Request>(
                r#"{"command":"set-virtual-files","folder":"1","enabled":true}"#
            )
            .unwrap(),
            Request::SetVirtualFiles {
                folder: "1".into(),
                enabled: true
            }
        );
        assert!(
            Request::Hydrate {
                path: "/a.nextcloud".into()
            }
            .is_folder_man_request()
        );
        assert_eq!(
            serde_json::to_string(&Request::RemoveAccount {
                account: "0".into(),
                force: false
            })
            .unwrap(),
            r#"{"command":"remove-account","account":"0"}"#
        );
        assert_eq!(
            serde_json::to_string(&Request::Subscribe).unwrap(),
            r#"{"command":"subscribe"}"#
        );
        let add = Request::AddAccount {
            server_url: "https://cloud".into(),
            login_name: "a".into(),
            app_password: Secret("hunter2".into()),
        };
        assert!(
            serde_json::to_string(&add)
                .unwrap()
                .contains(r#""app_password":"hunter2""#)
        );
        assert!(!format!("{add:?}").contains("hunter2"));
        assert_eq!(add.command(), "add-account");
        assert!(!add.is_folder_man_request());
        assert!(Request::Status.is_folder_man_request());
    }
}
