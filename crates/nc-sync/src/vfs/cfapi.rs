// SPDX-FileCopyrightText: 2020 Nextcloud GmbH and Nextcloud contributors
// SPDX-License-Identifier: GPL-2.0-or-later
//
// Port of upstream `src/libsync/vfs/cfapi/vfs_cfapi.{h,cpp}` and
// `hydrationjob.{h,cpp}` (nextcloud/desktop v34.0.5).

//! `VfsCfApi`: virtual files on the Windows Cloud Files API.
//!
//! A dehydrated file is a cloud placeholder (sparse, with the cloud reparse
//! tag); Windows calls the provider when a program opens it. Pin states
//! live in the file system (`CfSetPinState`), not in the journal. The Win32
//! layer is [`nc_platform::cfapi`].
//!
//! Upstream runs the callbacks' work on the GUI thread through queued
//! invocations and two local sockets per hydration. Here (docs/vfs-plan.md
//! D4) the callback thread does the journal work itself (the journal is
//! behind a mutex) and the hydration's GET runs on a dedicated thread with
//! its own event loop ([`hydration_spawn`]); the data reaches the callback
//! thread over a channel. The engine thread never waits for a callback.

use std::cell::RefCell;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};

use nc_dav::Account;
use nc_dav::client_status::ClientStatusReportingStatus;
use nc_dav::jobs::{JobOptions, Target};
use nc_journal::csync::{ItemType, JournalDbEncryptionStatus};
use nc_journal::journal::{SyncJournalDb, SyncJournalFileRecord};
use nc_journal::remote_permissions::{MountedPermissionAlgorithm, Permission};
use nc_platform::cfapi as cf;
use nc_platform::windows::attributes as attr;
use tokio_util::sync::CancellationToken;

use super::{
    AvailabilityError, AvailabilityRecursivity, AvailabilityResult, ConvertToPlaceholderResult,
    HydrationListener, HydrationSignal, PinState, StatData, UpdateMetadataTypes, Vfs,
    VfsItemAvailability, VfsMode, VfsSetupParams,
};
use crate::discovery::{RemoteInfo, property_map_to_remote_info};
use crate::filesystem::{self, FileStat};
use crate::item::{SyncFileItem, SyncFileItemPtr};
use crate::propagator::{EncryptedFileDevice, GetFileDevice, GetFileJob};
use crate::sync_file_status::SyncFileStatus;
use nc_e2ee::metadata::EncryptedFile;

const LOG: &str = "nextcloud.sync.vfs.cfapi";
const LOG_HYDRATION: &str = "nextcloud.sync.vfs.hydrationjob";
const LOG_ACCOUNT: &str = "nextcloud.sync.account";

fn to_cf(state: PinState) -> cf::PinState {
    match state {
        PinState::Inherited => cf::PinState::Inherited,
        PinState::AlwaysLocal => cf::PinState::AlwaysLocal,
        PinState::OnlineOnly => cf::PinState::OnlineOnly,
        PinState::Unspecified => cf::PinState::Unspecified,
        PinState::Excluded => cf::PinState::Excluded,
    }
}

fn from_cf(state: cf::PinState) -> PinState {
    match state {
        cf::PinState::Inherited => PinState::Inherited,
        cf::PinState::AlwaysLocal => PinState::AlwaysLocal,
        cf::PinState::OnlineOnly => PinState::OnlineOnly,
        cf::PinState::Unspecified => PinState::Unspecified,
        cf::PinState::Excluded => PinState::Excluded,
    }
}

fn placeholder_item(item: &SyncFileItem) -> cf::PlaceholderItem<'_> {
    cf::PlaceholderItem {
        modtime: item.modtime,
        size: item.size,
        file_id: &item.file_id,
        is_directory: item.is_directory(),
        is_virtual_directory: item.item_type == ItemType::VirtualDirectory,
        is_encrypted: item.is_encrypted(),
    }
}

/// `Utility::noLeadingSlashPath`.
fn no_leading_slash(path: &str) -> &str {
    path.strip_prefix('/').unwrap_or(path)
}

/// `Utility::trailingSlashPath`.
fn trailing_slash(path: &str) -> String {
    if path.ends_with('/') {
        path.to_owned()
    } else {
        format!("{path}/")
    }
}

// ---------------------------------------------------------------------------
// The hydration thread

type Task = Box<dyn FnOnce() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()>>> + Send>;

/// Runs `task` on the process-wide hydration thread: one thread with a
/// current-thread runtime and a `LocalSet`, started on first use and kept
/// for the life of the process, so the HTTP connections it opens stay
/// usable.
fn hydration_spawn(task: Task) {
    static SENDER: OnceLock<Mutex<tokio::sync::mpsc::UnboundedSender<Task>>> = OnceLock::new();
    let sender = SENDER.get_or_init(|| {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Task>();
        std::thread::Builder::new()
            .name("nc-hydration".to_owned())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        log::error!(target: LOG_HYDRATION, "Couldn't start the hydration runtime: {e}");
                        return;
                    }
                };
                let local = tokio::task::LocalSet::new();
                local.block_on(&rt, async move {
                    while let Some(task) = rx.recv().await {
                        tokio::task::spawn_local(task());
                    }
                });
            })
            .ok();
        Mutex::new(tx)
    });
    if let Ok(s) = sender.lock() {
        let _ = s.send(task);
    }
}

// ---------------------------------------------------------------------------
// HydrationJob

/// `HydrationJob::Status`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HydrationStatus {
    Success,
    Error,
    Cancelled,
}

/// The shared state of one `HydrationJob`.
#[derive(Debug)]
struct HydrationJob {
    request_id: String,
    folder_path: String,
    cancel: CancellationToken,
    events: Sender<cf::HydrationEvent>,
    state: Mutex<HydrationJobState>,
}

#[derive(Debug, Default)]
struct HydrationJobState {
    is_cancelled: bool,
    status: Option<HydrationStatus>,
    error_code: i32,
    status_code: i32,
    error_string: String,
}

/// The device of the hydration's GET: the data goes to the callback
/// thread (upstream's transfer data socket).
struct ChannelDevice {
    events: Sender<cf::HydrationEvent>,
    job: Arc<HydrationJob>,
}

impl GetFileDevice for ChannelDevice {
    fn write_data(&mut self, data: &[u8]) -> std::io::Result<()> {
        if self.job.state.lock().is_ok_and(|s| s.is_cancelled) {
            return Ok(());
        }
        let _ = self.events.send(cf::HydrationEvent::Data(data.to_vec()));
        Ok(())
    }

    fn reopen_truncated(&mut self) -> std::io::Result<()> {
        // No range is requested, so the server never ignores one.
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// The provider: what the callbacks reach

/// The callback side of a connected [`VfsCfApi`] (upstream's `VfsCfApi`
/// slots run by the callbacks, and `Account::listRemoteFolder`).
struct Provider {
    filesystem_path: String,
    remote_path: String,
    account: Option<Arc<Account>>,
    journal: Option<Arc<SyncJournalDb>>,
    hydration_jobs: Mutex<Vec<Arc<HydrationJob>>>,
    listener: Mutex<Option<HydrationListener>>,
}

impl std::fmt::Debug for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Provider")
            .field("filesystem_path", &self.filesystem_path)
            .field("remote_path", &self.remote_path)
            .finish_non_exhaustive()
    }
}

/// One entry of `listRemoteFolder` (`PlaceholderCreateInfo::fullPath` and
/// `parsedProperties`).
#[derive(Debug, Clone)]
struct ListedEntry {
    full_path: String,
    info: RemoteInfo,
}

impl Provider {
    fn emit(&self, signal: HydrationSignal) {
        let listener = self.listener.lock().ok().and_then(|l| l.clone());
        if let Some(listener) = listener {
            listener(signal);
        }
    }

    fn find_hydration_job(&self, request_id: &str) -> Option<Arc<HydrationJob>> {
        self.hydration_jobs
            .lock()
            .ok()?
            .iter()
            .find(|j| j.request_id == request_id)
            .cloned()
    }

    /// `HydrationJob::emitFinished` + `VfsCfApi::onHydrationJobFinished`.
    fn emit_finished(&self, job: &HydrationJob, status: HydrationStatus) {
        let error = {
            let Ok(mut state) = job.state.lock() else {
                return;
            };
            state.status = Some(status);
            (
                state.error_code,
                state.status_code,
                state.error_string.clone(),
            )
        };
        log::info!(target: LOG, "Hydration job finished {} {} {status:?}", job.request_id, job.folder_path);
        // hydrationRequestFinished
        let _ = job.events.send(cf::HydrationEvent::Finished);
        let (error_code, status_code, error_string) = error;
        if !error_string.is_empty() {
            if let Some(account) = &self.account {
                account.report_client_status(
                    ClientStatusReportingStatus::DownloadErrorVirtualFileHydrationFailure,
                );
            }
            self.emit(HydrationSignal::Failure {
                error_code,
                status_code,
                error_string,
                folder_path: job.folder_path.clone(),
            });
        }
    }

    /// `VfsCfApi::isDehydratedPlaceholder`.
    fn is_dehydrated_placeholder(path: &str) -> bool {
        cf::is_sparse_file(path)
    }

    /// `VfsCfApi::scheduleHydrationJob` + `HydrationJob::start` and its GET.
    fn schedule_hydration_job(
        self: &Arc<Self>,
        request_id: &str,
        folder_path: &str,
        record: &SyncJournalFileRecord,
    ) -> Option<Receiver<cf::HydrationEvent>> {
        let (Some(account), Ok(mut jobs)) = (self.account.clone(), self.hydration_jobs.lock())
        else {
            return None;
        };
        let job_already_scheduled = jobs
            .iter()
            .any(|j| j.request_id == request_id || j.folder_path == folder_path);
        if job_already_scheduled {
            log::warn!(target: LOG, "The OS submitted again a hydration request which is already on-going {request_id} {folder_path}");
            return None;
        }
        let begin = jobs.is_empty();
        let (tx, rx) = channel();
        let job = Arc::new(HydrationJob {
            request_id: request_id.to_owned(),
            folder_path: folder_path.to_owned(),
            cancel: CancellationToken::new(),
            events: tx,
            state: Mutex::new(HydrationJobState::default()),
        });
        jobs.push(job.clone());
        drop(jobs);
        if begin {
            self.emit(HydrationSignal::Begin);
        }

        let remote_sync_root_path = trailing_slash(no_leading_slash(&self.remote_path));
        let file_total_size = record.file_size;
        // setIsEncryptedFile(record.isE2eEncrypted()), setE2eMangledName
        let is_encrypted_file = record.is_e2e_encrypted();
        let e2e_mangled_name = String::from_utf8_lossy(&record.e2e_mangled_name).into_owned();
        let provider = self.clone();
        hydration_spawn(Box::new(move || {
            Box::pin(async move {
                let device = ChannelDevice {
                    events: job.events.clone(),
                    job: job.clone(),
                };
                // onNewConnection
                let (mut get, mut device): (GetFileJob, Box<dyn GetFileDevice>) =
                    if is_encrypted_file {
                        let Some(info) = provider
                            .handle_new_connection_for_encrypted_file(&job, &e2e_mangled_name)
                            .await
                        else {
                            provider.emit_finished(&job, HydrationStatus::Error);
                            return;
                        };
                        let get = GetFileJob::new(
                            Target::Dav(format!("{remote_sync_root_path}{e2e_mangled_name}")),
                            Default::default(),
                            b"",
                            0,
                        );
                        (get, Box::new(EncryptedFileDevice::new(device, &info)))
                    } else {
                        log::info!(target: LOG_HYDRATION, "Got new connection starting GETFileJob {} {}", job.request_id, job.folder_path);
                        let get = GetFileJob::new(
                            Target::Dav(format!("{remote_sync_root_path}{}", job.folder_path)),
                            Default::default(),
                            b"",
                            0,
                        );
                        (get, Box::new(device))
                    };
                if file_total_size >= 0 {
                    get.decompression_threshold_base = file_total_size;
                }
                get.cancel = Some(job.cancel.clone());
                let result = get.run(&account, device.as_mut(), &mut |_, _| {}).await;
                // onGetFinished
                let error_code = result.reply.error as i32;
                let status_code = i32::from(result.reply.http_status);
                let cancelled = {
                    let Ok(mut state) = job.state.lock() else {
                        return;
                    };
                    state.error_code = error_code;
                    state.status_code = status_code;
                    if error_code != 0 || (status_code != 200 && status_code != 204) {
                        state.error_string = result.reply.error_string();
                    }
                    if state.is_cancelled {
                        state.error_code = 0;
                        state.status_code = 0;
                        state.error_string.clear();
                    }
                    state.is_cancelled
                };
                if !result.reply.error_string().is_empty() && error_code != 0 {
                    log::info!(target: LOG_HYDRATION, "GETFileJob finished {} {} {error_code} {status_code} {}", job.request_id, job.folder_path, result.reply.error_string());
                } else {
                    log::info!(target: LOG_HYDRATION, "GETFileJob finished {} {}", job.request_id, job.folder_path);
                }
                if cancelled {
                    return;
                }
                if error_code != 0 {
                    provider.emit_finished(&job, HydrationStatus::Error);
                    return;
                }
                provider.emit_finished(&job, HydrationStatus::Success);
            })
        }));
        Some(rx)
    }

    /// `HydrationJob::handleNewConnectionForEncryptedFile` and
    /// `slotFetchMetadataJobFinished`: the metadata of the folder holding
    /// the file (keys from its top-level encrypted folder), then the
    /// file's entry. `None` fails the hydration.
    async fn handle_new_connection_for_encrypted_file(
        &self,
        job: &HydrationJob,
        e2e_mangled_name: &str,
    ) -> Option<EncryptedFile> {
        log::info!(target: LOG_HYDRATION, "Got new connection for encrypted file. Getting required info for decryption...");
        let (account, journal) = (self.account.as_ref()?, self.journal.as_ref()?);
        let remote_folder = &self.remote_path;
        let full_remote_path = format!(
            "{}{e2e_mangled_name}",
            trailing_slash(no_leading_slash(remote_folder))
        );
        let containing_folder_full_remote_path = full_remote_path
            .rfind('/')
            .map_or(full_remote_path.as_str(), |i| &full_remote_path[..i]);
        let rec = journal.get_root_e2e_folder_record(
            &crate::utility::full_remote_path_to_remote_sync_root_relative(
                containing_folder_full_remote_path,
                remote_folder,
            ),
        );
        let Ok(Some(rec)) = rec else {
            return None;
        };
        if !rec.is_valid() {
            return None;
        }
        // EncryptedFolderMetadataHandler::fetchMetadata(NonEmptyMetadata)
        let fetched = crate::e2ee::fetch_metadata(
            account,
            containing_folder_full_remote_path,
            remote_folder,
            &rec.path_str(),
            None,
            false,
        )
        .await;
        // slotFetchMetadataJobFinished
        let metadata = match fetched {
            Ok(f) => f.metadata,
            Err(e) => {
                log::error!(target: LOG_HYDRATION, "Failed to find encrypted metadata information of remote file {e2e_mangled_name} {}", e.message);
                return None;
            }
        };
        log::debug!(target: LOG_HYDRATION, "Metadata Received reading {e2e_mangled_name}");
        let encrypted_file_exact_name = e2e_mangled_name.rsplit('/').next().unwrap_or_default();
        let found = metadata
            .files()
            .iter()
            .find(|f| f.encrypted_filename == encrypted_file_exact_name)
            .cloned();
        match &found {
            Some(_) => {
                log::debug!(target: LOG_HYDRATION, "Found matching encrypted metadata for file, starting download {} {}", job.request_id, job.folder_path);
            }
            None => {
                // Upstream starts nothing then and the request waits for
                // Windows' timeout; it fails at once here.
                log::error!(target: LOG_HYDRATION, "Failed to find encrypted metadata information of a remote file {e2e_mangled_name}");
            }
        }
        found
    }

    /// `HydrationJob::finalize`.
    fn finalize_job(&self, job: &HydrationJob) {
        let Some(journal) = &self.journal else {
            return;
        };
        // Mark the file as hydrated in the sync journal
        let record = match journal.get_file_record(job.folder_path.as_bytes()) {
            Ok(Some(r)) if r.is_valid() => r,
            Ok(_) => {
                log::warn!(target: LOG_HYDRATION, "Couldn't find record to update after hydration {} {}", job.request_id, job.folder_path);
                return;
            }
            Err(_) => {
                log::warn!(target: LOG_HYDRATION, "could not get file from local DB {}", job.folder_path);
                return;
            }
        };
        let (is_cancelled, status) = match job.state.lock() {
            Ok(s) => (s.is_cancelled, s.status),
            Err(_) => return,
        };
        let local = format!("{}{}", self.filesystem_path, job.folder_path);
        if is_cancelled {
            // Remove placeholder file because there might be already pumped
            // some data into it
            let _ = std::fs::remove_file(&local);
            // Create a new placeholder file
            let item = SyncFileItem::from_sync_journal_file_record(&record);
            let _ = cf::create_placeholder_info(&local, item.modtime, item.size, &item.file_id);
            return;
        }
        let mut record = record;
        record.item_type = match status {
            Some(HydrationStatus::Success) => ItemType::File,
            // Upstream leaves the type alone for a job that never finished;
            // it cannot happen here: finalize comes after Finished.
            Some(HydrationStatus::Error | HydrationStatus::Cancelled) | None => {
                ItemType::VirtualFile
            }
        };
        // store the actual size of a file that has been decrypted as we will need its actual size when dehydrating it if requested
        record.file_size = filesystem::get_size(&local);
        if let Err(e) = journal.set_file_record(&record) {
            log::warn!(target: LOG_HYDRATION, "Error when setting the file record to the database {} {e}", record.path_str());
        }
    }
}

impl cf::CfCallbacks for Provider {
    type Entry = ListedEntry;

    /// `VfsCfApi::requestHydration`.
    fn request_hydration(
        &self,
        request_id: &str,
        path: &str,
    ) -> Option<Receiver<cf::HydrationEvent>> {
        log::info!(target: LOG, "Received request to hydrate {path} {request_id}");
        let root = &self.filesystem_path;
        debug_assert!(path.starts_with(root.as_str()));
        let relative_path = path.get(root.len()..).unwrap_or_default().to_owned();
        let journal = self.journal.as_ref()?;
        // Set in the database that we should download the file
        let mut record = match journal.get_file_record(relative_path.as_bytes()) {
            Ok(Some(r)) if r.is_valid() => r,
            _ => {
                log::info!(target: LOG, "Couldn't hydrate, did not find file in db");
                return None;
            }
        };
        let mut is_not_virtual_file_failure = false;
        if !record.is_virtual_file() {
            if Self::is_dehydrated_placeholder(path) {
                log::warn!(target: LOG, "Hydration requested for a placeholder file not marked as virtual in local DB. Attempting to fix it...");
                record.item_type = ItemType::VirtualFileDownload;
                is_not_virtual_file_failure = journal.set_file_record(&record).is_err();
            } else {
                is_not_virtual_file_failure = true;
            }
        }
        if is_not_virtual_file_failure {
            log::warn!(target: LOG, "Couldn't hydrate, the file is not virtual");
            return None;
        }
        // All good, let's hydrate now
        // `self` is behind the connection's `Arc`; the jobs need their own.
        let this = self.self_arc()?;
        this.schedule_hydration_job(request_id, &relative_path, &record)
    }

    /// `VfsCfApi::cancelHydration` + `HydrationJob::cancel`.
    fn cancel_hydration(&self, request_id: &str, _path: &str) {
        // Find matching hydration job for request id
        let Some(job) = self.find_hydration_job(request_id) else {
            return;
        };
        log::info!(target: LOG, "Cancel hydration");
        if let Ok(mut state) = job.state.lock() {
            state.is_cancelled = true;
        }
        job.cancel.cancel();
        let _ = job.events.send(cf::HydrationEvent::Cancelled);
        self.emit_finished(&job, HydrationStatus::Cancelled);
    }

    /// `VfsCfApi::finalizeHydrationJob`.
    fn finalize_hydration(&self, request_id: &str) -> bool {
        log::debug!(target: LOG, "Finalize hydration job {request_id}");
        // Find matching hydration job for request id
        let Some(job) = self.find_hydration_job(request_id) else {
            return false;
        };
        self.finalize_job(&job);
        let now_empty = match self.hydration_jobs.lock() {
            Ok(mut jobs) => {
                jobs.retain(|j| !Arc::ptr_eq(j, &job));
                jobs.is_empty()
            }
            Err(_) => false,
        };
        if now_empty {
            self.emit(HydrationSignal::Done);
        }
        job.state
            .lock()
            .is_ok_and(|s| s.status == Some(HydrationStatus::Success))
    }

    fn root_paths(&self) -> (String, String) {
        (self.filesystem_path.clone(), self.remote_path.clone())
    }

    /// `Account::listRemoteFolder` (`account.cpp:1233-1319`).
    fn list_remote_folder(
        &self,
        remote_sync_root_path: &str,
        sub_path: &str,
    ) -> Vec<cf::NewPlaceholder<ListedEntry>> {
        log::info!(target: LOG_ACCOUNT, "ls col job requested for {sub_path}");
        let (Some(account), Some(journal)) = (self.account.clone(), self.journal.clone()) else {
            return Vec::new();
        };
        let base_remote_path = trailing_slash(no_leading_slash(remote_sync_root_path));
        let sync_root_path = sub_path
            .strip_prefix(base_remote_path.as_str())
            .unwrap_or(sub_path)
            .to_owned();
        let sub_path = sub_path.to_owned();
        let (tx, rx) = channel();
        hydration_spawn(Box::new(move || {
            Box::pin(async move {
                let props = nc_dav::jobs::default_lscol_properties(false, &account);
                let result = nc_dav::jobs::ls_col(
                    &account,
                    &Target::Dav(sub_path.clone()),
                    &props,
                    &JobOptions::default(),
                )
                .await;
                let algorithm = if account.server_has_mount_root_property() {
                    MountedPermissionAlgorithm::UseMountRootProperty
                } else {
                    MountedPermissionAlgorithm::WildGuessMountedSubProperty
                };
                let listing = match result {
                    Ok((listing, _)) => {
                        log::info!(target: LOG_ACCOUNT, "ls col job {sub_path} finished");
                        listing
                    }
                    Err(reply) => {
                        log::warn!(target: LOG_ACCOUNT, "ls col job {sub_path} error {}", reply.error_string());
                        let _ = tx.send(Vec::new());
                        return;
                    }
                };
                let mut out = Vec::new();
                for entry in listing.entries.iter().skip(1) {
                    let complete_dav_path = &entry.href;
                    log::info!(target: LOG_ACCOUNT, "ls col job {sync_root_path} new file {complete_dav_path} {}", entry.properties.len());
                    let item_file_name =
                        &complete_dav_path[complete_dav_path.rfind('/').map_or(0, |i| i + 1)..];
                    let absolute_item_path_name = if sync_root_path.is_empty() {
                        item_file_name.to_owned()
                    } else {
                        format!("{}/{item_file_name}", sync_root_path.trim_end_matches('/'))
                    };
                    if matches!(journal.get_file_record(absolute_item_path_name.as_bytes()), Ok(Some(r)) if r.is_valid())
                    {
                        log::warn!(target: LOG_ACCOUNT, "skip existing item {absolute_item_path_name}");
                        continue;
                    }
                    let mut info = RemoteInfo {
                        valid: true,
                        name: item_file_name.to_owned(),
                        size: -1,
                        ..RemoteInfo::default()
                    };
                    property_map_to_remote_info(&entry.properties, algorithm, &mut info);
                    if info.is_directory {
                        info.size = 0;
                    }
                    if !info.remote_perm.is_null()
                        && !info.remote_perm.has_permission(Permission::CanRead)
                    {
                        log::warn!(target: LOG_ACCOUNT, "skip non-readable item {absolute_item_path_name}");
                        continue;
                    }
                    // Deviation: upstream lists end-to-end encrypted items here
                    // too, so a folder browsed before the first sync gets
                    // placeholders under their mangled names with the
                    // encrypted size; hydrating one then leaves a file 16
                    // bytes too long. They are left to the sync engine,
                    // which creates them with their real names and sizes.
                    if info.is_e2e_encrypted() {
                        log::warn!(target: LOG_ACCOUNT, "skip end-to-end encrypted item {absolute_item_path_name}");
                        continue;
                    }
                    out.push(cf::NewPlaceholder {
                        name: item_file_name.to_owned(),
                        file_id: info.file_id.clone(),
                        size: info.size,
                        modtime: info.modtime,
                        is_directory: info.is_directory,
                        creation_status: cf::VirtualItemCreationStatus::Unknown,
                        data: ListedEntry {
                            full_path: absolute_item_path_name,
                            info,
                        },
                    });
                }
                let _ = tx.send(out);
            })
        }));
        rx.recv().unwrap_or_default()
    }

    /// `VfsCfApi::finalizeNewPlaceholders` (`vfs_cfapi.cpp:533-607`).
    fn finalize_new_placeholders(
        &self,
        new_entries: &[cf::NewPlaceholder<ListedEntry>],
        path_string: &str,
    ) -> bool {
        let Some(journal) = &self.journal else {
            return false;
        };
        for entry_info in new_entries {
            let full_path = &entry_info.data.full_path;
            if matches!(
                entry_info.creation_status,
                cf::VirtualItemCreationStatus::Error | cf::VirtualItemCreationStatus::Unknown
            ) {
                log::warn!(target: LOG, "do not create DB record for virtual item not created {full_path}");
                continue;
            }
            let p = &entry_info.data.info;
            let mut record = SyncJournalFileRecord {
                checksum_header: p.checksum_header.clone(),
                file_id: p.file_id.clone(),
                file_size: p.size,
                path: full_path.as_bytes().to_vec(),
                remote_perm: p.remote_perm,
                modtime: p.modtime,
                is_shared: p.remote_perm.has_permission(Permission::IsShared) || p.shared_by_me,
                shared_by_me: p.shared_by_me,
                last_share_state_fetched_timestamp: jiff::Timestamp::now().as_millisecond(),
                item_type: if p.is_directory {
                    ItemType::VirtualDirectory
                } else if filesystem::is_exclude_file(full_path) {
                    ItemType::VirtualFileDownload
                } else {
                    ItemType::VirtualFile
                },
                etag: p.etag.clone(),
                // `static_cast<SyncJournalFileRecord::EncryptionStatus>(
                // SyncFileItem::EncryptionStatus::EncryptedMigratedV2_0)`:
                // upstream casts the item enum (3) to the journal enum, where
                // 3 is EncryptedMigratedV1_2.
                e2e_encryption_status: if p.is_e2e_encrypted() {
                    JournalDbEncryptionStatus::from_db(3)
                } else {
                    JournalDbEncryptionStatus::NotEncrypted
                },
                is_live_photo: p.is_live_photo,
                live_photo_file: p.live_photo_file.clone(),
                ..SyncJournalFileRecord::default()
            };
            record.lockstate.locked = p.locked == crate::item::LockStatus::LockedItem;
            record.lockstate.lock_owner_display_name = p.lock_owner_display_name.clone();
            record.lockstate.lock_owner_id = p.lock_owner_id.clone();
            record.lockstate.lock_owner_type = p.lock_owner_type as i64;
            record.lockstate.lock_editor_app = p.lock_editor_app.clone();
            record.lockstate.lock_time = p.lock_time;
            record.lockstate.lock_timeout = p.lock_timeout;
            record.lockstate.lock_token = p.lock_token.clone();
            record.folder_quota.bytes_used = p.folder_quota.bytes_used;
            record.folder_quota.bytes_available = p.folder_quota.bytes_available;
            match filesystem::get_inode(&format!("{}{full_path}", self.filesystem_path)) {
                Some(inode) => record.inode = inode,
                None => {
                    log::warn!(target: LOG, "Impossible to query inode for file {full_path}")
                }
            }
            if journal.set_file_record(&record).is_err() {
                log::warn!(target: LOG, "failed: failed to update db record for {path_string}");
                return false;
            }
        }
        let mut folder_record = match journal.get_file_record(path_string.as_bytes()) {
            Ok(Some(r)) if r.is_valid() => r,
            _ => {
                log::warn!(target: LOG, "failed: no valid db record for {path_string}");
                return false;
            }
        };
        folder_record.item_type = ItemType::Directory;
        if journal.set_file_record(&folder_record).is_err() {
            log::warn!(target: LOG, "failed: failed to update db record for {path_string}");
            return false;
        }
        log::info!(target: LOG, "update folder on-demand DB record succeeded {path_string}");
        true
    }
}

/// The `Arc` of each provider, so a callback (which only gets `&Provider`)
/// can start a hydration job that outlives it.
static PROVIDERS: Mutex<Vec<std::sync::Weak<Provider>>> = Mutex::new(Vec::new());

impl Provider {
    fn self_arc(&self) -> Option<Arc<Provider>> {
        let mut providers = PROVIDERS.lock().ok()?;
        providers.retain(|w| w.strong_count() > 0);
        providers
            .iter()
            .filter_map(std::sync::Weak::upgrade)
            .find(|p| std::ptr::eq(Arc::as_ptr(p), self))
    }
}

// ---------------------------------------------------------------------------
// VfsCfApi

/// `VfsCfApi`.
#[derive(Default)]
pub struct VfsCfApi {
    setup_params: RefCell<VfsSetupParams>,
    provider: RefCell<Option<Arc<Provider>>>,
    connection: RefCell<Option<cf::Connection<Provider>>>,
    listener: RefCell<Option<HydrationListener>>,
}

impl std::fmt::Debug for VfsCfApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VfsCfApi")
            .field("setup_params", &self.setup_params)
            .finish_non_exhaustive()
    }
}

/// `HydratationAndPinStates` of `computeRecursiveHydrationAndPinStates`.
#[derive(Clone, Copy, Debug, Default)]
struct HydrationAndPinStates {
    pin_state: Option<PinState>,
    has_hydrated: bool,
    has_dehydrated: bool,
}

impl VfsCfApi {
    pub fn new() -> Self {
        Self::default()
    }

    fn filesystem_path(&self) -> String {
        self.setup_params.borrow().filesystem_path.clone()
    }

    /// `QDir::toNativeSeparators(params().filesystemPath)`.
    fn native_root(&self) -> String {
        self.filesystem_path().replace('/', "\\")
    }

    fn account_display_name(&self) -> String {
        self.setup_params
            .borrow()
            .account
            .as_ref()
            .map(|a| a.display_name())
            .unwrap_or_default()
    }

    /// `setPinStateLocal`.
    fn set_pin_state_local(local_path: &str, state: PinState) -> bool {
        cf::set_pin_state(local_path, to_cf(state), cf::SetPinRecurseMode::Recurse).is_ok()
    }

    /// `pinStateLocal`.
    fn pin_state_local(local_path: &str) -> Option<PinState> {
        match cf::find_placeholder_info(local_path) {
            Some(info) => Some(from_cf(info.pin_state)),
            None => {
                log::debug!(target: LOG, "Couldn't find pin state for regular non-placeholder file {local_path}");
                None
            }
        }
    }

    /// `computeRecursiveHydrationAndPinStates` (`vfs_cfapi.cpp:609-658`).
    fn compute_recursive_hydration_and_pin_states(
        &self,
        folder_path: &str,
        base_pin_state: Option<PinState>,
    ) -> HydrationAndPinStates {
        debug_assert!(!folder_path.ends_with('/'));
        let full_path = format!("{}{folder_path}", self.filesystem_path());
        let Some(attrs) = nc_platform::windows::file_info(&full_path)
            .ok()
            .map(|i| i.attributes)
        else {
            return HydrationAndPinStates::default();
        };
        let effective_pin = self.pin_state(folder_path);
        let pin_result = match (effective_pin, base_pin_state) {
            (None, None) => None,
            (Some(e), Some(b)) if e == b => Some(e),
            _ => Some(PinState::Inherited),
        };
        if attrs & attr::DIRECTORY != 0 {
            let mut current = HydrationAndPinStates {
                pin_state: pin_result,
                ..HydrationAndPinStates::default()
            };
            // `QDir::entryList()`: the default filter leaves out hidden
            // entries.
            let children = nc_platform::windows::find_directory(&full_path).unwrap_or_default();
            for child in children {
                let Ok(name) = child.name else {
                    continue;
                };
                if child.attributes & attr::HIDDEN != 0 {
                    continue;
                }
                // if the folderPath.isEmpty() we don't want to end up having path "/example.file" because this will lead to double slash later, when appending to "SyncFolder/"
                let path = if folder_path.is_empty() {
                    name
                } else {
                    format!("{folder_path}/{name}")
                };
                let states =
                    self.compute_recursive_hydration_and_pin_states(&path, current.pin_state);
                current = HydrationAndPinStates {
                    pin_state: states.pin_state,
                    has_hydrated: states.has_hydrated || current.has_hydrated,
                    has_dehydrated: states.has_dehydrated || current.has_dehydrated,
                };
            }
            current
        } else {
            // file case
            let is_dehydrated = self.is_dehydrated_placeholder(&full_path);
            HydrationAndPinStates {
                pin_state: pin_result,
                has_hydrated: !is_dehydrated,
                has_dehydrated: is_dehydrated,
            }
        }
    }
}

/// Our shell extension classes (`CFAPI_SHELLEXT_*`).
fn shell_extension_classes() -> cf::ShellExtensionClasses {
    cf::ShellExtensionClasses {
        app_id: nc_shellext::APPID.to_owned(),
        app_id_name: "nc-client shell extensions".to_owned(),
        classes: vec![
            (
                "nc-client thumbnail handler".to_owned(),
                nc_shellext::THUMBNAIL_HANDLER_CLSID.to_owned(),
            ),
            (
                "nc-client custom state handler".to_owned(),
                nc_shellext::CUSTOM_STATE_HANDLER_CLSID.to_owned(),
            ),
        ],
    }
}

/// `cfapi::registerShellExtension`: "assume CFAPI_SHELL_EXTENSIONS_LIB_NAME
/// is always in the same folder as the main executable".
fn register_shell_extension() -> bool {
    let Some(dll) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join(nc_shellext::DLL_NAME)))
    else {
        return false;
    };
    if !dll.is_file() {
        log::warn!(target: LOG, "Register CfAPI shell extensions failed. Dll does not exist in {}", dll.parent().map(|d| d.display().to_string()).unwrap_or_default());
        return false;
    }
    cf::register_shell_extension(&shell_extension_classes(), &dll.to_string_lossy())
}

impl Vfs for VfsCfApi {
    fn mode(&self) -> VfsMode {
        VfsMode::WindowsCfApi
    }

    fn file_suffix(&self) -> &str {
        ""
    }

    fn params(&self) -> VfsSetupParams {
        self.setup_params.borrow().clone()
    }

    /// `start(params)` + `startImpl` (`vfs_cfapi.cpp:127-145`): the shell
    /// extension DLL is registered when it is next to the executable.
    fn start(&self, params: VfsSetupParams) {
        *self.setup_params.borrow_mut() = params.clone();
        let local_path = self.native_root();
        let shell_extension_clsids = register_shell_extension().then(|| {
            (
                nc_shellext::CUSTOM_STATE_HANDLER_CLSID.to_owned(),
                nc_shellext::THUMBNAIL_HANDLER_CLSID.to_owned(),
            )
        });
        let registration = cf::SyncRootRegistration {
            provider_name: params.provider_name.clone(),
            provider_version: params.provider_version.clone(),
            folder_alias: params.alias.clone(),
            navigation_pane_clsid: params.navigation_pane_clsid.clone(),
            display_name: params.display_name.clone(),
            account_display_name: self.account_display_name(),
            flags: cf::SYNC_ROOT_FLAGS_FULL,
            icon_resource: None,
            shell_extension_clsids,
        };
        if let Err(e) = cf::register_sync_root(&local_path, &registration) {
            log::error!(target: LOG, "Initialization failed, couldn't register sync root: {e}");
            return;
        }
        let provider = Arc::new(Provider {
            filesystem_path: params.filesystem_path.clone(),
            remote_path: params.remote_path.clone(),
            account: params.account.clone(),
            journal: params.journal.clone(),
            hydration_jobs: Mutex::new(Vec::new()),
            listener: Mutex::new(self.listener.borrow().clone()),
        });
        if let Ok(mut providers) = PROVIDERS.lock() {
            providers.push(Arc::downgrade(&provider));
        }
        match cf::connect_sync_root(&local_path, provider.clone()) {
            Ok(connection) => {
                *self.connection.borrow_mut() = Some(connection);
                *self.provider.borrow_mut() = Some(provider);
            }
            Err(e) => {
                log::error!(target: LOG, "Initialization failed, couldn't connect sync root: {e}");
            }
        }
    }

    /// `vfs_cfapi.cpp:147-155`.
    fn stop(&self) {
        if let Some(connection) = self.connection.borrow_mut().take()
            && let Err(e) = connection.disconnect()
        {
            log::error!(target: LOG, "Disconnect failed for {} : {e}", self.native_root());
        }
    }

    /// `vfs_cfapi.cpp:157-168`.
    fn unregister_folder(&self) {
        let local_path = self.native_root();
        let provider_name = self.setup_params.borrow().provider_name.clone();
        let account = self.account_display_name();
        if let Err(e) = cf::unregister_sync_root(&local_path, &provider_name, &account) {
            log::error!(target: LOG, "Unregistration failed for {local_path} : {e}");
        }
        if !cf::is_any_sync_root(&provider_name, &account) {
            cf::unregister_shell_extensions(&shell_extension_classes());
        }
    }

    fn socket_api_pin_state_actions_shown(&self) -> bool {
        true
    }

    fn is_hydrating(&self) -> bool {
        self.provider
            .borrow()
            .as_ref()
            .is_some_and(|p| p.hydration_jobs.lock().is_ok_and(|j| !j.is_empty()))
    }

    /// `vfs_cfapi.cpp:180-195`.
    fn update_metadata(
        &self,
        sync_item: &SyncFileItem,
        file_path: &str,
        replaces_file: &str,
    ) -> Result<ConvertToPlaceholderResult, String> {
        if sync_item.item_type == ItemType::VirtualFileDehydration {
            cf::dehydrate_placeholder(
                file_path,
                sync_item.modtime,
                sync_item.size,
                &sync_item.file_id,
            )?;
        } else if cf::find_placeholder_info(file_path).is_some() {
            cf::update_placeholder_info(file_path, &placeholder_item(sync_item), replaces_file)?;
        } else {
            cf::convert_to_placeholder(file_path, &placeholder_item(sync_item), replaces_file)?;
        }
        Ok(ConvertToPlaceholderResult::Ok)
    }

    fn update_placeholder_mark_in_sync(
        &self,
        file_path: &str,
        item: &SyncFileItem,
    ) -> Result<ConvertToPlaceholderResult, String> {
        cf::update_placeholder_mark_in_sync(file_path, &placeholder_item(item), "")?;
        Ok(ConvertToPlaceholderResult::Ok)
    }

    fn is_place_holder_in_sync(&self, file_path: &str) -> bool {
        cf::is_placeholder_in_sync(file_path)
    }

    /// `vfs_cfapi.cpp:212-218`.
    fn create_placeholder(&self, item: &SyncFileItem) -> Result<(), String> {
        let filesystem_path = self.filesystem_path();
        debug_assert!(filesystem_path.ends_with('/'));
        let local_path = format!("{filesystem_path}{}", item.file);
        cf::create_placeholder_info(&local_path, item.modtime, item.size, &item.file_id)
    }

    /// `vfs_cfapi.cpp:220-234`: the items of one directory in one call.
    fn create_placeholders(&self, items: &[SyncFileItemPtr]) -> Result<(), String> {
        let Some(first) = items.first() else {
            return Ok(());
        };
        let filesystem_path = self.filesystem_path();
        let first_path = format!("{filesystem_path}{}", first.borrow().file);
        let local_path = first_path
            .rsplit_once('/')
            .map_or(first_path.as_str(), |(dir, _)| dir)
            .to_owned();
        let infos: Vec<cf::PlaceholdersInfo> = items
            .iter()
            .map(|one| {
                let one = one.borrow();
                let file_name = one.file.rsplit('/').next().unwrap_or(&one.file).to_owned();
                cf::PlaceholdersInfo {
                    relative_path: file_name,
                    file_id: one.file_id.clone(),
                    modtime: one.modtime,
                    size: one.size,
                }
            })
            .collect();
        cf::create_placeholders_info(&local_path, &infos)
    }

    /// `vfs_cfapi.cpp:236-251`.
    fn dehydrate_placeholder(&self, item: &SyncFileItem) -> Result<(), String> {
        let local_path = format!("{}{}", self.filesystem_path(), item.file);
        if cf::handle_for_path(&local_path).is_some() {
            cf::dehydrate_placeholder(&local_path, item.modtime, item.size, &item.file_id)
        } else {
            log::warn!(target: LOG, "Couldn't update metadata for non existing file {local_path}");
            Err("Couldn't update metadata".to_owned())
        }
    }

    fn needs_metadata_update(&self, _item: &SyncFileItem) -> bool {
        false
    }

    /// `vfs_cfapi.cpp:253-268`.
    fn convert_to_placeholder(
        &self,
        filename: &str,
        item: &SyncFileItem,
        replaces_file: &str,
        update_type: UpdateMetadataTypes,
    ) -> Result<ConvertToPlaceholderResult, String> {
        let pitem = placeholder_item(item);
        if cf::find_placeholder_info(filename).is_some() {
            if update_type.test_flag(UpdateMetadataTypes::FILE_METADATA) {
                cf::update_placeholder_info(filename, &pitem, replaces_file)?;
            } else {
                cf::update_placeholder_mark_in_sync(filename, &pitem, replaces_file)?;
            }
        } else {
            cf::convert_to_placeholder(filename, &pitem, replaces_file)?;
        }
        Ok(ConvertToPlaceholderResult::Ok)
    }

    fn is_dehydrated_placeholder(&self, file_path: &str) -> bool {
        cf::is_sparse_file(file_path)
    }

    /// `vfs_cfapi.cpp:273-310`.
    fn stat_type_virtual_file(&self, stat: &mut FileStat, stat_data: StatData<'_>) -> bool {
        let StatData::FindData(ffd) = stat_data else {
            return false;
        };
        let is_directory = ffd.attributes & attr::DIRECTORY != 0;
        let is_sparse_file = ffd.attributes & attr::SPARSE_FILE != 0;
        let is_pinned = ffd.attributes & attr::PINNED != 0;
        let is_unpinned = ffd.attributes & attr::UNPINNED != 0;
        let has_reparse_point = ffd.attributes & attr::REPARSE_POINT != 0;
        let has_cloud_tag = has_reparse_point
            && (ffd.reparse_tag & !attr::IO_REPARSE_TAG_CLOUD_MASK)
                == (attr::IO_REPARSE_TAG_CLOUD & !attr::IO_REPARSE_TAG_CLOUD_MASK);
        let is_exclude_file =
            !is_directory && filesystem::is_exclude_file(&String::from_utf8_lossy(&stat.name));

        stat.is_metadata_missing = !has_cloud_tag;

        // It's a dir with a reparse point due to the placeholder info (hence the cloud tag)
        // if we don't remove the reparse point flag the discovery will end up thinking
        // it is a file... let's prevent it
        if is_directory {
            if has_cloud_tag {
                ffd.attributes &= !attr::REPARSE_POINT;
                stat.item_type = ItemType::VirtualDirectory;
                return true;
            }
            false
        } else if is_sparse_file && is_pinned {
            stat.item_type = ItemType::VirtualFileDownload;
            true
        } else if !is_sparse_file && is_unpinned && !is_exclude_file {
            stat.item_type = ItemType::VirtualFileDehydration;
            true
        } else if is_sparse_file {
            stat.item_type = ItemType::VirtualFile;
            true
        } else {
            false
        }
    }

    /// `vfs_cfapi.cpp:312-319`.
    fn set_pin_state(&self, folder_path: &str, state: PinState) -> bool {
        log::debug!(target: LOG, "setPinState {folder_path} {state:?}");
        let local_path = format!("{}{folder_path}", self.filesystem_path());
        Self::set_pin_state_local(&local_path, state)
    }

    /// `vfs_cfapi.cpp:330-335`.
    fn pin_state(&self, folder_path: &str) -> Option<PinState> {
        let local_path = format!("{}{folder_path}", self.filesystem_path());
        Self::pin_state_local(&local_path)
    }

    /// `vfs_cfapi.cpp:348-394`.
    fn availability(
        &self,
        folder_path: &str,
        recursive_check: AvailabilityRecursivity,
    ) -> AvailabilityResult {
        let Some(base_pin_state) = self.pin_state(folder_path) else {
            return Err(AvailabilityError::NoSuchItem);
        };
        if recursive_check == AvailabilityRecursivity::NotRecursiveAvailability {
            return Ok(match base_pin_state {
                PinState::AlwaysLocal => VfsItemAvailability::AlwaysLocal,
                PinState::OnlineOnly => VfsItemAvailability::OnlineOnly,
                PinState::Excluded | PinState::Inherited | PinState::Unspecified => {
                    VfsItemAvailability::Mixed
                }
            });
        }
        let states =
            self.compute_recursive_hydration_and_pin_states(folder_path, Some(base_pin_state));
        let pin = states.pin_state;
        Ok(if states.has_dehydrated {
            if states.has_hydrated {
                VfsItemAvailability::Mixed
            } else if pin == Some(PinState::OnlineOnly) {
                VfsItemAvailability::OnlineOnly
            } else {
                VfsItemAvailability::AllDehydrated
            }
        } else if states.has_hydrated {
            if pin == Some(PinState::AlwaysLocal) {
                VfsItemAvailability::AlwaysLocal
            } else {
                VfsItemAvailability::AllHydrated
            }
        } else if pin == Some(PinState::OnlineOnly) {
            VfsItemAvailability::OnlineOnly
        } else if pin == Some(PinState::AlwaysLocal) {
            VfsItemAvailability::AlwaysLocal
        } else {
            VfsItemAvailability::AllDehydrated
        })
    }

    fn file_status_changed(&self, _system_file_name: &str, _file_status: SyncFileStatus) {}

    fn set_hydration_listener(&self, listener: Option<HydrationListener>) {
        if let Some(provider) = self.provider.borrow().as_ref()
            && let Ok(mut l) = provider.listener.lock()
        {
            l.clone_from(&listener);
        }
        *self.listener.borrow_mut() = listener;
    }
}

impl Drop for VfsCfApi {
    fn drop(&mut self) {
        // The connection disconnects on drop; the provider's weak entry is
        // pruned by the next lookup.
        self.connection.get_mut().take();
    }
}
