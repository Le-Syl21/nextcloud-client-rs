// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! What the GUI knows of the engine: the last [`Snapshot`], kept current
//! by the [`UiEvent`] stream, and what the tray derives from it.

use nc_daemon::tray_status::{TooltipStyle, TrayState, compute_overall_sync_status};
use nc_daemon::ui_event::{AccountSnapshot, FolderSnapshot, ProgressPhase, Snapshot, UiEvent};

/// `Systray::syncControlState()`: which global actions the tray offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncControl {
    /// "Pause sync for all": some folder runs.
    pub pause_all: bool,
    /// "Resume sync for all": some folder is paused.
    pub resume_all: bool,
}

/// What applying an event asks of the caller.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// The model changed (the tray and the window must be refreshed).
    pub changed: bool,
    /// Events were missed: ask for the whole status again.
    pub resync: bool,
    /// A sync just finished: recompute the tray 2 s later
    /// (`ProgressInfo::Done`, upstream's delayed recomputation).
    pub done: bool,
    /// An account needs new credentials (the re-authentication window, P5).
    pub credentials_needed: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Model {
    pub snapshot: Snapshot,
    /// The engine stopped or the connection to it was lost.
    pub disconnected: bool,
}

impl Model {
    pub fn new(snapshot: Snapshot) -> Self {
        Self {
            snapshot,
            disconnected: false,
        }
    }

    pub fn account(&self, id: &str) -> Option<&AccountSnapshot> {
        self.snapshot.accounts.iter().find(|a| a.id == id)
    }

    /// The folders of an account, in configuration order.
    pub fn folders_of<'a>(&'a self, account: &'a str) -> impl Iterator<Item = &'a FolderSnapshot> {
        self.snapshot
            .folders
            .iter()
            .filter(move |f| f.account == account)
    }

    pub fn apply(&mut self, event: UiEvent) -> Applied {
        let mut out = Applied {
            changed: true,
            ..Applied::default()
        };
        match event {
            UiEvent::AccountStateChanged { account } => {
                match self
                    .snapshot
                    .accounts
                    .iter_mut()
                    .find(|a| a.id == account.id)
                {
                    Some(a) if *a == account => out.changed = false,
                    Some(a) => *a = account,
                    None => self.snapshot.accounts.push(account),
                }
            }
            UiEvent::AccountRemoved { account } => {
                self.snapshot.accounts.retain(|a| a.id != account);
                self.snapshot.folders.retain(|f| f.account != account);
            }
            UiEvent::FolderStateChanged { folder } => {
                match self
                    .snapshot
                    .folders
                    .iter_mut()
                    .find(|f| f.alias == folder.alias)
                {
                    Some(f) if *f == folder => out.changed = false,
                    Some(f) => *f = folder,
                    None => self.snapshot.folders.push(folder),
                }
            }
            UiEvent::FolderRemoved { folder } => {
                self.snapshot.folders.retain(|f| f.alias != folder);
            }
            UiEvent::Progress { folder, progress } => {
                out.done = progress.status == ProgressPhase::Done;
                match self.snapshot.folders.iter_mut().find(|f| f.alias == folder) {
                    Some(f) => f.progress = Some(progress),
                    None => out.changed = false,
                }
            }
            UiEvent::CredentialsNeeded { account } => {
                out.changed = false;
                out.credentials_needed = Some(account);
            }
            UiEvent::Lagged { .. } => {
                out.changed = false;
                out.resync = true;
            }
            // The activity list and the prompts come with P5 and P6.
            UiEvent::ItemCompleted { .. }
            | UiEvent::SyncError { .. }
            | UiEvent::NewBigFolder { .. }
            | UiEvent::ExistingFolderNowBig { .. }
            | UiEvent::AllFilesDeletedRestored { .. }
            | UiEvent::LoginFinished { .. }
            | UiEvent::NotificationsChanged { .. }
            | UiEvent::ActivitiesChanged { .. }
            | UiEvent::ShellAction { .. } => out.changed = false,
        }
        out
    }

    /// The tray icon and tooltip (`slotComputeOverallSyncStatus`). Offline
    /// while the engine cannot be reached.
    pub fn tray_state(&self, style: TooltipStyle, home: &str) -> TrayState {
        if self.disconnected {
            return TrayState {
                icon: nc_daemon::tray_status::StateIcon::Offline,
                tooltip: rust_i18n::t!("tray_engine_gone").into_owned(),
            };
        }
        compute_overall_sync_status(&self.snapshot, style, home)
    }

    /// `Systray::syncControlState()`.
    pub fn sync_control(&self) -> SyncControl {
        let folders = &self.snapshot.folders;
        SyncControl {
            pause_all: folders.iter().any(|f| !f.paused),
            resume_all: folders.iter().any(|f| f.paused),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_daemon::sync_result::SyncStatus;
    use nc_daemon::ui_event::ProgressSummary;

    fn folder(alias: &str, account: &str, paused: bool) -> FolderSnapshot {
        FolderSnapshot {
            alias: alias.into(),
            account: account.into(),
            local_path: format!("/home/u/{alias}/"),
            remote_path: "/".into(),
            paused,
            syncing: false,
            scheduled: false,
            current: false,
            status: SyncStatus::Success,
            status_string: "Success".into(),
            last_status_time: None,
            errors: vec![],
            consecutive_failing_syncs: 0,
            seconds_since_last_sync: 0,
            last_sync_duration_ms: 0,
            unresolved_conflicts: false,
            watcher: true,
            progress: None,
            virtual_files: false,
            vfs_switch_pending: false,
            availability: None,
            virtual_files_mode: String::new(),
        }
    }

    #[test]
    fn events_update_insert_and_remove_folders() {
        let mut m = Model::default();
        let a = m.apply(UiEvent::FolderStateChanged {
            folder: folder("1", "0", false),
        });
        assert!(a.changed);
        assert_eq!(m.snapshot.folders.len(), 1);
        // the same state again changes nothing
        let a = m.apply(UiEvent::FolderStateChanged {
            folder: folder("1", "0", false),
        });
        assert!(!a.changed);
        let a = m.apply(UiEvent::FolderStateChanged {
            folder: folder("1", "0", true),
        });
        assert!(a.changed);
        assert!(m.snapshot.folders[0].paused);
        m.apply(UiEvent::FolderRemoved { folder: "1".into() });
        assert!(m.snapshot.folders.is_empty());
    }

    #[test]
    fn progress_done_asks_for_a_delayed_recomputation() {
        let mut m = Model::new(Snapshot {
            accounts: vec![],
            folders: vec![folder("1", "0", false)],
        });
        let a = m.apply(UiEvent::Progress {
            folder: "1".into(),
            progress: ProgressSummary {
                status: ProgressPhase::Done,
                ..Default::default()
            },
        });
        assert!(a.changed && a.done);
        // progress of an unknown folder is ignored
        let a = m.apply(UiEvent::Progress {
            folder: "9".into(),
            progress: ProgressSummary::default(),
        });
        assert!(!a.changed && !a.done);
    }

    #[test]
    fn lagged_asks_for_a_resync() {
        let mut m = Model::default();
        let a = m.apply(UiEvent::Lagged { missed: 4 });
        assert!(a.resync && !a.changed);
    }

    #[test]
    fn sync_control_follows_upstream_sync_control_state() {
        let mut m = Model::default();
        assert_eq!(
            m.sync_control(),
            SyncControl {
                pause_all: false,
                resume_all: false
            }
        );
        m.snapshot.folders = vec![folder("1", "0", false)];
        assert_eq!(
            m.sync_control(),
            SyncControl {
                pause_all: true,
                resume_all: false
            }
        );
        m.snapshot.folders.push(folder("2", "0", true));
        assert_eq!(
            m.sync_control(),
            SyncControl {
                pause_all: true,
                resume_all: true
            }
        );
    }

    #[test]
    fn removing_an_account_removes_its_folders() {
        let mut m = Model::new(Snapshot {
            accounts: vec![],
            folders: vec![folder("1", "0", false), folder("2", "1", false)],
        });
        m.apply(UiEvent::AccountRemoved {
            account: "0".into(),
        });
        assert_eq!(m.snapshot.folders.len(), 1);
        assert_eq!(m.snapshot.folders[0].alias, "2");
    }
}
