// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later
//
// The end-to-end encryption parts of upstream `src/gui/accountsettings.cpp`
// (nextcloud/desktop v34.0.5): the encryption message of an account with
// its actions ("Set up encryption", "Display mnemonic", "Forget encryption
// setup"), the mnemonic dialog, the passphrase entry of
// `ClientSideEncryption::decryptPrivateKey`, and "Encrypt" on an empty
// folder (`slotMarkSubfolderEncrypted`). The work is done by the engine
// (`e2ee-status`, `e2ee-setup`, `e2ee-mnemonic`, `e2ee-forget`,
// `encrypt-folder`).

//! The end-to-end encryption section of an account and its dialogs.

use nc_daemon::control::{Request, Secret};
use nc_daemon::ui_event::FolderSnapshot;
use rust_i18n::t;
use serde_json::Value;

use super::{App, Confirm, Dialog};
use crate::calls::{Call, error_of};

/// An E2EE dialog.
pub enum E2eeDialog {
    /// The 12 words of the keys already on the server (another device set
    /// them up).
    EnterMnemonic {
        account: String,
        text: String,
        busy: bool,
        error: Option<String>,
    },
    /// The mnemonic, shown in a copyable block. After a generation the
    /// dialog only closes once the user says the words are written down.
    ShowMnemonic {
        words: String,
        generated: bool,
        written: bool,
    },
    /// "Encrypt" on an empty folder of a synced folder.
    Encrypt {
        account: String,
        /// The synced folder's local path.
        root: String,
        /// Its subfolders (first level), once listed.
        subfolders: Option<Vec<String>>,
        /// The folder being encrypted, then its result.
        busy: Option<String>,
        result: Option<Result<String, String>>,
        /// The folder has virtual files on the Windows Cloud Files API:
        /// `showEnableE2eeWithVirtualFilesWarningDialog`
        /// (`folder->virtualFilesEnabled() && vfs().mode() == WindowsCfApi`).
        cfapi_warning: bool,
    },
}

/// What the account page knows of an account's E2EE (`e2ee-status`).
#[derive(Clone, Debug, Default)]
pub struct E2eeInfo {
    pub available: bool,
    pub set_up: bool,
    pub keys_on_server: bool,
    pub fingerprint: String,
    pub error: Option<String>,
    /// Asked, no answer yet.
    pub pending: bool,
}

impl E2eeInfo {
    fn from_answer(v: &Value) -> Self {
        Self {
            available: v["available"] == true,
            set_up: v["set_up"] == true,
            keys_on_server: v["keys_on_server"] == true,
            fingerprint: v["fingerprint"].as_str().unwrap_or_default().to_owned(),
            error: error_of(v),
            pending: false,
        }
    }
}

impl App {
    fn refresh_e2ee(&mut self, account: &str) {
        self.e2ee.insert(
            account.to_owned(),
            E2eeInfo {
                pending: true,
                ..E2eeInfo::default()
            },
        );
        self.call(
            Call::E2eeStatus(account.to_owned()),
            Request::E2eeStatus {
                account: account.to_owned(),
            },
        );
    }

    /// The account's encryption message and its actions
    /// (`AccountSettings::setupE2eEncryption`,
    /// `slotE2eEncryptionMnemonicReady`).
    pub(super) fn e2ee_section(&mut self, ui: &mut egui::Ui, account: &str, connected: bool) {
        if connected && !self.e2ee.contains_key(account) {
            self.refresh_e2ee(account);
        }
        let Some(info) = self.e2ee.get(account).cloned() else {
            return;
        };
        if info.pending {
            // no spinner: the page would never settle while waiting
            ui.weak(t!("e2ee_checking"));
            return;
        }
        if let Some(e) = &info.error {
            ui.colored_label(ui.visuals().warn_fg_color, e);
            return;
        }
        if !info.available {
            ui.weak(t!("e2ee_not_available"));
            return;
        }
        if info.set_up {
            ui.label(t!("e2ee_set_up"));
            ui.weak(t!("e2ee_fingerprint", fingerprint = info.fingerprint));
            ui.horizontal(|ui| {
                if ui.button(t!("e2ee_display_mnemonic")).clicked() {
                    self.call(
                        Call::E2eeMnemonic(account.to_owned()),
                        Request::E2eeMnemonic {
                            account: account.to_owned(),
                        },
                    );
                }
                if ui.button(t!("e2ee_forget")).clicked() {
                    self.confirm = Some(Confirm {
                        title: t!("e2ee_forget_title").into_owned(),
                        text: t!("e2ee_forget_text").into_owned(),
                        button: t!("e2ee_forget_button").into_owned(),
                        cancel: None,
                        request: Request::E2eeForget {
                            account: account.to_owned(),
                        },
                    });
                }
            });
        } else if info.keys_on_server {
            ui.label(t!("e2ee_other_device"));
            if ui.button(t!("e2ee_enter_mnemonic")).clicked() {
                self.dialog = Some(Dialog::E2ee(Box::new(E2eeDialog::EnterMnemonic {
                    account: account.to_owned(),
                    text: String::new(),
                    busy: false,
                    error: None,
                })));
            }
        } else {
            ui.label(t!("e2ee_needs_setup"));
            if ui.button(t!("e2ee_setup")).clicked() {
                self.call(
                    Call::E2eeSetup(account.to_owned()),
                    Request::E2eeSetup {
                        account: account.to_owned(),
                        mnemonic: None,
                        generate: true,
                    },
                );
                self.e2ee.insert(
                    account.to_owned(),
                    E2eeInfo {
                        error: Some(t!("e2ee_generating").into_owned()),
                        ..info
                    },
                );
            }
        }
    }

    /// "Encrypt" in a folder's menu, when the account is set up.
    pub(super) fn e2ee_folder_menu(&mut self, ui: &mut egui::Ui, f: &FolderSnapshot) {
        if !self.e2ee.get(&f.account).is_some_and(|i| i.set_up) {
            return;
        }
        if ui.button(t!("e2ee_encrypt_folder")).clicked() {
            // The folders of the first level that are synced here; the
            // engine checks the rest (synced, empty, not encrypted yet).
            let mut names: Vec<String> = std::fs::read_dir(&f.local_path)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| !n.starts_with('.'))
                .collect();
            names.sort_by_key(|n| n.to_lowercase());
            self.dialog = Some(Dialog::E2ee(Box::new(E2eeDialog::Encrypt {
                account: f.account.clone(),
                root: f.local_path.clone(),
                subfolders: Some(names),
                busy: None,
                result: None,
                cfapi_warning: f.virtual_files && f.virtual_files_mode == "wincfapi",
            })));
            ui.close();
        }
    }

    /// The answers of the E2EE requests.
    pub(super) fn e2ee_answer(&mut self, call: Call, v: &Value) {
        match call {
            Call::E2eeStatus(account) => {
                self.e2ee.insert(account, E2eeInfo::from_answer(v));
            }
            Call::E2eeSetup(account) => {
                match error_of(v) {
                    None => {
                        if let Some(words) = v["mnemonic"].as_str() {
                            self.dialog = Some(Dialog::E2ee(Box::new(E2eeDialog::ShowMnemonic {
                                words: words.to_owned(),
                                generated: true,
                                written: false,
                            })));
                        } else if matches!(
                            &self.dialog,
                            Some(Dialog::E2ee(d)) if matches!(**d, E2eeDialog::EnterMnemonic { .. })
                        ) {
                            self.dialog = None;
                        }
                    }
                    Some(e) => {
                        if let Some(Dialog::E2ee(d)) = &mut self.dialog
                            && let E2eeDialog::EnterMnemonic { busy, error, .. } = &mut **d
                        {
                            *busy = false;
                            *error = Some(e);
                            return;
                        }
                        self.banner = Some(e);
                    }
                }
                self.refresh_e2ee(&account);
            }
            Call::E2eeMnemonic(_) => match (error_of(v), v["mnemonic"].as_str()) {
                (None, Some(words)) => {
                    self.dialog = Some(Dialog::E2ee(Box::new(E2eeDialog::ShowMnemonic {
                        words: words.to_owned(),
                        generated: false,
                        written: true,
                    })));
                }
                (e, _) => self.banner = e.or_else(|| Some(t!("e2ee_no_mnemonic").into_owned())),
            },
            Call::EncryptFolder(path) => {
                if let Some(Dialog::E2ee(d)) = &mut self.dialog
                    && let E2eeDialog::Encrypt { busy, result, .. } = &mut **d
                    && busy.as_deref() == Some(path.as_str())
                {
                    *busy = None;
                    *result = Some(match error_of(v) {
                        None => Ok(path),
                        Some(e) => Err(e),
                    });
                }
            }
            _ => {}
        }
    }

    pub(super) fn e2ee_ui(&mut self, ui: &mut egui::Ui) {
        let Some(Dialog::E2ee(d)) = &mut self.dialog else {
            return;
        };
        let mut close = false;
        let mut send = None;
        match &mut **d {
            E2eeDialog::EnterMnemonic {
                account,
                text,
                busy,
                error,
            } => {
                ui.heading(t!("e2ee_enter_title"));
                ui.label(t!("e2ee_enter_text"));
                let r = ui.add(
                    egui::TextEdit::multiline(text)
                        .desired_rows(3)
                        .font(egui::TextStyle::Monospace)
                        .hint_text(t!("e2ee_enter_hint")),
                );
                if r.changed() {
                    *error = None;
                }
                if let Some(e) = error {
                    ui.colored_label(ui.visuals().error_fg_color, e.as_str());
                }
                let words = text.split_whitespace().count();
                ui.horizontal(|ui| {
                    if *busy {
                        ui.spinner();
                    } else if ui
                        .add_enabled(words == 12, egui::Button::new(t!("e2ee_enter_ok")))
                        .clicked()
                    {
                        *busy = true;
                        send = Some((
                            Call::E2eeSetup(account.clone()),
                            Request::E2eeSetup {
                                account: account.clone(),
                                // as generated: lower case, one space between words (the
                                // v1 metadata checksums use the words as stored)
                                mnemonic: Some(Secret(
                                    text.split_whitespace()
                                        .collect::<Vec<_>>()
                                        .join(" ")
                                        .to_lowercase(),
                                )),
                                generate: false,
                            },
                        ));
                    }
                    if ui.button(t!("wizard_cancel")).clicked() {
                        close = true;
                    }
                });
            }
            E2eeDialog::ShowMnemonic {
                words,
                generated,
                written,
            } => {
                ui.heading(t!("e2ee_mnemonic_title"));
                ui.label(t!("e2ee_mnemonic_text"));
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(words.as_str()).monospace().size(16.0),
                        )
                        .selectable(true),
                    );
                });
                ui.horizontal(|ui| {
                    if ui.button(t!("e2ee_copy")).clicked() {
                        ui.ctx().copy_text(words.clone());
                    }
                });
                if *generated {
                    ui.checkbox(written, t!("e2ee_written_down"));
                }
                if ui
                    .add_enabled(*written, egui::Button::new(t!("close")))
                    .clicked()
                {
                    close = true;
                }
            }
            E2eeDialog::Encrypt {
                account,
                root,
                subfolders,
                busy,
                result,
                cfapi_warning,
            } => {
                ui.heading(t!("e2ee_encrypt_title"));
                ui.label(t!("e2ee_encrypt_text"));
                if *cfapi_warning {
                    ui.colored_label(ui.visuals().warn_fg_color, t!("e2ee_encrypt_vfs_warning"));
                }
                ui.weak(nc_platform::paths::to_native_separators(root));
                match result {
                    Some(Ok(p)) => {
                        ui.label(t!("e2ee_encrypt_done", path = p.as_str()));
                    }
                    Some(Err(e)) => {
                        ui.colored_label(ui.visuals().error_fg_color, e.as_str());
                    }
                    None => {}
                }
                match subfolders {
                    None => {
                        ui.spinner();
                    }
                    Some(names) if names.is_empty() => {
                        ui.weak(t!("e2ee_encrypt_none"));
                    }
                    Some(names) => {
                        egui::ScrollArea::vertical()
                            .max_height(240.0)
                            .show(ui, |ui| {
                                for name in names.iter() {
                                    ui.horizontal(|ui| {
                                        ui.label(name);
                                        let path = std::path::Path::new(root.as_str())
                                            .join(name)
                                            .to_string_lossy()
                                            .into_owned();
                                        if busy.as_deref() == Some(path.as_str()) {
                                            ui.spinner();
                                        } else if ui
                                            .add_enabled(
                                                busy.is_none(),
                                                egui::Button::new(t!("e2ee_encrypt")),
                                            )
                                            .clicked()
                                        {
                                            *busy = Some(path.clone());
                                            *result = None;
                                            send = Some((
                                                Call::EncryptFolder(path.clone()),
                                                Request::EncryptFolder { path },
                                            ));
                                        }
                                    });
                                }
                            });
                    }
                }
                let _ = account;
                if ui.button(t!("close")).clicked() {
                    close = true;
                }
            }
        }
        if close {
            self.dialog = None;
        }
        if let Some((call, request)) = send {
            self.call(call, request);
        }
    }
}
