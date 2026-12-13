// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The import at first start (`AccountManager::restoreFromLegacySettings`
//! and `LegacyAccountSelectionDialog`, v35.0.5). Upstream imports the
//! accounts of an older client's configuration; ours comes from the
//! official client's `nextcloud.cfg`, folder by folder with their
//! accounts, through the daemon's takeover (`official-folders`,
//! `take-over`): the journals are kept, so the syncs go on where the
//! official client stopped.

use rust_i18n::t;
use serde_json::Value;

use super::*;

/// A folder of the official client (`official-folders`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportFolder {
    pub alias: String,
    pub local_path: String,
    pub remote_path: String,
    pub account_label: String,
    pub selected: bool,
    /// The `take-over` answer: `Ok(credentials)` or the error.
    pub result: Option<Result<String, String>>,
}

/// The import dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyImport {
    pub folders: Vec<ImportFolder>,
    /// The official client's running processes.
    pub running: Vec<u64>,
    /// Takeovers sent and not answered yet.
    pub pending: usize,
}

/// Where the first-start import stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LegacyState {
    #[default]
    NotAsked,
    /// `official-folders` sent.
    Asking,
    Done,
}

impl LegacyImport {
    /// From an `official-folders` answer; `None` when there is nothing.
    pub fn from_answer(v: &Value) -> Option<Self> {
        let folders: Vec<ImportFolder> = v["folders"]
            .as_array()?
            .iter()
            .map(|f| ImportFolder {
                alias: f["alias"].as_str().unwrap_or_default().to_owned(),
                local_path: f["local_path"].as_str().unwrap_or_default().to_owned(),
                remote_path: f["remote_path"].as_str().unwrap_or_default().to_owned(),
                account_label: f["account_label"].as_str().unwrap_or_default().to_owned(),
                selected: true,
                result: None,
            })
            .collect();
        if folders.is_empty() {
            return None;
        }
        Some(Self {
            folders,
            running: running_of(v),
            pending: 0,
        })
    }

    /// The accounts, in order (`displayName - url`).
    pub fn accounts(&self) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for f in &self.folders {
            if !v.contains(&f.account_label) {
                v.push(f.account_label.clone());
            }
        }
        v
    }
}

fn running_of(v: &Value) -> Vec<u64> {
    v["running"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .collect()
}

impl App {
    /// At first start without an account: asks the daemon for the official
    /// client's folders before the account wizard. True while it waits.
    pub(super) fn legacy_import_pending(&mut self) -> bool {
        match self.legacy {
            LegacyState::Done => false,
            LegacyState::Asking => true,
            LegacyState::NotAsked if self.prefs.legacy_import_asked => {
                self.legacy = LegacyState::Done;
                false
            }
            LegacyState::NotAsked => {
                self.legacy = LegacyState::Asking;
                self.call(Call::OfficialFolders, Request::OfficialFolders);
                true
            }
        }
    }

    pub(super) fn legacy_answer(&mut self, call: Call, v: &Value) -> bool {
        match call {
            Call::OfficialFolders => {
                if let Some(Dialog::LegacyImport(d)) = &mut self.dialog {
                    // "Check again"
                    d.running = running_of(v);
                    return true;
                }
                match LegacyImport::from_answer(v) {
                    Some(d) => self.dialog = Some(Dialog::LegacyImport(Box::new(d))),
                    None => {
                        if let Some(e) = error_of(v) {
                            log::warn!(target: "nextcloud.gui.account.manager", "Migrate: {e}");
                        }
                        self.legacy = LegacyState::Done;
                    }
                }
                true
            }
            Call::TakeOver(alias) => {
                let Some(Dialog::LegacyImport(d)) = &mut self.dialog else {
                    return false;
                };
                d.pending = d.pending.saturating_sub(1);
                if let Some(f) = d.folders.iter_mut().find(|f| f.alias == alias) {
                    f.result = Some(match error_of(v) {
                        None => Ok(v["credentials"].as_str().unwrap_or_default().to_owned()),
                        Some(e) => Err(e),
                    });
                }
                if d.pending == 0 {
                    let tried: Vec<&ImportFolder> =
                        d.folders.iter().filter(|f| f.result.is_some()).collect();
                    let ok = tried
                        .iter()
                        .filter(|f| matches!(f.result, Some(Ok(_))))
                        .count();
                    let missing = tried
                        .iter()
                        .any(|f| matches!(&f.result, Some(Ok(c)) if c == "missing"));
                    if ok == tried.len() {
                        let mut text = t!("legacy_imported", n = ok).into_owned();
                        if missing {
                            text.push(' ');
                            text.push_str(&t!("legacy_log_in_again"));
                        }
                        self.info = Some(text);
                        self.finish_legacy_import(true);
                    }
                }
                true
            }
            _ => false,
        }
    }

    /// Closes the dialog; it is not offered again.
    fn finish_legacy_import(&mut self, imported: bool) {
        self.dialog = None;
        self.legacy = LegacyState::Done;
        self.prefs.legacy_import_asked = true;
        // an imported account: no account wizard
        if imported {
            self.wizard_offered = true;
        }
    }

    pub(super) fn legacy_ui(&mut self, ui: &mut egui::Ui) {
        let Some(Dialog::LegacyImport(d)) = &mut self.dialog else {
            return;
        };
        ui.heading(t!("legacy_title"));
        let accounts = d.accounts();
        if accounts.len() == 1 && d.folders.len() == 1 {
            ui.label(t!("legacy_one"));
        } else {
            ui.label(t!("legacy_select"));
        }
        ui.add_space(4.0);
        for acc in &accounts {
            ui.strong(acc);
            for f in d.folders.iter_mut().filter(|f| &f.account_label == acc) {
                ui.indent(("legacy", &f.alias), |ui| {
                    let label = t!(
                        "legacy_folder",
                        local = f.local_path.trim_end_matches(['/', '\\']),
                        remote = f.remote_path
                    );
                    ui.add_enabled(
                        f.result.is_none() && d.pending == 0,
                        egui::Checkbox::new(&mut f.selected, label),
                    );
                    match &f.result {
                        Some(Ok(_)) => {
                            ui.weak(t!("legacy_folder_done"));
                        }
                        Some(Err(e)) => {
                            ui.colored_label(ui.visuals().error_fg_color, e);
                        }
                        None => {}
                    }
                });
            }
        }
        ui.add_space(6.0);
        ui.weak(t!("legacy_hint"));
        let running = !d.running.is_empty();
        if running {
            ui.colored_label(ui.visuals().warn_fg_color, t!("legacy_running"));
        }
        let mut check = false;
        let mut import = false;
        let mut skip = false;
        ui.horizontal(|ui| {
            if running && ui.button(t!("legacy_check_again")).clicked() {
                check = true;
            }
            let any = d.folders.iter().any(|f| f.selected && f.result.is_none());
            if ui
                .add_enabled(
                    any && !running && d.pending == 0,
                    egui::Button::new(t!("legacy_import")),
                )
                .clicked()
            {
                import = true;
            }
            if ui
                .add_enabled(d.pending == 0, egui::Button::new(t!("legacy_skip")))
                .clicked()
            {
                skip = true;
            }
        });
        if import {
            let aliases: Vec<String> = d
                .folders
                .iter()
                .filter(|f| f.selected && f.result.is_none())
                .map(|f| f.alias.clone())
                .collect();
            d.pending = aliases.len();
            for alias in aliases {
                self.call(
                    Call::TakeOver(alias.clone()),
                    Request::TakeOver { folder: alias },
                );
            }
        }
        if check {
            self.call(Call::OfficialFolders, Request::OfficialFolders);
        }
        if skip {
            let imported = matches!(&self.dialog, Some(Dialog::LegacyImport(d))
                if d.folders.iter().any(|f| matches!(f.result, Some(Ok(_)))));
            self.finish_legacy_import(imported);
        }
    }
}
