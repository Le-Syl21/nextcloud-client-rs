// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! `ShellExtensionsServer` (v35.0.5): answers the cfapi shell extensions
//! of `nc_shellext.dll` (the custom states and the thumbnails of the files
//! of our folders) over [`nc_shellext::protocol`]. The requests go through
//! the event queue as [`Request::ShellCustomStates`] and
//! [`Request::ShellThumbnail`], which the control endpoint also takes.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use nc_journal::journal::SyncJournalDb;
use nc_journal::remote_permissions::{Permission, RemotePermissions};
use nc_shellext::protocol::{self, ShellRequest};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc::UnboundedSender, oneshot};

use crate::control::{Request, Response, error};
use crate::event::Event;
use crate::folder_man::FolderMan;

const LOG: &str = "nextcloud.gui.shellextensions.server";

/// `isSharedInvalidationInterval`: "2 minutes, so we don't make fetch
/// sharees requests too often".
pub const IS_SHARED_INVALIDATION_INTERVAL_MS: i64 = 2 * 60 * 1000;

/// The server's endpoint: the pipe of [`protocol::pipe_path`] on Windows;
/// elsewhere (tests) a socket next to the control socket.
#[cfg(windows)]
pub fn endpoint(_control_socket: &Path) -> PathBuf {
    let sid = nc_platform::cfapi::retrieve_windows_sid().unwrap_or_default();
    PathBuf::from(protocol::pipe_path(nc_shellext::APPLICATION, &sid))
}

/// Elsewhere, a socket next to the control endpoint, for the tests only:
/// [`start`] serves nothing outside Windows.
#[cfg(not(windows))]
pub fn endpoint(control_socket: &Path) -> PathBuf {
    control_socket.with_extension("shellext.sock")
}

/// Serves the shell extensions next to the control endpoint `control_socket`;
/// a failure is only logged (Explorer then shows no custom states or
/// thumbnails).
pub fn start(control_socket: &Path, tx: &UnboundedSender<Event>) {
    if !cfg!(windows) {
        return;
    }
    let path = endpoint(control_socket);
    if let Err(e) = serve(&path, tx.clone()) {
        log::warn!(target: LOG, "shell extensions server {}: {e}", path.display());
    }
}

/// Listens on `path`; each connection is one request and its reply.
pub fn serve(path: &Path, tx: UnboundedSender<Event>) -> std::io::Result<()> {
    let listener = crate::transport::bind(path)?;
    log::info!(target: LOG, "shell extensions server listening on {}", path.display());
    tokio::task::spawn_local(async move {
        loop {
            let Ok(mut stream) = listener.accept().await else {
                continue;
            };
            let tx = tx.clone();
            tokio::task::spawn_local(async move {
                let mut message = Vec::new();
                let mut chunk = [0u8; 4096];
                while !protocol::is_complete(&message) && message.len() < protocol::MAX_REQUEST {
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => message.extend_from_slice(&chunk[..n]),
                    }
                }
                let reply = match protocol::parse_request(&message) {
                    Some(request) => answer(request, &tx).await,
                    None => {
                        log::warn!(target: LOG, "Invalid message received from shell extension: {}", String::from_utf8_lossy(&message));
                        protocol::empty_reply()
                    }
                };
                let _ = stream.write_all(&reply).await;
                let _ = stream.flush().await;
            });
        }
    });
    Ok(())
}

async fn answer(request: ShellRequest, tx: &UnboundedSender<Event>) -> Vec<u8> {
    let request = match request {
        ShellRequest::CustomStates { path } => Request::ShellCustomStates { path },
        ShellRequest::Thumbnail {
            path,
            width,
            height,
        } => Request::ShellThumbnail {
            path,
            width,
            height,
        },
    };
    let (otx, orx) = oneshot::channel();
    if tx.send(Event::Control(request, otx)).is_err() {
        return protocol::empty_reply();
    }
    let Ok(v) = orx.await else {
        return protocol::empty_reply();
    };
    if v["ok"] != true {
        return protocol::empty_reply();
    }
    if let Some(states) = v["states"].as_array() {
        let has = |s: i64| states.iter().any(|v| v.as_i64() == Some(s));
        return protocol::custom_states_reply(
            has(protocol::STATE_LOCKED),
            has(protocol::STATE_SHARED),
        );
    }
    match v["thumbnail"]
        .as_str()
        .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
    {
        Some(image) => protocol::thumbnail_reply(&image),
        None => protocol::empty_reply(),
    }
}

type Reply = oneshot::Sender<Response>;

thread_local! {
    /// `_runningLsColJobsForPaths`: (folder, remote directory).
    static RUNNING: RefCell<HashSet<(String, String)>> = RefCell::new(HashSet::new());
}

fn states_of(journal: &SyncJournalDb, relative: &str) -> Option<Response> {
    let record = journal
        .get_file_record(relative.as_bytes())
        .ok()
        .flatten()
        .filter(|r| !r.path.is_empty())?;
    let mut states = Vec::new();
    if record.lockstate.locked {
        states.push(protocol::STATE_LOCKED);
    }
    if record.is_shared {
        states.push(protocol::STATE_SHARED);
    }
    Some(json!({"ok": true, "states": states}))
}

/// The folder of `path` and the path relative to it.
fn locate<'a>(fm: &'a FolderMan, path: &str) -> Option<(&'a crate::folder::Folder, String)> {
    let folder = fm.folder_for_path(path)?;
    let base = format!("{}/", folder.clean_path());
    let clean = nc_sync::touched_files::clean_path(path);
    let relative = clean.strip_prefix(&base)?.to_owned();
    (!relative.is_empty()).then_some((folder, relative))
}

/// `processCustomStateRequest`: the states from the journal; when the
/// share state is older than [`IS_SHARED_INVALIDATION_INTERVAL_MS`], after
/// a listing of the file's directory has refreshed it.
pub fn custom_states(fm: &FolderMan, path: &str, reply: Reply, interval_ms: i64) {
    let Some((folder, relative)) = locate(fm, path) else {
        return send(reply, error(format!("not in a folder: {path}")));
    };
    let journal = folder.journal().clone();
    let Some(record) = journal
        .get_file_record(relative.as_bytes())
        .ok()
        .flatten()
        .filter(|r| !r.path.is_empty())
    else {
        log::warn!(target: LOG, "Record not found in SyncJournal for: {relative}");
        return send(reply, error(format!("no record of {relative}")));
    };
    let fresh = nc_sync::item::current_msecs_since_epoch()
        - record.last_share_state_fetched_timestamp
        < interval_ms;
    // the server directory of the file: its parent, or "/" in the root
    let remote = format!("{}{}", folder.remote_path_trailing_slash(), relative);
    let mut parts: Vec<&str> = remote.split('/').filter(|p| !p.is_empty()).collect();
    let directory = if parts.len() > 1 {
        parts.pop();
        parts.join("/")
    } else {
        "/".to_owned()
    };
    let key = (folder.alias().to_owned(), directory.clone());
    if fresh || RUNNING.with(|r| r.borrow().contains(&key)) {
        if !fresh {
            log::info!(target: LOG, "LsColJob is already running for path: {directory}");
        }
        return send(
            reply,
            states_of(&journal, &relative).unwrap_or_else(|| error("no record")),
        );
    }
    RUNNING.with(|r| r.borrow_mut().insert(key.clone()));
    let account = folder.account().clone();
    let folder_remote = folder.remote_path_trailing_slash();
    tokio::task::spawn_local(async move {
        refresh_share_states(&account, &journal, &directory, &folder_remote).await;
        RUNNING.with(|r| r.borrow_mut().remove(&key));
        send(
            reply,
            states_of(&journal, &relative).unwrap_or_else(|| error("no record")),
        );
    });
}

/// The `LsColJob` of `processCustomStateRequest`: `share-types` and
/// `permissions` of the entries of `directory` into the journal.
async fn refresh_share_states(
    account: &Arc<nc_dav::Account>,
    journal: &SyncJournalDb,
    directory: &str,
    folder_remote: &str,
) {
    let properties = [
        "http://owncloud.org/ns:share-types",
        "http://owncloud.org/ns:permissions",
        "http://nextcloud.org/ns:is-mount-root",
    ];
    let target = nc_dav::Target::Dav(directory.to_owned());
    let listing = match nc_dav::jobs::ls_col(account, &target, &properties, &Default::default())
        .await
    {
        Ok((listing, _)) => listing,
        Err(reply) => {
            log::warn!(target: LOG, "LSCOL job error {} {}", reply.error_string(), reply.http_status);
            return;
        }
    };
    // `davPathRoot()`, with the path of the account URL
    let dav_root = account.dav_path_for("");
    let directory_path = account.dav_path_for(directory);
    for entry in listing.entries {
        let href = entry.href.trim_end_matches('/');
        if href == directory_path.trim_end_matches('/') {
            // the directory itself
            continue;
        }
        let Some(server_path) = href.strip_prefix(dav_root.trim_end_matches('/')) else {
            continue;
        };
        let server_path = server_path.trim_start_matches('/');
        // upstream uses the server path as the journal path, which only
        // holds for a folder synced from the server's root
        let Some(relative) = server_path.strip_prefix(folder_remote.trim_start_matches('/')) else {
            continue;
        };
        let Ok(Some(mut record)) = journal.get_file_record(relative.as_bytes()) else {
            continue;
        };
        let incoming = entry.properties.get("permissions").is_some_and(|p| {
            RemotePermissions::from_server_string(p).has_permission(Permission::IsShared)
        });
        let shared_by_me = entry
            .properties
            .get("share-types")
            .is_some_and(|s| !s.is_empty());
        record.shared_by_me = shared_by_me;
        record.is_shared = incoming || shared_by_me;
        record.last_share_state_fetched_timestamp = nc_sync::item::current_msecs_since_epoch();
        if let Err(e) = journal.set_file_record(&record) {
            log::warn!(target: LOG, "Could not set file record for path: {relative} ({e})");
            return;
        }
    }
}

/// `processThumbnailRequest`: the server's preview (`/index.php/core/preview`)
/// of a file, base64 in `thumbnail`.
pub fn thumbnail(fm: &FolderMan, path: &str, width: u32, height: u32, reply: Reply) {
    let Some((folder, relative)) = locate(fm, path) else {
        return send(reply, error(format!("not in a folder: {path}")));
    };
    let Some(record) = folder
        .journal()
        .get_file_record(relative.as_bytes())
        .ok()
        .flatten()
    else {
        return send(reply, error(format!("no record of {relative}")));
    };
    if width == 0 || height == 0 {
        return send(reply, error("no size"));
    }
    let account = folder.account().clone();
    let file_id = String::from_utf8_lossy(&record.file_id).into_owned();
    tokio::task::spawn_local(async move {
        let base = account
            .uri(&account.account_path_for("index.php/core/preview"))
            .map(|u| u.to_string())
            .unwrap_or_default();
        let url = format!("{base}?fileId={file_id}&x={width}&y={height}&a=true");
        let r = nc_dav::jobs::send(
            &account,
            http::Method::GET,
            &nc_dav::Target::Url(url),
            http::HeaderMap::new(),
            nc_dav::Body::empty(),
            &Default::default(),
        )
        .await;
        let response = if r.http_status == 200 && r.content_type().starts_with("image/") {
            json!({"ok": true, "thumbnail": base64::engine::general_purpose::STANDARD.encode(&r.body)})
        } else {
            error(format!(
                "no preview ({} {})",
                r.http_status,
                r.content_type()
            ))
        };
        send(reply, response);
    });
}

fn send(reply: Reply, response: Response) {
    let _ = reply.send(response);
}
