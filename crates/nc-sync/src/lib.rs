// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! `nc-sync`: the sync engine of the (unofficial) Rust port of the Nextcloud
//! desktop client: discovery and reconciliation (`discovery`), propagation
//! (`propagator`) and the `SyncEngine` driving both (`engine`).
//!
//! Reference upstream: nextcloud/desktop tag `v34.0.5`, `src/libsync`.

pub mod account_lock;
pub mod case_clash_solver;
pub mod client_status_reporting;
pub mod discovery;
pub mod e2ee;
pub mod engine;
pub mod filesystem;
pub mod item;
pub mod local_discovery_tracker;
pub mod lock_file_jobs;
pub mod options;
pub mod progress;
pub mod propagator;
pub mod scheduled_sync;
pub mod sync_file_status;
pub mod sync_file_status_tracker;
pub mod touched_files;
pub mod utility;
pub mod vfs;

pub use engine::{AnotherSyncNeeded, EngineAbortHandle, EngineCallbacks, SyncEngine};
pub use item::{
    Direction, ErrorCategory, Instruction, LockOwnerType, LockStatus, Status, SyncFileItem,
    SyncFileItemPtr, SyncFileItemVector,
};
pub use local_discovery_tracker::LocalDiscoveryTracker;
pub use options::SyncOptions;
pub use progress::{ProgressInfo, ProgressStatus};
pub use sync_file_status::{SyncFileStatus, SyncFileStatusTag};
pub use sync_file_status_tracker::SyncFileStatusTracker;
