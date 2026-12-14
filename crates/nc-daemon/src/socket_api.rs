// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! `SocketApi` (`src/gui/socketapi/socketapi.cpp`, v35.0.5) for the file
//! manager extensions of Linux: the Nautilus/Nemo/Caja extension of
//! `contrib/linux/nautilus` (upstream's `syncstate.py`) and Dolphin's
//! plugins speak this line protocol: `COMMAND:argument` in,
//! `STATUS:…`, `REGISTER_PATH:…`, `MENU_ITEM:…` out.
//!
//! The server is `$XDG_RUNTIME_DIR/nc-client/socket` (upstream's
//! `RuntimeLocation/<appName>/socket`). Each connection is a task; the
//! commands run on the engine as [`Request::SocketApi`], which answers the
//! lines to send. The pushes follow the engine's [`UiEvent`]s: a folder
//! that can sync is registered (`REGISTER_PATH`), a finished sync refreshes
//! the view (`UPDATE_VIEW` and the root's `STATUS`), a completed item
//! pushes its `STATUS` to the connections watching its directory.
//!
//! Ported: `VERSION`, `RETRIEVE_FILE_STATUS`, `RETRIEVE_FOLDER_STATUS`,
//! `GET_STRINGS`, `SHARE_MENU_TITLE`, `GET_MENU_ITEMS` (activity, open in
//! browser, share, copy internal link, the availability actions),
//! `OPEN_PRIVATE_LINK`, `COPY_PRIVATE_LINK`, `EMAIL_PRIVATE_LINK`, `SHARE`,
//! `ACTIVITY`, `MAKE_AVAILABLE_LOCALLY`, `MAKE_ONLINE_ONLY`. Not ported:
//! locking, leaving a share, file actions, governance labels, conflict
//! resolution, encryption and the `ASYNC_`/`V2/` test commands.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{broadcast, mpsc::UnboundedSender, oneshot};

use crate::control::{Request, Response};
use crate::event::Event;
use crate::folder_man::FolderMan;
use crate::sync_result::SyncStatus;
use crate::ui_event::UiEvent;

const LOG: &str = "nextcloud.gui.socketapi";

/// `MIRALL_SOCKET_API_VERSION`.
pub const SOCKET_API_VERSION: &str = "1.1";
/// `Theme::appName()` of the socket path, and the extension's `appname`.
pub const APP_NAME: &str = "nc-client";
/// The record separator between the files of `GET_MENU_ITEMS` and of the
/// availability commands (`split(argument)`).
pub const RECORD_SEPARATOR: char = '\u{1e}';

/// `QStandardPaths::RuntimeLocation` + `/nc-client/socket`; on Windows the
/// pipe `\\.\pipe\nc-client-<USERNAME>` (`APPLICATION_EXECUTABLE` and the
/// user), where the Explorer context menu handler of `nc_shellext.dll`
/// connects (upstream's `NCContextMenu`).
pub fn socket_path() -> PathBuf {
    if cfg!(windows) {
        let user = std::env::var("USERNAME").unwrap_or_default();
        return PathBuf::from(format!(r"\\.\pipe\{APP_NAME}-{user}"));
    }
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let user = std::env::var("USER").unwrap_or_default();
            std::env::temp_dir().join(format!("runtime-{user}"))
        });
    runtime.join(APP_NAME).join("socket")
}

/// Serves the socket API at [`socket_path`] (Linux, the BSDs and Windows;
/// Finder has its own channel); a failure is only logged.
pub fn start(tx: &UnboundedSender<Event>, ui: &broadcast::Sender<UiEvent>) {
    if cfg!(target_os = "macos") {
        return;
    }
    let path = socket_path();
    if let Err(e) = serve(&path, tx.clone(), ui.clone()) {
        log::warn!(target: LOG, "Listen failed: {} ({e})", path.display());
    }
}

/// Listens on `path` (a stale socket is replaced, as `removeServer`).
pub fn serve(
    path: &Path,
    tx: UnboundedSender<Event>,
    ui: broadcast::Sender<UiEvent>,
) -> std::io::Result<()> {
    let listener = crate::transport::bind(path)?;
    log::info!(target: LOG, "Listen started: {}", path.display());
    tokio::task::spawn_local(async move {
        loop {
            let Ok(stream) = listener.accept().await else {
                continue;
            };
            let tx = tx.clone();
            let events = ui.subscribe();
            tokio::task::spawn_local(connection(stream, tx, events));
        }
    });
    Ok(())
}

/// One line to send, only to the connections watching `directory` when it
/// is set (`sendMessageIfDirectoryMonitored`).
fn lines_of(v: &Value) -> Vec<(String, Option<String>)> {
    v["lines"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|l| {
                    Some((
                        l["line"].as_str()?.to_owned(),
                        l["directory"].as_str().map(str::to_owned),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

async fn ask(tx: &UnboundedSender<Event>, command: &str, argument: &str) -> Value {
    let (otx, orx) = oneshot::channel();
    let request = Request::SocketApi {
        name: command.to_owned(),
        argument: argument.to_owned(),
    };
    if tx.send(Event::Control(request, otx)).is_err() {
        return Value::Null;
    }
    orx.await.unwrap_or(Value::Null)
}

/// `SocketListener` and its slots.
async fn connection(
    stream: crate::transport::Stream,
    tx: UnboundedSender<Event>,
    mut events: broadcast::Receiver<UiEvent>,
) {
    let (read, mut write) = tokio::io::split(stream);
    let mut reader = BufReader::new(read);
    // `registerMonitoredDirectory`
    let mut monitored: HashSet<String> = HashSet::new();
    // `_registeredAliases`, with their paths for `UNREGISTER_PATH`
    let mut registered: HashMap<String, String> = HashMap::new();
    let mut out: Vec<(String, Option<String>)> = Vec::new();

    // slotNewConnection: the folders that can sync
    let v = ask(&tx, "_REGISTER_PATHS", "").await;
    for (line, alias) in lines_of(&v) {
        if let Some(alias) = alias {
            registered.insert(alias, line.trim_start_matches("REGISTER_PATH:").to_owned());
        }
        out.push((line, None));
    }
    let mut line = String::new();
    // A client that only sends a command (`NCClientInterface::SendRequest`
    // of the Explorer menu) may be gone before the registered paths are
    // written: what it sent is still read, like `QLocalSocket::readyRead`
    // after the disconnection.
    let mut can_write = true;
    loop {
        for (text, directory) in out.drain(..) {
            if !can_write || directory.is_some_and(|d| !monitored.contains(&d)) {
                continue;
            }
            log::debug!(target: LOG, "Sending SocketAPI message --> {text}");
            if write
                .write_all(format!("{text}\n").as_bytes())
                .await
                .is_err()
            {
                can_write = false;
            }
        }
        tokio::select! {
            read = reader.read_line(&mut line) => {
                match read {
                    Ok(0) | Err(_) => {
                        log::info!(target: LOG, "Lost connection");
                        return;
                    }
                    Ok(_) => {}
                }
                let text: String = std::mem::take(&mut line).trim().to_owned();
                log::debug!(target: LOG, "Received SocketAPI message <-- {text}");
                let (command, argument) = match text.split_once(':') {
                    Some((c, a)) => (c.to_ascii_uppercase(), a.to_owned()),
                    None => (text.to_ascii_uppercase(), String::new()),
                };
                if command.is_empty() || command.starts_with('_') {
                    continue;
                }
                let v = ask(&tx, &command, &argument).await;
                if let Some(directory) = v["monitor"].as_str() {
                    monitored.insert(directory.to_owned());
                }
                out.extend(lines_of(&v));
            }
            event = events.recv() => {
                let (command, argument) = match event {
                    Ok(UiEvent::FolderStateChanged { folder }) => {
                        if !registered.contains_key(&folder.alias) {
                            // slotRegisterPath (FolderMan::folderSyncStateChange)
                            let v = ask(&tx, "_REGISTER_PATH", &folder.alias).await;
                            for (line, _) in lines_of(&v) {
                                registered.insert(folder.alias.clone(), line.trim_start_matches("REGISTER_PATH:").to_owned());
                                out.push((line, None));
                            }
                        }
                        // slotUpdateFolderView: only for a few states
                        if !matches!(
                            folder.status,
                            SyncStatus::SyncPrepare
                                | SyncStatus::Success
                                | SyncStatus::Paused
                                | SyncStatus::Problem
                                | SyncStatus::Error
                                | SyncStatus::SetupError
                        ) {
                            continue;
                        }
                        ("_UPDATE_VIEW", folder.alias)
                    }
                    Ok(UiEvent::FolderRemoved { folder }) => {
                        // slotUnregisterPath
                        if let Some(path) = registered.remove(&folder) {
                            out.push((format!("UNREGISTER_PATH:{path}"), None));
                        }
                        continue;
                    }
                    Ok(UiEvent::ItemCompleted { folder, item }) => {
                        ("_FILE_STATUS", format!("{folder}{RECORD_SEPARATOR}{}", item.file))
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                    _ => continue,
                };
                let v = ask(&tx, command, &argument).await;
                out.extend(lines_of(&v));
            }
        }
    }
}

// ---- the engine side ----

fn line(text: impl Into<String>) -> Value {
    json!({"line": text.into()})
}

fn pushed(text: impl Into<String>, directory: &str) -> Value {
    json!({"line": text.into(), "directory": directory})
}

fn answer(lines: Vec<Value>) -> Response {
    json!({"ok": true, "lines": lines})
}

/// `removeTrailingSlash`.
fn without_trailing_slash(path: &str) -> &str {
    if path.len() > 1 {
        path.trim_end_matches('/')
    } else {
        path
    }
}

/// The directory of a path (`path.left(path.lastIndexOf('/'))`).
fn directory_of(path: &str) -> String {
    path.rfind('/')
        .map_or_else(String::new, |i| path[..i].to_owned())
}

/// `SyncFileStatus::toSocketAPIString` of a file: the folder's status
/// tracker when its engine is home, else what the journal says (`OK`,
/// `NEW` when the file is not synced yet, `+SWM` when shared).
fn status_string(fm: &mut FolderMan, alias: &str, relative: &str) -> String {
    let Some(folder) = fm.folder_mut(alias) else {
        return "NOP".to_owned();
    };
    if let Some(engine) = folder.sync_engine() {
        return engine
            .sync_file_status_tracker()
            .borrow()
            .file_status(relative)
            .to_socket_api_string();
    }
    if relative.is_empty() {
        return "SYNC".to_owned();
    }
    match folder.journal().get_file_record(relative.as_bytes()) {
        Ok(Some(r)) if r.is_shared => "OK+SWM".to_owned(),
        Ok(Some(_)) => "OK".to_owned(),
        _ => "NEW".to_owned(),
    }
}

/// The local path of a file of a folder, without trailing slash.
fn local_path_of(fm: &FolderMan, alias: &str, relative: &str) -> Option<String> {
    let folder = fm.folder(alias)?;
    let root = folder.clean_path();
    Some(if relative.is_empty() {
        root
    } else {
        format!("{root}/{relative}")
    })
}

/// `GET_STRINGS`' strings (title case, sentence case on Windows).
pub const STRINGS: [(&str, &str); 7] = [
    ("SHARE_MENU_TITLE", text::SHARE_OPTIONS),
    ("FILE_ACTIONS_MENU_TITLE", text::FILE_ACTIONS),
    ("FILE_ACTIVITY_MENU_TITLE", "Activity"),
    ("CONTEXT_MENU_TITLE", "nc-client"),
    ("COPY_PRIVATE_LINK_MENU_TITLE", text::COPY_PRIVATE_LINK),
    (
        "EMAIL_PRIVATE_LINK_MENU_TITLE",
        text::SEND_PRIVATE_LINK_BY_EMAIL,
    ),
    ("CONTEXT_MENU_ICON", "io.github.le_syl21.nc_client"),
];

/// Runs one command on the engine; [`Request::SocketApi`].
pub fn handle(fm: &mut FolderMan, command: &str, argument: &str, reply: oneshot::Sender<Response>) {
    // Explorer sends native paths: `QDir::cleanPath` gives `/` separators
    let argument = &if cfg!(windows) {
        argument.replace('\\', "/")
    } else {
        argument.to_owned()
    };
    let response = match command {
        "_REGISTER_PATHS" => {
            let connected: HashSet<String> = fm
                .account_states()
                .filter(|a| a.is_connected())
                .map(|a| a.id().to_owned())
                .collect();
            answer(
                fm.map()
                    .values()
                    .filter(|f| f.can_sync(connected.contains(f.account_id())))
                    .map(|f| {
                        json!({
                            "line": format!("REGISTER_PATH:{}", native(without_trailing_slash(f.path()))),
                            "directory": f.alias(),
                        })
                    })
                    .collect(),
            )
        }
        "_REGISTER_PATH" => match fm.folder(argument) {
            Some(f) => answer(vec![line(format!(
                "REGISTER_PATH:{}",
                native(without_trailing_slash(f.path()))
            ))]),
            None => answer(Vec::new()),
        },
        "_UPDATE_VIEW" => {
            let Some(root) = local_path_of(fm, argument, "") else {
                return send(reply, answer(Vec::new()));
            };
            let status = status_string(fm, argument, "");
            answer(vec![
                pushed(
                    format!("STATUS:{status}:{}", native(&root)),
                    &directory_of(&root),
                ),
                line(format!("UPDATE_VIEW:{}", native(&root))),
            ])
        }
        "_FILE_STATUS" => {
            let Some((alias, file)) = argument.split_once(RECORD_SEPARATOR) else {
                return send(reply, answer(Vec::new()));
            };
            let Some(path) = local_path_of(fm, alias, file) else {
                return send(reply, answer(Vec::new()));
            };
            let status = status_string(fm, alias, file);
            answer(vec![pushed(
                format!("STATUS:{status}:{}", native(&path)),
                &directory_of(&path),
            )])
        }
        "VERSION" => answer(vec![line(format!(
            "VERSION:{}:{SOCKET_API_VERSION}",
            env!("CARGO_PKG_VERSION")
        ))]),
        "SHARE_MENU_TITLE" => answer(vec![line("SHARE_MENU_TITLE:nc-client")]),
        "RETRIEVE_FILE_STATUS" | "RETRIEVE_FOLDER_STATUS" => {
            match fm.file_data(argument) {
                // this can happen in offline mode e.g.: nothing to worry about
                None => answer(vec![line(format!("STATUS:NOP:{}", native(argument)))]),
                Some(data) => {
                    let local =
                        local_path_of(fm, &data.alias, &data.relative_path).unwrap_or_default();
                    let status = status_string(fm, &data.alias, &data.relative_path);
                    let mut v = answer(vec![line(format!("STATUS:{status}:{}", native(argument)))]);
                    // "The user probably visited this directory in the file
                    // shell": status pushes for its siblings
                    v["monitor"] = json!(directory_of(&local));
                    v
                }
            }
        }
        "GET_STRINGS" => {
            let mut lines = vec![line("GET_STRINGS:BEGIN")];
            for (key, value) in STRINGS {
                if argument.is_empty() || argument == key {
                    lines.push(line(format!("STRING:{key}:{value}")));
                }
            }
            lines.push(line("GET_STRINGS:END"));
            answer(lines)
        }
        "GET_MENU_ITEMS" => answer(menu_items(fm, argument)),
        "OPEN_PRIVATE_LINK" | "COPY_PRIVATE_LINK" | "EMAIL_PRIVATE_LINK" | "SHARE" | "ACTIVITY" => {
            shell_action(fm, command, argument);
            answer(Vec::new())
        }
        "LEAVESHARE" => {
            leave_share(fm, argument);
            answer(Vec::new())
        }
        "LOCK_FILE" | "UNLOCK_FILE" => {
            set_file_lock(fm, argument, command == "LOCK_FILE");
            answer(Vec::new())
        }
        "ENCRYPT" | "FILE_ACTIONS" | "RESOLVE_CONFLICT" | "DELETE_ITEM" | "MOVE_ITEM" => {
            window_action(fm, command, argument);
            answer(Vec::new())
        }
        "MAKE_AVAILABLE_LOCALLY" | "MAKE_ONLINE_ONLY" => {
            let state = if command == "MAKE_AVAILABLE_LOCALLY" {
                nc_journal::pinstate::PinState::AlwaysLocal
            } else {
                nc_journal::pinstate::PinState::OnlineOnly
            };
            for file in argument.split(RECORD_SEPARATOR).filter(|f| !f.is_empty()) {
                if let Err(e) = fm.set_pin_state_for_path(file, state) {
                    log::warn!(target: LOG, "{command} {file}: {e}");
                }
            }
            answer(Vec::new())
        }
        _ => {
            log::warn!(target: LOG, "The command is not supported by this version of the client: {command} with argument: {argument}");
            answer(vec![line(format!(
                "ERROR:Function command_{command}(QString,SocketListener*) not found"
            ))])
        }
    };
    send(reply, response);
}

fn send(reply: oneshot::Sender<Response>, response: Response) {
    let _ = reply.send(response);
}

/// `fetchPrivateLinkUrl` without the PROPFIND: `Account::internalLinkUrl`
/// of the journal's numeric file id.
fn private_link(fm: &FolderMan, local_file: &str) -> Option<String> {
    let data = fm.file_data(local_file)?;
    let folder = fm.folder(&data.alias)?;
    let record = folder
        .journal()
        .get_file_record(data.relative_path.as_bytes())
        .ok()
        .flatten()?;
    let id = String::from_utf8_lossy(record.numeric_file_id()).into_owned();
    (!id.is_empty()).then(|| {
        crate::share_info::internal_link_url(
            &folder.account().url().to_credential_free_string(),
            &id,
        )
    })
}

/// The commands that need the window or the browser: the link is opened
/// here (`OPEN_PRIVATE_LINK`); the others go to the GUI as
/// [`UiEvent::ShellAction`] (without a GUI, nothing happens, as without
/// upstream's window).
fn shell_action(fm: &mut FolderMan, command: &str, local_file: &str) {
    let link = private_link(fm, local_file);
    if command == "OPEN_PRIVATE_LINK" {
        match &link {
            Some(url) => {
                if let Err(e) = opener::open_browser(url) {
                    log::warn!(target: LOG, "cannot open {url}: {e}");
                }
            }
            None => log::warn!(target: LOG, "no private link for {local_file}"),
        }
        return;
    }
    fm.publish(UiEvent::ShellAction {
        action: command.to_ascii_lowercase().replace('_', "-"),
        path: local_file.to_owned(),
        link,
        target: None,
    });
}

/// `FileData::get(localFile)` with its folder and the local path upstream
/// works on (native separators turned into `/`, as `QDir::cleanPath`).
fn file_data_of<'a>(
    fm: &'a FolderMan,
    local_file: &str,
) -> Option<(&'a crate::folder::Folder, String, String)> {
    let local = local_file.replace('\\', "/");
    let data = fm.file_data(&local)?;
    let folder = fm.folder(&data.alias)?;
    let local = format!(
        "{}/{}",
        folder.clean_path().trim_end_matches('/'),
        data.relative_path
    );
    Some((folder, data.relative_path, local))
}

/// `FolderMan::leaveShare` and `slotLeaveShare`: a `DELETE` of the shared
/// item (the server removes the share for this user), then the folder
/// syncs. Upstream refuses for an encrypted share.
fn leave_share(fm: &mut FolderMan, local_file: &str) {
    let Some((folder, relative, _)) = file_data_of(fm, local_file) else {
        log::warn!(target: LOG, "Could not find a folder for localFile: {local_file}");
        return;
    };
    let record = folder
        .journal()
        .get_file_record(relative.as_bytes())
        .ok()
        .flatten();
    if record
        .as_ref()
        .is_some_and(|r| r.is_valid() && r.is_e2e_encrypted())
    {
        log::warn!(target: LOG, "You cannot remove yourself from an encrypted share");
        return;
    }
    let account = folder.account().clone();
    // upstream appends the folder-relative path to the DAV root, which is
    // only right for a folder synced at the server's root
    let remote = nc_platform::paths::clean_path(&format!(
        "{}{relative}",
        folder.remote_path_trailing_slash()
    ));
    let alias = folder.alias().to_owned();
    let tx = fm.sender().clone();
    tokio::task::spawn_local(async move {
        let reply = nc_dav::jobs::delete(
            &account,
            &nc_dav::jobs::Target::Dav(remote.clone()),
            &[],
            false,
            &nc_dav::jobs::JobOptions::default(),
        )
        .await;
        log::debug!(target: LOG, "slotLeaveShare callback statusCode {} for {remote}", reply.http_status);
        // scheduleFolder
        let (answer_tx, _) = oneshot::channel();
        let _ = tx.send(Event::Control(
            Request::SyncNow {
                folder: Some(alias),
            },
            answer_tx,
        ));
    });
}

/// `SocketApi::setFileLock`: locks or unlocks the file on the server, then
/// its path is rediscovered and the folder syncs.
fn set_file_lock(fm: &mut FolderMan, local_file: &str, lock: bool) {
    use nc_sync::item::{LockOwnerType, LockStatus};
    let Some((folder, relative, _)) = file_data_of(fm, local_file) else {
        return;
    };
    let connected = fm
        .account_state(folder.account_id())
        .is_some_and(|a| a.is_connected());
    if !connected {
        return;
    }
    let journal = folder.journal();
    let record = journal
        .get_file_record(relative.as_bytes())
        .ok()
        .flatten()
        .unwrap_or_default();
    if !lock && !nc_sync::account_lock::file_can_be_unlocked(folder.account(), journal, &relative) {
        return;
    }
    let (status, owner) = if lock {
        (LockStatus::LockedItem, LockOwnerType::UserLock)
    } else {
        (
            LockStatus::UnlockedItem,
            LockOwnerType::from_i64(record.lockstate.lock_owner_type),
        )
    };
    // `fileData.serverRelativePath`
    let server_relative = nc_platform::paths::clean_path(&format!(
        "{}{relative}",
        folder.remote_path_trailing_slash()
    ));
    folder.set_lock_file_state(
        server_relative.clone(),
        &String::from_utf8_lossy(&record.etag),
        status,
        owner,
    );
    journal.schedule_path_for_remote_discovery(server_relative.as_bytes());
    let alias = folder.alias().to_owned();
    if let Some(f) = fm.folder_mut(&alias) {
        f.schedule_this_folder_soon();
    }
}

/// The commands the window answers (`encryptFolder`, `fileActionsCommandReceived`,
/// `resolveConflictCommandReceived`, `ConflictSolver` and
/// `moveItemCommandReceived`): a [`UiEvent::ShellAction`] with what the
/// dialog needs.
fn window_action(fm: &mut FolderMan, command: &str, local_file: &str) {
    use nc_journal::remote_permissions::Permission;
    let Some((folder, relative, local)) = file_data_of(fm, local_file) else {
        log::warn!(target: LOG, "Ignoring {command} request for path outside sync root: {local_file}");
        return;
    };
    let root = folder.clean_path().trim_end_matches('/').to_owned();
    let journal = folder.journal();
    let mut target = None;
    match command {
        "ENCRYPT" => {
            if !Path::new(&local).is_dir() {
                log::warn!(target: LOG, "Ignoring ENCRYPT request for non-directory path: {local_file}");
                return;
            }
            let valid = journal
                .get_file_record(relative.as_bytes())
                .ok()
                .flatten()
                .is_some_and(|r| r.is_valid());
            if !valid {
                log::warn!(target: LOG, "Ignoring ENCRYPT request for path missing a valid journal record: {local_file}");
                return;
            }
        }
        "RESOLVE_CONFLICT" => {
            if !nc_journal::utility::is_conflict_file(&relative) {
                return;
            }
            let base = journal.conflict_file_base_name(relative.as_bytes());
            target = Some(format!("{root}/{}", String::from_utf8_lossy(&base)));
        }
        "MOVE_ITEM" => {
            let mut default_dir_and_name = relative.clone();
            if nc_journal::utility::is_conflict_file(&default_dir_and_name) {
                default_dir_and_name =
                    String::from_utf8_lossy(&journal.conflict_file_base_name(relative.as_bytes()))
                        .into_owned();
            }
            // a parent that does not accept new files: the root of the sync
            // folder
            let parent = relative
                .rsplit_once('/')
                .and_then(|(d, _)| journal.get_file_record(d.as_bytes()).ok().flatten())
                .unwrap_or_default();
            let path = Path::new(&local);
            if (path.is_file() && !parent.remote_perm.has_permission(Permission::CanAddFile))
                || (path.is_dir()
                    && !parent
                        .remote_perm
                        .has_permission(Permission::CanAddSubDirectories))
            {
                default_dir_and_name = default_dir_and_name
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .to_owned();
            }
            target = Some(format!("{root}/{default_dir_and_name}"));
        }
        _ => {}
    }
    fm.publish(UiEvent::ShellAction {
        action: command.to_ascii_lowercase().replace('_', "-"),
        path: local,
        link: None,
        target,
    });
}

/// `command_GET_MENU_ITEMS`.
fn menu_items(fm: &mut FolderMan, argument: &str) -> Vec<Value> {
    let mut lines = vec![line("GET_MENU_ITEMS:BEGIN")];
    let files: Vec<&str> = argument
        .split(RECORD_SEPARATOR)
        .filter(|f| !f.is_empty())
        .collect();
    // the common sync folder, none when the files are in different folders
    let mut sync_folder: Option<String> = None;
    for (i, file) in files.iter().enumerate() {
        let alias = fm.file_data(file).map(|d| d.alias);
        if i == 0 {
            sync_folder = alias;
        } else if alias != sync_folder {
            sync_folder = None;
            break;
        }
    }
    let Some(alias) = sync_folder else {
        lines.push(line("GET_MENU_ITEMS:END"));
        return lines;
    };
    let connected = fm
        .folder(&alias)
        .and_then(|f| fm.account_state(f.account_id()))
        .is_some_and(|a| a.is_connected());
    // sharing actions show for single files only
    if files.len() == 1 && connected {
        single_file_menu_items(fm, &alias, files[0], &mut lines);
    }
    // the availability actions
    let vfs = fm
        .folder(&alias)
        .is_some_and(|f| f.virtual_files_enabled() && f.vfs().socket_api_pin_state_actions_shown());
    if vfs {
        use nc_journal::pinstate::VfsItemAvailability as A;
        let merge = |l: A, r: A| -> A {
            if l == r {
                return l;
            }
            let (l, r) = if (l as i32) > (r as i32) {
                (r, l)
            } else {
                (l, r)
            };
            match (l, r) {
                (A::AlwaysLocal, A::AllHydrated) => A::AllHydrated,
                (A::AllDehydrated, A::OnlineOnly) => A::AllDehydrated,
                _ => A::Mixed,
            }
        };
        let mut combined: Option<A> = None;
        for file in &files {
            let Ok((_, a)) = fm.availability_for_path(file) else {
                continue;
            };
            combined = Some(combined.map_or(a, |c| merge(c, a)));
        }
        if let Some(c) = combined {
            let (locally, free) = match c {
                A::AlwaysLocal => (false, true),
                A::AllHydrated | A::Mixed => (true, true),
                A::AllDehydrated | A::OnlineOnly => (true, false),
            };
            lines.push(line(format!(
                "MENU_ITEM:CURRENT_PIN:d:{}",
                current_availability_text(c)
            )));
            lines.push(line(format!(
                "MENU_ITEM:MAKE_AVAILABLE_LOCALLY:{}Make Always Available Locally",
                if locally { ":" } else { "d:" }
            )));
            lines.push(line(format!(
                "MENU_ITEM:MAKE_ONLINE_ONLY:{}Free Up Local Space",
                if free { ":" } else { "d:" }
            )));
        }
    }
    lines.push(line("GET_MENU_ITEMS:END"));
    lines
}

/// The menu texts: title case on Linux and macOS, sentence case on Windows
/// (v35.0.5's `contextMenu*Text`, nextcloud/desktop#10525).
mod text {
    macro_rules! texts {
        ($($name:ident = $windows:literal, $other:literal;)*) => {
            $(pub const $name: &str = if cfg!(windows) { $windows } else { $other };)*
        };
    }
    texts! {
        LOCK_FILE = "Lock file", "Lock File";
        UNLOCK_FILE = "Unlock file", "Unlock File";
        SHARE_OPTIONS = "Share options", "Share Options";
        OPEN_IN_BROWSER = "Open in browser", "Open in Browser";
        COPY_INTERNAL_LINK = "Copy internal link", "Copy Internal Link";
        FILE_ACTIONS = "File actions", "File Actions";
        LEAVE_SHARE = "Leave this share", "Leave This Share";
        RESOLVE_CONFLICT = "Resolve conflict …", "Resolve Conflict …";
        MOVE_AND_RENAME = "Move and rename …", "Move and Rename …";
        MOVE_RENAME_AND_UPLOAD = "Move, rename and upload …", "Move, Rename and Upload …";
        DELETE_LOCAL_CHANGES = "Delete local changes", "Delete Local Changes";
        MOVE_AND_UPLOAD = "Move and upload …", "Move and Upload …";
        COPY_PRIVATE_LINK = "Copy private link to clipboard", "Copy Private Link to Clipboard";
        SEND_PRIVATE_LINK_BY_EMAIL = "Send private link by email …", "Send Private Link by Email …";
    }
}

/// `QDir::toNativeSeparators` of the paths the client sends: backslashes
/// on Windows.
fn native(path: &str) -> String {
    if cfg!(windows) {
        path.replace('/', "\\")
    } else {
        path.to_owned()
    }
}

/// `sanitizeSocketApiMenuText`: a menu line holds no line break.
fn sanitize_menu_text(text: &str) -> String {
    text.replace(['\n', '\r'], " ")
}

/// The single-file part of `command_GET_MENU_ITEMS`.
fn single_file_menu_items(fm: &FolderMan, alias: &str, file: &str, lines: &mut Vec<Value>) {
    use nc_journal::remote_permissions::Permission;
    let Some(folder) = fm.folder(alias) else {
        return;
    };
    let Some(data) = fm.file_data(file) else {
        return;
    };
    let journal = folder.journal();
    let record_of = |relative: &str| {
        journal
            .get_file_record(relative.as_bytes())
            .ok()
            .flatten()
            .filter(|r| r.is_valid())
    };
    let record = record_of(&data.relative_path);
    let on_the_server = record.is_some();
    let encrypted = record
        .as_ref()
        .is_some_and(|r| r.is_e2e_encrypted() || !r.e2e_mangled_name.is_empty());
    let encrypted_root = record
        .as_ref()
        .is_some_and(|r| r.is_e2e_encrypted() && r.e2e_mangled_name.is_empty());
    let flags = if on_the_server && !encrypted {
        "::"
    } else {
        ":d:"
    };
    let local = format!(
        "{}/{}",
        folder.clean_path().trim_end_matches('/'),
        data.relative_path
    );
    let local_path = Path::new(&local);
    let is_dir = local_path.is_dir();
    let account = folder.account();
    let caps = account.capabilities();
    let lock_available = caps.files_lock_available();
    let lock_status = nc_sync::account_lock::file_lock_status(journal, &data.relative_path);

    // sendLockFileInfoMenuEntries
    if !is_dir
        && lock_available
        && lock_status == nc_sync::item::LockStatus::LockedItem
        && let Some(r) = &record
    {
        lines.push(line(format!(
            "MENU_ITEM:LOCKED_FILE_OWNER:d:{}",
            sanitize_menu_text(&format!(
                "Locked by {}",
                r.lockstate.lock_owner_display_name
            ))
        )));
        let expiration = r.lockstate.lock_time + r.lockstate.lock_timeout;
        let remaining = expiration - chrono_now_secs();
        let minutes = if remaining > 0 { remaining / 60 } else { 0 };
        lines.push(line(format!(
            "MENU_ITEM:LOCKED_FILE_DATE:d:Expires in {minutes} minutes"
        )));
    }

    if !is_dir {
        lines.push(line(format!("MENU_ITEM:ACTIVITY{flags}Activity")));
    }
    lines.push(line(format!(
        "MENU_ITEM:OPEN_PRIVATE_LINK{flags}{}",
        text::OPEN_IN_BROWSER
    )));

    // the parent's record: none at the root of the sync folder
    let parent_relative = data
        .relative_path
        .rsplit_once('/')
        .map(|(d, _)| d.to_owned());
    let parent_record = parent_relative.as_deref().and_then(record_of);

    // sendEncryptFolderCommandMenuEntries: an empty top-level folder
    let folder_empty =
        is_dir && std::fs::read_dir(local_path).is_ok_and(|mut d| d.next().is_none());
    if caps.client_side_encryption_available() && is_dir && !encrypted && folder_empty {
        let mut any_ancestor_encrypted = false;
        let mut ancestor = parent_relative.clone();
        while let Some(a) = ancestor {
            match record_of(&a) {
                Some(r) if r.is_e2e_encrypted() => {
                    any_ancestor_encrypted = true;
                    break;
                }
                Some(_) => ancestor = a.rsplit_once('/').map(|(d, _)| d.to_owned()),
                None => break,
            }
        }
        if !any_ancestor_encrypted && parent_record.is_none() {
            let f = if on_the_server { "::" } else { ":d:" };
            lines.push(line(format!("MENU_ITEM:ENCRYPT{f}Encrypt")));
        }
    }

    // sendLockFileCommandMenuEntries
    if !is_dir && lock_available {
        if lock_status == nc_sync::item::LockStatus::UnlockedItem {
            lines.push(line(format!("MENU_ITEM:LOCK_FILE::{}", text::LOCK_FILE)));
        } else if nc_sync::account_lock::file_can_be_unlocked(account, journal, &data.relative_path)
        {
            lines.push(line(format!(
                "MENU_ITEM:UNLOCK_FILE::{}",
                text::UNLOCK_FILE
            )));
        }
    }

    // sendSharingContextMenuOptions (the theme allows user, group and link
    // sharing)
    if caps.share_api() {
        let secure_file_drop = encrypted_root && account.secure_file_drop_supported();
        let share_flags = if on_the_server && (!encrypted || secure_file_drop) {
            "::"
        } else {
            ":d:"
        };
        if let Some(r) = &record
            && r.is_shared
            && !r.shared_by_me
            && !encrypted
        {
            lines.push(line(format!(
                "MENU_ITEM:LEAVESHARE{share_flags}{}",
                text::LEAVE_SHARE
            )));
        }
        let can_reshare = record.as_ref().is_none_or(|r| {
            r.remote_perm.is_null() || r.remote_perm.has_permission(Permission::CanReshare)
        });
        if !can_reshare {
            let what = if record.as_ref().is_some_and(|r| r.is_directory()) {
                "Resharing this folder is not allowed"
            } else {
                "Resharing this file is not allowed"
            };
            lines.push(line(format!("MENU_ITEM:DISABLED:d:{what}")));
        } else {
            lines.push(line(format!(
                "MENU_ITEM:SHARE{share_flags}{}",
                text::SHARE_OPTIONS
            )));
        }
        if !encrypted {
            lines.push(line(format!(
                "MENU_ITEM:COPY_PRIVATE_LINK{share_flags}{}",
                text::COPY_INTERNAL_LINK
            )));
        }
    }

    // sendFileActionsContextMenuOptions
    let file_actions_flags = if on_the_server && caps.server_has_client_integration() {
        "::"
    } else {
        ":d:"
    };
    lines.push(line(format!(
        "MENU_ITEM:FILE_ACTIONS{file_actions_flags}{}",
        text::FILE_ACTIONS
    )));

    // conflict files get conflict resolution actions
    let is_conflict = nc_journal::utility::is_conflict_file(&data.relative_path);
    if is_conflict || !on_the_server {
        let is_file = local_path.is_file();
        let can_add_to_dir = parent_record.as_ref().is_none_or(|p| {
            (is_file && p.remote_perm.has_permission(Permission::CanAddFile))
                || (is_dir
                    && p.remote_perm
                        .has_permission(Permission::CanAddSubDirectories))
        });
        let can_change_file = record.as_ref().is_none_or(|r| {
            r.remote_perm.has_permission(Permission::CanDelete)
                && r.remote_perm.has_permission(Permission::CanMove)
                && r.remote_perm.has_permission(Permission::CanRename)
        });
        if is_conflict && can_change_file {
            if can_add_to_dir {
                lines.push(line(format!(
                    "MENU_ITEM:RESOLVE_CONFLICT::{}",
                    text::RESOLVE_CONFLICT
                )));
            } else {
                let what = if on_the_server {
                    text::MOVE_AND_RENAME
                } else {
                    text::MOVE_RENAME_AND_UPLOAD
                };
                lines.push(line(format!("MENU_ITEM:MOVE_ITEM::{what}")));
                lines.push(line(format!(
                    "MENU_ITEM:DELETE_ITEM::{}",
                    text::DELETE_LOCAL_CHANGES
                )));
            }
        }
        if !is_conflict && !on_the_server && !can_add_to_dir {
            lines.push(line(format!(
                "MENU_ITEM:MOVE_ITEM::{}",
                text::MOVE_AND_UPLOAD
            )));
            lines.push(line("MENU_ITEM:DELETE_ITEM::Delete"));
        }
    }
}

fn chrono_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// `Utility::vfsCurrentAvailabilityText`.
fn current_availability_text(a: nc_journal::pinstate::VfsItemAvailability) -> &'static str {
    use nc_journal::pinstate::VfsItemAvailability as A;
    match a {
        A::AlwaysLocal => "Always available locally",
        A::AllHydrated => "Currently available locally",
        A::Mixed => "Some available online only",
        A::AllDehydrated | A::OnlineOnly => "Available online only",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_lines() {
        assert_eq!(without_trailing_slash("/a/b/"), "/a/b");
        assert_eq!(without_trailing_slash("/"), "/");
        assert_eq!(directory_of("/a/b/c.txt"), "/a/b");
        let v = answer(vec![line("A"), pushed("B", "/d")]);
        assert_eq!(
            lines_of(&v),
            [
                ("A".to_owned(), None),
                ("B".to_owned(), Some("/d".to_owned()))
            ]
        );
    }
}
