// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! What the file managers' menu (socket API) asks of the window besides
//! sharing: the file actions window (`FileActionsWindow.qml`,
//! `FileActionsModel`), the conflict dialog (`slotResolveConflict`), the
//! deletion of local changes (`ConflictSolver::deleteLocalVersion` and its
//! `confirmDeletion`), the move dialog (`slotMoveItem`) and the encryption
//! of an empty top-level folder (`processEncryptRequest`).

use std::path::Path;

use nc_daemon::control::Request;
use rust_i18n::t;
use serde_json::Value;

use super::e2ee_ui::E2eeDialog;
use super::{App, Confirm, Dialog};
use crate::calls::{Call, error_of};
use crate::file_actions::{FileAction, Response, process_request};

/// The file actions window of one file.
pub struct FileActionsDialog {
    pub path: String,
    pub account: String,
    pub actions: Vec<FileAction>,
    /// `responseLabel` / `responseUrl`.
    pub response: Option<Response>,
    /// `remotePath()` of the folder, on the account URL (the generic
    /// response's link).
    pub remote_folder: String,
    pub loading: bool,
    /// The action whose request runs.
    pub busy: Option<usize>,
}

impl App {
    /// The synced folder that holds `path`: (alias, account, local path).
    fn folder_of_path(&self, path: &str) -> Option<(String, String, String)> {
        let path = path.replace('\\', "/");
        self.model
            .snapshot
            .folders
            .iter()
            .filter(|f| {
                let root = f.local_path.replace('\\', "/");
                let root = root.trim_end_matches('/');
                path == root || path.starts_with(&format!("{root}/"))
            })
            .max_by_key(|f| f.local_path.len())
            .map(|f| (f.alias.clone(), f.account.clone(), f.local_path.clone()))
    }

    /// The window's part of the socket API commands; true when the window
    /// must show.
    pub(super) fn shell_window_action(
        &mut self,
        action: &str,
        path: &str,
        target: Option<&str>,
    ) -> bool {
        match action {
            "file-actions" => {
                self.dialog = Some(Dialog::FileActions(Box::new(FileActionsDialog {
                    path: path.to_owned(),
                    account: String::new(),
                    actions: Vec::new(),
                    response: None,
                    remote_folder: String::new(),
                    loading: true,
                    busy: None,
                })));
                self.call(
                    Call::FileActions(path.to_owned()),
                    Request::FileActions {
                        path: path.to_owned(),
                    },
                );
                true
            }
            "resolve-conflict" => {
                let Some((alias, _, root)) = self.folder_of_path(path) else {
                    return false;
                };
                let root = root.replace('\\', "/");
                let base = target
                    .and_then(|t| t.strip_prefix(&format!("{}/", root.trim_end_matches('/'))))
                    .map(str::to_owned);
                self.open_conflicts(&alias, base.as_deref());
                true
            }
            "delete-item" => {
                // confirmDeletion
                let is_dir = Path::new(path).is_dir();
                let name = Path::new(path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.confirm = Some(Confirm {
                    title: t!("delete_local_title").into_owned(),
                    text: if is_dir {
                        t!("delete_local_dir", name = name).into_owned()
                    } else {
                        t!("delete_local_file", name = name).into_owned()
                    },
                    button: t!("delete_local_button").into_owned(),
                    cancel: None,
                    request: Request::DeleteLocal {
                        path: path.to_owned(),
                    },
                });
                true
            }
            "move-item" => {
                // slotMoveItem: a save dialog at the proposed place; the
                // watcher sees the move and the folder syncs
                let source = path.to_owned();
                let default = target.unwrap_or(path).to_owned();
                std::thread::spawn(move || {
                    let d = Path::new(&default);
                    let mut dialog =
                        rfd::FileDialog::new().set_title(t!("move_item_title").into_owned());
                    if let Some(dir) = d.parent() {
                        dialog = dialog.set_directory(dir);
                    }
                    if let Some(name) = d.file_name() {
                        dialog = dialog.set_file_name(name.to_string_lossy());
                    }
                    if let Some(to) = dialog.save_file()
                        && let Err(e) = std::fs::rename(&source, &to)
                    {
                        log::warn!(target: "nextcloud.gui", "cannot move {source} to {}: {e}", to.display());
                    }
                });
                false
            }
            "encrypt" => {
                let Some((alias, account, _)) = self.folder_of_path(path) else {
                    return false;
                };
                let cfapi_warning = self
                    .model
                    .snapshot
                    .folders
                    .iter()
                    .find(|f| f.alias == alias)
                    .is_some_and(|f| f.virtual_files && f.virtual_files_mode == "wincfapi");
                let p = Path::new(path);
                let root = p
                    .parent()
                    .map(|d| d.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let full = Path::new(&root).join(&name).to_string_lossy().into_owned();
                self.dialog = Some(Dialog::E2ee(Box::new(E2eeDialog::Encrypt {
                    account,
                    root,
                    subfolders: Some(vec![name]),
                    busy: Some(full.clone()),
                    result: None,
                    cfapi_warning,
                })));
                self.call(
                    Call::EncryptFolder(full.clone()),
                    Request::EncryptFolder { path: full },
                );
                true
            }
            _ => false,
        }
    }

    /// The answers of the file actions window's requests.
    pub(super) fn file_actions_answer(&mut self, call: Call, v: &Value) {
        let Some(Dialog::FileActions(d)) = &mut self.dialog else {
            return;
        };
        match call {
            Call::FileActions(path) if path == d.path => {
                d.loading = false;
                if let Some(e) = error_of(v) {
                    d.response = Some(Response {
                        label: e,
                        url: String::new(),
                    });
                    return;
                }
                d.account = v["account"].as_str().unwrap_or_default().to_owned();
                d.remote_folder = v["remote_folder"].as_str().unwrap_or_default().to_owned();
                d.actions = v["actions"]
                    .as_array()
                    .map(|a| a.iter().map(FileAction::from_json).collect())
                    .unwrap_or_default();
                if let Some(r) = v["response"].as_object() {
                    d.response = Some(Response {
                        label: r["label"].as_str().unwrap_or_default().to_owned(),
                        url: r["url"].as_str().unwrap_or_default().to_owned(),
                    });
                }
            }
            Call::FileAction(path, row) if path == d.path => {
                d.busy = None;
                let Some(action) = d.actions.get(row) else {
                    return;
                };
                let account_url = self
                    .model
                    .snapshot
                    .accounts
                    .iter()
                    .find(|a| a.id == d.account)
                    .map(|a| a.url.trim_end_matches('/').to_owned())
                    .unwrap_or_default();
                let status = v["ocs_status"].as_i64().unwrap_or_default();
                if let Some(r) = process_request(
                    &action.name,
                    status,
                    &v["data"],
                    &account_url,
                    &d.remote_folder,
                ) {
                    d.response = Some(r);
                }
            }
            _ => {}
        }
    }

    /// `FileActionsWindow.qml`.
    pub(super) fn file_actions_ui(&mut self, ui: &mut egui::Ui) {
        let Some(Dialog::FileActions(d)) = &mut self.dialog else {
            return;
        };
        let mut close = false;
        let mut send = None;
        let short = Path::new(&d.path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        ui.heading(t!("file_actions_title", file = short));
        if d.loading {
            ui.spinner();
        }
        for (row, action) in d.actions.iter().enumerate() {
            ui.horizontal(|ui| {
                if d.busy == Some(row) {
                    ui.spinner();
                }
                if ui
                    .add_enabled(d.busy.is_none(), egui::Button::new(&action.name))
                    .clicked()
                {
                    // createRequest
                    d.busy = Some(row);
                    d.response = None;
                    send = Some((
                        Call::FileAction(d.path.clone(), row),
                        Request::Ocs {
                            account: d.account.clone(),
                            method: action.method.clone(),
                            path: action.request_path(),
                            body: None,
                        },
                    ));
                }
            });
        }
        if let Some(r) = &d.response {
            if r.url.is_empty() {
                ui.label(&r.label);
            } else if ui.link(&r.label).clicked() {
                // responseArea: the link opens and the window closes
                App::open_url(&r.url);
                close = true;
            }
        }
        if ui.button(t!("close")).clicked() {
            close = true;
        }
        if let Some((call, request)) = send {
            self.call(call, request);
        }
        if close {
            self.dialog = None;
        }
    }
}
