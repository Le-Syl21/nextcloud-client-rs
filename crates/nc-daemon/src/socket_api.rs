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

/// `QStandardPaths::RuntimeLocation` + `/nc-client/socket`.
pub fn socket_path() -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let user = std::env::var("USER").unwrap_or_default();
            std::env::temp_dir().join(format!("runtime-{user}"))
        });
    runtime.join(APP_NAME).join("socket")
}

/// Serves the socket API at [`socket_path`] (Linux and the BSDs: Explorer
/// and Finder have their own channels); a failure is only logged.
pub fn start(tx: &UnboundedSender<Event>, ui: &broadcast::Sender<UiEvent>) {
    if cfg!(any(windows, target_os = "macos")) {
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
    loop {
        for (text, directory) in out.drain(..) {
            if directory.is_some_and(|d| !monitored.contains(&d)) {
                continue;
            }
            log::debug!(target: LOG, "Sending SocketAPI message --> {text}");
            if write
                .write_all(format!("{text}\n").as_bytes())
                .await
                .is_err()
            {
                return;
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

/// `GET_STRINGS`' strings (Linux: title case).
pub const STRINGS: [(&str, &str); 7] = [
    ("SHARE_MENU_TITLE", "Share Options"),
    ("FILE_ACTIONS_MENU_TITLE", "File Actions"),
    ("FILE_ACTIVITY_MENU_TITLE", "Activity"),
    ("CONTEXT_MENU_TITLE", "nc-client"),
    (
        "COPY_PRIVATE_LINK_MENU_TITLE",
        "Copy Private Link to Clipboard",
    ),
    (
        "EMAIL_PRIVATE_LINK_MENU_TITLE",
        "Send Private Link by Email …",
    ),
    ("CONTEXT_MENU_ICON", "io.github.le_syl21.nc_client"),
];

/// Runs one command on the engine; [`Request::SocketApi`].
pub fn handle(fm: &mut FolderMan, command: &str, argument: &str, reply: oneshot::Sender<Response>) {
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
                            "line": format!("REGISTER_PATH:{}", without_trailing_slash(f.path())),
                            "directory": f.alias(),
                        })
                    })
                    .collect(),
            )
        }
        "_REGISTER_PATH" => match fm.folder(argument) {
            Some(f) => answer(vec![line(format!(
                "REGISTER_PATH:{}",
                without_trailing_slash(f.path())
            ))]),
            None => answer(Vec::new()),
        },
        "_UPDATE_VIEW" => {
            let Some(root) = local_path_of(fm, argument, "") else {
                return send(reply, answer(Vec::new()));
            };
            let status = status_string(fm, argument, "");
            answer(vec![
                pushed(format!("STATUS:{status}:{root}"), &directory_of(&root)),
                line(format!("UPDATE_VIEW:{root}")),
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
                format!("STATUS:{status}:{path}"),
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
                None => answer(vec![line(format!("STATUS:NOP:{argument}"))]),
                Some(data) => {
                    let local =
                        local_path_of(fm, &data.alias, &data.relative_path).unwrap_or_default();
                    let status = status_string(fm, &data.alias, &data.relative_path);
                    let mut v = answer(vec![line(format!("STATUS:{status}:{argument}"))]);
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
        let data = fm.file_data(files[0]);
        let folder = fm.folder(&alias);
        let record = data.as_ref().zip(folder).and_then(|(d, f)| {
            f.journal()
                .get_file_record(d.relative_path.as_bytes())
                .ok()
                .flatten()
        });
        let on_the_server = record.is_some();
        let encrypted = record
            .as_ref()
            .is_some_and(|r| r.is_e2e_encrypted() || !r.e2e_mangled_name.is_empty());
        let flags = if on_the_server && !encrypted {
            "::"
        } else {
            ":d:"
        };
        let local = folder
            .zip(data.as_ref())
            .map(|(f, d)| format!("{}{}", f.path(), d.relative_path))
            .unwrap_or_default();
        if !Path::new(&local).is_dir() {
            lines.push(line(format!("MENU_ITEM:ACTIVITY{flags}Activity")));
        }
        lines.push(line(format!(
            "MENU_ITEM:OPEN_PRIVATE_LINK{flags}Open in Browser"
        )));
        // sendSharingContextMenuOptions
        let caps = folder.map(|f| f.account().capabilities());
        let share_api = caps.as_ref().is_some_and(|c| c.share_api());
        if share_api {
            let share_flags = if on_the_server && !encrypted {
                "::"
            } else {
                ":d:"
            };
            let can_reshare = record.as_ref().is_none_or(|r| {
                r.remote_perm.is_null()
                    || r.remote_perm
                        .has_permission(nc_journal::remote_permissions::Permission::CanReshare)
            });
            if on_the_server && !can_reshare {
                let what = if record.as_ref().is_some_and(|r| r.is_directory()) {
                    "Resharing this folder is not allowed"
                } else {
                    "Resharing this file is not allowed"
                };
                lines.push(line(format!("MENU_ITEM:DISABLED:d:{what}")));
            } else {
                lines.push(line(format!("MENU_ITEM:SHARE{share_flags}Share Options")));
            }
            if !encrypted {
                lines.push(line(format!(
                    "MENU_ITEM:COPY_PRIVATE_LINK{share_flags}Copy Internal Link"
                )));
            }
        }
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
