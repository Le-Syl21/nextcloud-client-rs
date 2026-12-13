// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! "Edit locally" (`nc://open/...` links of the server's web interface):
//! `EditLocallyVerificationJob`, `EditLocallyManager::editLocally` and
//! `EditLocallyJob` (`src/gui/editlocally*.cpp`).
//!
//! The engine runs the whole job; the GUI only parses the link, sends
//! [`Request::EditLocally`](crate::control::Request::EditLocally), then
//! opens the file and shows the notification of the answer. The answer
//! (sent when upstream calls `openFile()` or `showError`):
//!
//! - `{"ok": true, "path": <local file>, "file_name": ..., "lock": ...}`,
//!   where `lock` is absent (no lock asked: a folder, or the server has no
//!   locks) or `{"result": "already-locked" | "locked" | "failed",
//!   "minutes": <remaining, -1 without expiry>, "error": <message>}`;
//! - `{"ok": false, "error": <id>, "detail": <the file's path or a
//!   message>}`, the ids being those of [`ErrorKind`].
//!
//! The job's steps that wait for the server run as local tasks and post an
//! [`Event::EditLocally`]; the steps that wait for the folder's sync watch
//! its engine signals ([`FolderMan`] calls [`item_discovered`],
//! [`item_completed`] and [`sync_finished`]).
//!
//! Upstream waits forever when the sync ends without the file (a path the
//! server does not have, a sync that failed): the loading dialog then
//! stays. Here the job ends with [`ErrorKind::NotSynced`] then.

use std::sync::Arc;

use nc_dav::Account;
use nc_journal::remote_permissions::MountedPermissionAlgorithm;
use nc_sync::engine::SingleItemDiscoveryOptions;
use nc_sync::item::{Direction, Instruction, LockOwnerType, LockStatus, SyncFileItem};
use nc_sync::{SyncFileItemPtr, account_lock};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::control::Response;
use crate::event::{Event, FolderId};
use crate::folder_man::FolderMan;

const LOG: &str = "nextcloud.gui.editlocallyjob";

type Reply = oneshot::Sender<Response>;

/// Why a job failed (the `error` of the answer). The GUI shows the
/// upstream message of each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// "Could not validate the request to open a file from server." (the
    /// token, the path, the account or the server's check:
    /// `EditLocallyManager::verify` shows one message for all).
    Validate,
    /// "Could not find a file for local editing. Make sure it is not
    /// excluded via selective sync."
    NoFolder,
    /// "Could not find a file for local editing. Make sure its path is
    /// valid and it is synced locally."
    NotSynced,
    /// "Could not find a remote file info for local editing. Make sure its
    /// path is valid." (the `PROPFIND` of the parent folder failed).
    RemoteInfo,
    /// "Could not start editing locally." / "An error occurred during
    /// setup."
    Setup,
    /// "Could not start editing locally." / "An error occurred trying to
    /// synchronise the file to edit locally."
    Sync,
}

impl ErrorKind {
    pub fn id(self) -> &'static str {
        match self {
            Self::Validate => "validate",
            Self::NoFolder => "no-folder",
            Self::NotSynced => "not-synced",
            Self::RemoteInfo => "remote-info",
            Self::Setup => "setup",
            Self::Sync => "sync",
        }
    }
}

/// `EditLocallyVerificationJob::isTokenValid`: 128 ASCII letters or
/// digits.
pub fn is_token_valid(token: &str) -> bool {
    token.len() == 128 && token.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// `EditLocallyVerificationJob::isRelPathValid`: not empty, and canonical
/// once prefixed with a slash (no `..`, `.`, `//` nor trailing slash).
pub fn is_rel_path_valid(rel_path: &str) -> bool {
    if rel_path.is_empty() {
        return false;
    }
    let slash_prefixed = prefix_slash_to_path(rel_path);
    nc_platform::paths::clean_path(&slash_prefixed) == slash_prefixed
}

/// `prefixSlashToPath(path)`.
pub fn prefix_slash_to_path(path: &str) -> String {
    if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    }
}

/// `getRelativePathToRemoteRootForFile()`: `rel_path` (relative to the
/// user's root) made relative to the folder's remote path.
pub fn relative_path_to_remote_root(remote_path_trailing_slash: &str, rel_path: &str) -> String {
    if remote_path_trailing_slash.len() == 1 {
        return rel_path.to_owned();
    }
    let without_leading = remote_path_trailing_slash
        .strip_prefix('/')
        .unwrap_or(remote_path_trailing_slash);
    rel_path
        .strip_prefix(without_leading)
        .unwrap_or(rel_path)
        .to_owned()
}

/// `getRelativePathParent()`: the parent folder of the file inside the
/// sync folder, `/` for the folder's root (empty for an empty path).
pub fn relative_path_parent(relative_path_to_remote_root: &str) -> String {
    if relative_path_to_remote_root.is_empty() {
        return String::new();
    }
    match relative_path_to_remote_root.rsplit_once('/') {
        Some((parent, _)) => parent.to_owned(),
        None => "/".to_owned(),
    }
}

/// `fileLockTimeRemainingMinutes(lockTime, lockTimeOut)`: -1 for a lock
/// without expiry.
pub fn file_lock_time_remaining_minutes(lock_time: i64, lock_timeout: i64, now: i64) -> i64 {
    // lockTimeOut <= 0 means the lock has no expiry (infinite). The server uses -1 for
    // "never expires" and 0 is treated the same way by files_lock.
    if lock_timeout <= 0 {
        return -1;
    }
    let remaining = lock_time + lock_timeout - now;
    if remaining > 0 { remaining / 60 } else { 0 }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// The edit-locally steps that come back from a task.
pub enum Step {
    /// The server answered the token check (`EditLocallyVerificationJob`).
    Verified(Box<Job>, bool),
    /// The `LsColJob` of the file's parent folder finished: the parent's
    /// item, `None` when the listing failed.
    ParentListed(Box<Job>, Option<Option<Box<SyncFileItem>>>),
    /// `Account::setLockFileState` finished (`lockFileSuccess` /
    /// `lockFileError`).
    LockFinished(u64, Result<(), String>),
}

/// Where a job waits.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Stage {
    /// `startEditLocally` terminated the folder's running sync.
    SyncTerminated,
    /// The single-file sync runs; waiting for `itemDiscovered`.
    Discovering,
    /// Discovered with work to do; waiting for `itemCompleted`.
    Completing,
    /// `setLockFileState` runs.
    Locking,
    /// The single-file sync after the lock runs (`runSingleFileDiscovery`).
    LockSync,
}

/// One `EditLocallyJob`.
pub struct Job {
    id: u64,
    reply: Reply,
    account: Arc<Account>,
    user_id: String,
    rel_path: String,
    file_name: String,
    folder: Option<FolderId>,
    relative_path_to_remote_root: String,
    rel_path_parent: String,
    file_parent_item: Option<SyncFileItemPtr>,
    local_file_path: String,
    stage: Option<Stage>,
    should_schedule_folder_sync_after_file_is_opened: bool,
}

/// The jobs waiting for a folder (kept by [`FolderMan`]).
#[derive(Default)]
pub struct Jobs {
    next: u64,
    waiting: Vec<Job>,
}

fn fail(reply: Reply, kind: ErrorKind, detail: &str) {
    log::warn!(target: LOG, "edit locally failed: {} {detail}", kind.id());
    let _ = reply.send(json!({"ok": false, "error": kind.id(), "detail": detail}));
}

/// `EditLocallyManager::handleRequest` → `verify` →
/// `EditLocallyVerificationJob::start`.
pub fn start(fm: &mut FolderMan, user_id: &str, rel_path: &str, token: &str, reply: Reply) {
    // We check the input data locally first, without modifying any state or
    // showing any potentially misleading data to the user
    if !is_token_valid(token) {
        log::warn!(target: LOG, "Edit locally request is missing a valid token, will not open file. Token received was: {token}");
        return fail(reply, ErrorKind::Validate, "Invalid token received.");
    }
    if !is_rel_path_valid(rel_path) {
        log::warn!(target: LOG, "Provided relPath was: {rel_path} which is not canonical.");
        return fail(
            reply,
            ErrorKind::Validate,
            "Invalid file path was provided.",
        );
    }
    // AccountManager::accountFromUserId
    let Some(account) = fm
        .account_states()
        .map(|a| a.account())
        .find(|a| a.user_id_at_host_with_port() == user_id)
        .cloned()
    else {
        log::warn!(target: LOG, "No account found to edit file {rel_path} locally.");
        return fail(
            reply,
            ErrorKind::Validate,
            "Could not find an account for local editing.",
        );
    };
    let jobs = fm.edit_locally_jobs();
    jobs.next += 1;
    let job = Box::new(Job {
        id: jobs.next,
        reply,
        account: account.clone(),
        user_id: user_id.to_owned(),
        rel_path: rel_path.to_owned(),
        file_name: String::new(),
        folder: None,
        relative_path_to_remote_root: String::new(),
        rel_path_parent: String::new(),
        file_parent_item: None,
        local_file_path: String::new(),
        stage: None,
        should_schedule_folder_sync_after_file_is_opened: false,
    });
    let encoded_token = nc_dav::account::to_percent_encoding(token);
    let encoded_rel_path = nc_dav::account::to_percent_encoding(rel_path);
    let path = format!(
        "ocs/v2.php/apps/files/api/v1/openlocaleditor/{encoded_token}?path={}",
        prefix_slash_to_path(&encoded_rel_path)
    );
    let tx = fm.sender().clone();
    tokio::task::spawn_local(async move {
        let (_, _, r) = nc_dav::jobs::json_api_request(
            &account,
            http::Method::POST,
            &path,
            None,
            &Default::default(),
        )
        .await;
        // responseReceived(statusCode)
        let _ = tx.send(Event::EditLocally(Step::Verified(
            job,
            r.http_status == 200,
        )));
    });
}

/// Handles a step posted by a task.
pub fn handle(fm: &mut FolderMan, step: Step) {
    match step {
        Step::Verified(job, ok) => {
            if !ok {
                return fail(
                    job.reply,
                    ErrorKind::Validate,
                    "An error occurred trying to verify the request to edit locally.",
                );
            }
            log::debug!(target: LOG, "Starting to edit file locally {}", job.rel_path);
            start_setup(fm, *job);
        }
        Step::ParentListed(job, listed) => match listed {
            None => {
                log::warn!(target: LOG, "Could not proceed with setup as file PROPFIND job has failed.");
                let detail = job.rel_path.clone();
                fail(job.reply, ErrorKind::RemoteInfo, &detail);
            }
            Some(item) => {
                let mut job = *job;
                job.file_parent_item = item.map(|i| std::rc::Rc::new(std::cell::RefCell::new(*i)));
                proceed_with_setup(fm, job);
            }
        },
        Step::LockFinished(id, result) => {
            let Some(job) = take(fm, |j| j.id == id) else {
                return;
            };
            match result {
                // runSingleFileDiscovery
                Ok(()) => run_single_file_discovery(fm, job, Stage::LockSync),
                Err(message) => {
                    // fileLockError: upstream's title misses its .arg(_fileName)
                    log::warn!(target: LOG, "File lock failed, showing notification {} {message}", job.rel_path);
                    let lock = json!({"result": "failed", "error": message});
                    open_file(fm, job, Some(lock));
                }
            }
        }
    }
}

/// `startSetup()` and `findAfolderAndConstructPaths()`.
fn start_setup(fm: &mut FolderMan, mut job: Job) {
    job.file_name = job
        .rel_path
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_owned();
    let Some(alias) = find_folder_for_file(fm, &job.rel_path, &job.user_id) else {
        let detail = job.rel_path.clone();
        return fail(job.reply, ErrorKind::NoFolder, &detail);
    };
    let Some(folder) = fm.folder(&alias) else {
        return fail(job.reply, ErrorKind::Setup, "");
    };
    job.folder = Some(folder.id());
    job.relative_path_to_remote_root =
        relative_path_to_remote_root(&folder.remote_path_trailing_slash(), &job.rel_path);
    if job.relative_path_to_remote_root.is_empty() {
        let detail = job.rel_path.clone();
        return fail(job.reply, ErrorKind::NoFolder, &detail);
    }
    job.rel_path_parent = relative_path_parent(&job.relative_path_to_remote_root);
    if job.rel_path_parent == "/" {
        return proceed_with_setup(fm, job);
    }
    // fetchRemoteFileParentInfo
    let dir = nc_platform::paths::clean_path(&format!(
        "{}{}",
        folder.remote_path_trailing_slash(),
        job.rel_path_parent
    ));
    let remote_path_trailing_slash = folder.remote_path_trailing_slash();
    let tx = fm.sender().clone();
    tokio::task::spawn_local(async move {
        let props = [
            "resourcetype",
            "getlastmodified",
            "getetag",
            "http://owncloud.org/ns:size",
            "http://owncloud.org/ns:id",
            "http://owncloud.org/ns:permissions",
            "http://owncloud.org/ns:checksums",
            "http://nextcloud.org/ns:is-mount-root",
        ];
        let result = nc_dav::jobs::ls_col(
            &job.account,
            &nc_dav::jobs::Target::Dav(dir),
            &props,
            &Default::default(),
        )
        .await;
        let listed = match result {
            Ok((listing, _)) => {
                Some(parent_item(&job, &listing, &remote_path_trailing_slash).map(Box::new))
            }
            Err(r) => {
                log::warn!(target: LOG, "LSCOL job error {} {}", r.error_string(), r.http_status);
                None
            }
        };
        let _ = tx.send(Event::EditLocally(Step::ParentListed(
            Box::new(job),
            listed,
        )));
    });
}

/// `slotDirectoryListingIterated`: the first entry whose name ends with
/// the parent's path, made relative to the sync folder.
fn parent_item(
    job: &Job,
    listing: &nc_dav::xml::LsColListing,
    remote_path_trailing_slash: &str,
) -> Option<SyncFileItem> {
    let dav_path = job.account.dav_path();
    let entry = listing
        .entries
        .iter()
        .find(|e| e.href.ends_with(&job.rel_path_parent))?;
    // let's remove remote dav path and remote root from the beginning of the name
    let name = &entry.href;
    let without_dav = match name.find(&dav_path) {
        Some(i) => &name[i + dav_path.len()..],
        None => &name[dav_path.len().min(name.len())..],
    };
    let remote_without_leading = remote_path_trailing_slash
        .strip_prefix('/')
        .unwrap_or(remote_path_trailing_slash);
    let clean_name = without_dav
        .strip_prefix(remote_without_leading)
        .unwrap_or(without_dav);
    let algorithm = if job.account.server_has_mount_root_property() {
        MountedPermissionAlgorithm::UseMountRootProperty
    } else {
        MountedPermissionAlgorithm::WildGuessMountedSubProperty
    };
    let properties: std::collections::BTreeMap<String, String> = entry
        .properties
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    Some(SyncFileItem::from_properties(
        clean_name,
        &properties,
        algorithm,
    ))
}

/// `findFolderForFile(relPath, userId)`.
fn find_folder_for_file(fm: &FolderMan, rel_path: &str, user_id: &str) -> Option<String> {
    if rel_path.is_empty() {
        return None;
    }
    let folders = fm.map();
    // a file is on the first level of remote root, so, we just need a proper folder that points to a remote root
    if !rel_path.contains('/') {
        return folders
            .iter()
            .find(|(_, f)| {
                f.remote_path() == "/" && f.account().user_id_at_host_with_port() == user_id
            })
            .map(|(alias, _)| alias.clone());
    }
    let rel_path_with_slash = prefix_slash_to_path(rel_path);
    for (alias, folder) in folders {
        // make sure we properly handle folders with non-root(nested) remote paths
        if (folder.remote_path() != "/" && !rel_path_with_slash.starts_with(folder.remote_path()))
            || folder.account().user_id_at_host_with_port() != user_id
        {
            continue;
        }
        // As upstream, the selective sync list (relative to the folder) is
        // compared with the path relative to the user's root.
        let excluded = folder
            .journal()
            .get_selective_sync_list(nc_journal::journal::SelectiveSyncListType::BlackList)
            .unwrap_or_default();
        if excluded.iter().any(|e| rel_path.starts_with(e.as_str())) {
            continue;
        }
        return Some(alias.clone());
    }
    None
}

/// `isFileParentItemValid()`.
fn is_file_parent_item_valid(job: &Job) -> bool {
    job.file_parent_item
        .as_ref()
        .is_some_and(|i| !i.borrow().is_empty())
        || job.rel_path_parent == "/"
}

/// `proceedWithSetup()` and `startEditLocally()`.
fn proceed_with_setup(fm: &mut FolderMan, mut job: Job) {
    let Some(alias) = find_folder_for_file(fm, &job.rel_path, &job.user_id) else {
        let detail = job.rel_path.clone();
        return fail(job.reply, ErrorKind::NoFolder, &detail);
    };
    if !is_file_parent_item_valid(&job) {
        let detail = job.rel_path.clone();
        return fail(job.reply, ErrorKind::NotSynced, &detail);
    }
    let Some(folder) = fm.folder_mut(&alias) else {
        return fail(job.reply, ErrorKind::Setup, "");
    };
    job.folder = Some(folder.id());
    job.local_file_path = format!("{}{}", folder.path(), job.relative_path_to_remote_root);
    // startEditLocally
    if job.file_name.is_empty() || job.local_file_path.is_empty() {
        log::warn!(target: LOG, "Could not start to edit locally. fileName: {} localFilePath: {}", job.file_name, job.local_file_path);
        return fail(job.reply, ErrorKind::Setup, "");
    }
    if folder.is_sync_running() {
        // in case sync is already running - terminate it and start a new one
        folder.set_silence_errors_until_next_sync(true);
        folder.slot_terminate_sync();
        job.should_schedule_folder_sync_after_file_is_opened = true;
        job.stage = Some(Stage::SyncTerminated);
        fm.edit_locally_jobs().waiting.push(job);
        return;
    }
    start_sync_before_opening(fm, job);
}

/// `startSyncBeforeOpening()`.
fn start_sync_before_opening(fm: &mut FolderMan, job: Job) {
    if !erase_blacklist_record_for_item(fm, &job) {
        return fail(job.reply, ErrorKind::Sync, "");
    }
    if !check_if_file_parent_sync_is_needed(fm, &job) {
        return process_local_item(fm, job);
    }
    run_single_file_discovery(fm, job, Stage::Discovering);
}

/// `setSingleItemDiscoveryOptions` and `FolderMan::forceSyncForFolder`:
/// syncs the file alone, `stage` waiting for it.
fn run_single_file_discovery(fm: &mut FolderMan, mut job: Job, stage: Stage) {
    let Some(folder) = job.folder.and_then(|id| fm.folder_by_id_mut(id)) else {
        return fail(job.reply, ErrorKind::Sync, "");
    };
    let options = SingleItemDiscoveryOptions {
        discovery_path: job.rel_path_parent.clone(),
        file_path_relative: job.relative_path_to_remote_root.clone(),
        discovery_dir_item: job.file_parent_item.clone(),
    };
    folder.watch_discovered(&job.relative_path_to_remote_root, true);
    let alias = folder.alias().to_owned();
    match folder.sync_engine() {
        Some(engine) => engine.set_single_item_discovery_options(options),
        None => {
            // A sync started meanwhile: wait for its end, as startEditLocally.
            folder.set_silence_errors_until_next_sync(true);
            folder.slot_terminate_sync();
            job.should_schedule_folder_sync_after_file_is_opened = true;
            job.stage = Some(Stage::SyncTerminated);
            fm.edit_locally_jobs().waiting.push(job);
            return;
        }
    }
    job.stage = Some(stage);
    fm.edit_locally_jobs().waiting.push(job);
    fm.force_sync_for_folder(&alias);
}

/// `eraseBlacklistRecordForItem()`.
fn erase_blacklist_record_for_item(fm: &FolderMan, job: &Job) -> bool {
    let Some(folder) = job.folder.and_then(|id| fm.folder_by_id(id)) else {
        log::warn!(target: LOG, "_folderForFile or _fileParentItem is invalid!");
        return false;
    };
    if !is_file_parent_item_valid(job) {
        log::warn!(target: LOG, "_folderForFile or _fileParentItem is invalid!");
        return false;
    }
    let Some(parent) = &job.file_parent_item else {
        // the parent is the folder's root
        return true;
    };
    if folder.is_sync_running() {
        log::warn!(target: LOG, "_folderForFile is syncing");
        return false;
    }
    let file = parent.borrow().file.clone();
    if folder.journal().error_blacklist_entry(&file).is_valid() {
        folder.journal().wipe_error_blacklist_entry(&file);
    }
    true
}

/// `checkIfFileParentSyncIsNeeded()`.
fn check_if_file_parent_sync_is_needed(fm: &FolderMan, job: &Job) -> bool {
    if job.rel_path_parent == "/" {
        return true;
    }
    let Some(parent) = &job.file_parent_item else {
        return true;
    };
    if parent.borrow().is_empty() {
        return true;
    }
    let Some(folder) = job.folder.and_then(|id| fm.folder_by_id(id)) else {
        return true;
    };
    let journal = folder.journal();
    let mut p = parent.borrow_mut();
    let rec = journal
        .get_file_record(p.file.as_bytes())
        .ok()
        .flatten()
        .filter(|r| r.is_valid());
    match rec {
        None => {
            // we don't have this folder locally, so let's sync it
            p.direction = Direction::Down;
            p.instruction = Instruction::New;
        }
        Some(rec) if rec.etag != p.etag && rec.modtime != p.modtime => {
            // we just need to update metadata as the folder is already present locally
            p.direction = if rec.modtime < p.modtime {
                Direction::Down
            } else {
                Direction::Up
            };
            p.instruction = Instruction::UpdateMetadata;
        }
        Some(_) => {
            p.direction = Direction::Down;
            p.instruction = Instruction::UpdateMetadata;
            let file_rec = journal
                .get_file_record(job.relative_path_to_remote_root.as_bytes())
                .ok()
                .flatten();
            if file_rec.is_some_and(|r| r.is_valid()) {
                return false;
            }
        }
    }
    true
}

/// `processLocalItem()`.
fn process_local_item(fm: &mut FolderMan, job: Job) {
    let Some(folder) = job.folder.and_then(|id| fm.folder_by_id(id)) else {
        return fail(job.reply, ErrorKind::Setup, "");
    };
    let rec = folder
        .journal()
        .get_file_record(job.relative_path_to_remote_root.as_bytes())
        .ok()
        .flatten();
    // Do not lock if it is a directory or lock is not available on the server
    if rec.as_ref().is_some_and(|r| r.is_directory())
        || !job.account.capabilities().files_lock_available()
    {
        return open_file(fm, job, None);
    }
    let etag = rec.map_or(String::new(), |r| {
        String::from_utf8_lossy(&r.etag).into_owned()
    });
    lock_file(fm, job, &etag);
}

/// `lockFile(etag)`.
fn lock_file(fm: &mut FolderMan, mut job: Job, etag: &str) {
    let Some(folder) = job.folder.and_then(|id| fm.folder_by_id(id)) else {
        return fail(job.reply, ErrorKind::Setup, "");
    };
    let journal = folder.journal().clone();
    if account_lock::file_lock_status(&journal, &job.relative_path_to_remote_root)
        == LockStatus::LockedItem
    {
        // fileAlreadyLocked
        let rec = journal
            .get_file_record(job.relative_path_to_remote_root.as_bytes())
            .ok()
            .flatten()
            .unwrap_or_default();
        let minutes = file_lock_time_remaining_minutes(
            rec.lockstate.lock_time,
            rec.lockstate.lock_timeout,
            now_secs(),
        );
        let lock = json!({"result": "already-locked", "minutes": minutes});
        return open_file(fm, job, Some(lock));
    }
    // Upstream passes the path relative to the user's root; the folder's
    // own lock requests (and LockFileJob) use the server path.
    let remote_file_path = format!(
        "{}{}",
        folder.remote_path_trailing_slash(),
        job.relative_path_to_remote_root
    );
    let request = account_lock::set_lock_file_state(
        &job.account,
        &remote_file_path,
        &folder.remote_path_trailing_slash(),
        folder.path(),
        etag,
        &journal,
        LockStatus::LockedItem,
        LockOwnerType::TokenLock,
    );
    let Some(request) = request else {
        // A lock of this file is already being requested: open it.
        return open_file(fm, job, None);
    };
    job.stage = Some(Stage::Locking);
    let id = job.id;
    fm.edit_locally_jobs().waiting.push(job);
    let tx = fm.sender().clone();
    tokio::task::spawn_local(async move {
        let result = request.await;
        let _ = tx.send(Event::EditLocally(Step::LockFinished(id, result)));
    });
}

/// `openFile()` (the GUI opens it) and `fileLockProcedureComplete`.
fn open_file(fm: &mut FolderMan, job: Job, lock: Option<Value>) {
    if let Some(folder) = job.folder.and_then(|id| fm.folder_by_id(id)) {
        folder.watch_discovered(&job.relative_path_to_remote_root, false);
    }
    if job.local_file_path.is_empty() {
        log::warn!(target: LOG, "Could not edit locally. Invalid local file path.");
        return fail(job.reply, ErrorKind::Setup, "");
    }
    let mut answer = json!({
        "ok": true,
        "path": job.local_file_path,
        "file_name": job.file_name,
    });
    if let Some(lock) = lock {
        answer["lock"] = lock;
    }
    let _ = job.reply.send(answer);
    if job.should_schedule_folder_sync_after_file_is_opened
        && let Some(id) = job.folder
    {
        fm.schedule_folder(id);
    }
}

/// Takes the first waiting job matching `pred`.
fn take(fm: &mut FolderMan, pred: impl Fn(&Job) -> bool) -> Option<Job> {
    let jobs = fm.edit_locally_jobs();
    jobs.waiting.retain(|j| !j.reply.is_closed());
    let i = jobs.waiting.iter().position(pred)?;
    Some(jobs.waiting.remove(i))
}

fn is_waiting_for(job: &Job, folder: FolderId, file: &str, stages: &[Stage]) -> bool {
    job.folder == Some(folder)
        && job.relative_path_to_remote_root == file
        && job.stage.as_ref().is_some_and(|s| stages.contains(s))
}

/// `slotItemDiscovered` (and the lock's `syncEngineFileSlot`).
pub fn item_discovered(fm: &mut FolderMan, folder: FolderId, item: &SyncFileItemPtr) {
    let (file, instruction, locked) = {
        let i = item.borrow();
        (i.file.clone(), i.instruction, i.locked)
    };
    if let Some(job) = take(fm, |j| {
        is_waiting_for(j, folder, &file, &[Stage::LockSync]) && locked == LockStatus::LockedItem
    }) {
        return file_lock_success(fm, job, item);
    }
    let Some(mut job) = take(fm, |j| {
        is_waiting_for(j, folder, &file, &[Stage::Discovering])
    }) else {
        return;
    };
    if instruction == Instruction::None {
        // return early if the file is already in sync
        return process_local_item(fm, job);
    }
    // or connect to the SyncEngine::itemCompleted and wait till the file gets synced
    job.stage = Some(Stage::Completing);
    fm.edit_locally_jobs().waiting.push(job);
}

/// `slotItemCompleted` (and the lock's `syncEngineFileSlot`).
pub fn item_completed(fm: &mut FolderMan, folder: FolderId, item: &SyncFileItemPtr) {
    let (file, locked) = {
        let i = item.borrow();
        (i.file.clone(), i.locked)
    };
    if let Some(job) = take(fm, |j| {
        is_waiting_for(j, folder, &file, &[Stage::LockSync]) && locked == LockStatus::LockedItem
    }) {
        return file_lock_success(fm, job, item);
    }
    if let Some(job) = take(fm, |j| {
        is_waiting_for(j, folder, &file, &[Stage::Discovering, Stage::Completing])
    }) {
        process_local_item(fm, job);
    }
}

/// `fileLockSuccess(item)`.
fn file_lock_success(fm: &mut FolderMan, job: Job, item: &SyncFileItemPtr) {
    let (lock_time, lock_timeout) = {
        let i = item.borrow();
        (i.lock_time, i.lock_timeout)
    };
    let minutes = file_lock_time_remaining_minutes(lock_time, lock_timeout, now_secs());
    open_file(
        fm,
        job,
        Some(json!({"result": "locked", "minutes": minutes})),
    )
}

/// The folder's sync finished (`Folder::syncFinished`): a terminated sync
/// lets the job go on; a sync that ended without the file ends it.
pub fn sync_finished(fm: &mut FolderMan, folder: FolderId) {
    // The jobs whose sync this was, before the terminated ones start theirs.
    let syncing = fm.folder_by_id(folder).is_some_and(|f| f.is_sync_running());
    if !syncing {
        while let Some(job) = take(fm, |j| {
            j.folder == Some(folder)
                && matches!(j.stage, Some(Stage::Discovering | Stage::Completing))
        }) {
            // The sync ended without the file (upstream waits forever).
            let detail = job.rel_path.clone();
            if let Some(f) = fm.folder_by_id(folder) {
                f.watch_discovered(&job.relative_path_to_remote_root, false);
            }
            fail(job.reply, ErrorKind::NotSynced, &detail);
        }
        while let Some(job) = take(fm, |j| {
            j.folder == Some(folder) && j.stage == Some(Stage::LockSync)
        }) {
            // Locked, but the sync did not report the file: read the journal.
            let rec = fm.folder_by_id(folder).and_then(|f| {
                f.journal()
                    .get_file_record(job.relative_path_to_remote_root.as_bytes())
                    .ok()
                    .flatten()
            });
            let lock = rec.filter(|r| r.lockstate.locked).map(|r| {
                json!({"result": "locked", "minutes": file_lock_time_remaining_minutes(
                    r.lockstate.lock_time,
                    r.lockstate.lock_timeout,
                    now_secs(),
                )})
            });
            open_file(fm, job, lock);
        }
    }
    let mut terminated = Vec::new();
    while let Some(job) = take(fm, |j| {
        j.folder == Some(folder) && j.stage == Some(Stage::SyncTerminated)
    }) {
        terminated.push(job);
    }
    for job in terminated {
        start_sync_before_opening(fm, job);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_128_letters_or_digits() {
        assert!(is_token_valid(&"aZ09".repeat(32)));
        assert!(!is_token_valid(""));
        assert!(!is_token_valid(&"a".repeat(127)));
        assert!(!is_token_valid(&"a".repeat(129)));
        assert!(!is_token_valid(&format!("{}-", "a".repeat(127))));
        assert!(!is_token_valid(&format!("{}é", "a".repeat(126))));
    }

    #[test]
    fn relative_paths_must_be_canonical() {
        assert!(is_rel_path_valid("Photos/lovely.jpg"));
        assert!(is_rel_path_valid("/Photos/lovely.jpg"));
        assert!(is_rel_path_valid("file.txt"));
        assert!(!is_rel_path_valid(""));
        assert!(!is_rel_path_valid("../etc/passwd"));
        assert!(!is_rel_path_valid("Photos/../../x"));
        assert!(!is_rel_path_valid("Photos/./x"));
        assert!(!is_rel_path_valid("Photos//x"));
        assert!(!is_rel_path_valid("Photos/"));
    }

    #[test]
    fn paths_relative_to_the_sync_folder() {
        assert_eq!(
            relative_path_to_remote_root("/", "Docs/a.txt"),
            "Docs/a.txt"
        );
        assert_eq!(
            relative_path_to_remote_root("/Docs/", "Docs/a.txt"),
            "a.txt"
        );
        assert_eq!(
            relative_path_to_remote_root("/Docs/", "Docs/sub/a.txt"),
            "sub/a.txt"
        );
        assert_eq!(
            relative_path_to_remote_root("/Other/", "Docs/a.txt"),
            "Docs/a.txt"
        );
        assert_eq!(relative_path_parent("a.txt"), "/");
        assert_eq!(relative_path_parent("sub/a.txt"), "sub");
        assert_eq!(relative_path_parent("sub/deeper/a.txt"), "sub/deeper");
        assert_eq!(relative_path_parent(""), "");
    }

    #[test]
    fn remaining_lock_minutes() {
        assert_eq!(file_lock_time_remaining_minutes(1000, 0, 1000), -1);
        assert_eq!(file_lock_time_remaining_minutes(1000, -1, 1000), -1);
        assert_eq!(file_lock_time_remaining_minutes(1000, 1800, 1000), 30);
        assert_eq!(file_lock_time_remaining_minutes(1000, 1800, 1100), 28);
        assert_eq!(file_lock_time_remaining_minutes(1000, 1800, 5000), 0);
    }
}
