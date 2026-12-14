// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The requests in flight to the engine, and who waits for each answer.

use nc_daemon::client::PendingResponse;
use serde_json::{Value, json};
use tokio::sync::oneshot::error::TryRecvError;

/// Who handles an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    Status,
    Settings,
    /// The account wizard's `start-login`.
    StartLogin,
    /// The account wizard's `add-account` (password page).
    AddAccount,
    /// A `list-remote` for a tree: (owner, path).
    ListRemote(Owner, String),
    /// The folder wizard's "Create folder".
    CreateRemoteFolder,
    /// The account wizard's or the folder wizard's `add-folder`, then the
    /// given exclusions.
    AddFolder(Vec<String>),
    /// The current blacklist of a folder (`selective-sync` without
    /// changes), for the selective sync dialog.
    Blacklist(String),
    /// The quota of an account (`list-remote` of its root).
    Quota(String),
    /// The server notifications of an account.
    Notifications(String),
    /// The server activity of an account.
    Activity(String),
    /// The navigation apps of an account.
    Apps(String),
    /// `cloud/user` of an account (its quota).
    User(String),
    /// A notification's action or dismissal: (account).
    NotificationAction(String),
    /// An Assistant request: (account, kind, request generation).
    Assistant(String, crate::assistant::OpKind, u64),
    /// The first-start import's `official-folders`.
    OfficialFolders,
    /// The import's `take-over` of a folder: (its official alias).
    TakeOver(String),
    /// A Talk reply: (account, notification id).
    TalkReply(String, i64),
    /// A call dialog's `CallStateChecker`: (account, notification id).
    CallState(String, i64),
    /// The rename dialog's `checkIfAllowedToRename`: (folder, file).
    CheckRename(String, String),
    /// The rename dialog's rename of an invalid name: (folder, file).
    RenameInvalid(String, String),
    /// The file actions window's `parseEndpoints`: (local path).
    FileActions(String),
    /// A file action's request: (local path, row).
    FileAction(String, usize),
    /// The case-clash dialog's `checkIfAllowedToRename`: (folder, file).
    CaseClashCheck(String, String),
    /// The case-clash dialog's `solveConflict`: (folder, file).
    SolveCaseClash(String, String),
    /// The share dialog's `share-info` (its id).
    ShareInfo(u64),
    /// An OCS request of the share dialog's share model.
    Share(u64, crate::share::Tag),
    /// The share dialog's sharee search.
    Sharees(u64),
    /// The status of an account (the account page).
    UserStatus(String),
    /// A request of the user status window: (account, op id).
    UserStatusOp(String, u64),
    /// A request of the search page: (page generation, op id).
    Search(u64, u64),
    /// A people request of the search page's person filter.
    SearchPeople(u64, u64),
    /// `e2ee-status` of an account (the account page).
    E2eeStatus(String),
    /// `e2ee-setup` of an account.
    E2eeSetup(String),
    /// `e2ee-mnemonic` of an account ("Display mnemonic").
    E2eeMnemonic(String),
    /// `encrypt-folder` of a local folder ("Encrypt").
    EncryptFolder(String),
    /// The metadata step of an encrypted folder's share: (dialog id, what
    /// follows).
    ShareE2ee(u64, crate::share::E2eeThen),
    /// Anything else: only an error is shown.
    Other,
}

/// The tree a listing is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Owner {
    Wizard,
    FolderWizard,
    Selective,
    /// The subfolders of a virtual files folder (its alias).
    Availability(String),
}

#[derive(Default)]
pub struct Calls {
    pending: Vec<(Call, PendingResponse)>,
}

impl Calls {
    pub fn push(&mut self, call: Call, rx: PendingResponse) {
        self.pending.push((call, rx));
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn waiting(&self, call: &Call) -> bool {
        self.pending.iter().any(|(c, _)| c == call)
    }

    /// The answers that arrived (a dropped request answers with an error).
    pub fn poll(&mut self) -> Vec<(Call, Value)> {
        let mut out = Vec::new();
        self.pending.retain_mut(|(call, rx)| match rx.try_recv() {
            Ok(v) => {
                out.push((call.clone(), v));
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Closed) => {
                out.push((
                    call.clone(),
                    json!({"ok": false, "error": "the engine did not answer"}),
                ));
                false
            }
        });
        out
    }
}

/// The error text of a failed answer.
pub fn error_of(v: &Value) -> Option<String> {
    if v["ok"] == true {
        None
    } else {
        Some(v["error"].as_str().unwrap_or("error").to_owned())
    }
}
