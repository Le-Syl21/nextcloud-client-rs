// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The account wizard (`AccountWizardController`): the server page, the
//! browser page of Login Flow v2, the password page, and the sync options
//! page. The same browser page re-authenticates an account whose app
//! password was rejected (`BrowserReAuthWindow`).
//!
//! The wizard only holds state and draws it; what it wants done comes back
//! from [`Wizard::ui`] as [`Out`] values the application turns into engine
//! requests, and the answers come back through the `on_*` methods.

use std::path::{Path, PathBuf};

use rust_i18n::t;
use serde_json::Value;

use crate::selective::{self, Mode, Tree};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Server,
    /// Waiting for the user to grant access in the browser.
    Browser {
        login: Option<u64>,
        url: Option<String>,
    },
    /// User name and password (or app password).
    Password,
    /// Where and what to synchronize, for a new account.
    SyncOptions {
        account: String,
    },
}

/// What the wizard asks the application to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Out {
    StartLogin(String),
    CancelLogin(u64),
    AddAccount {
        server: String,
        user: String,
        password: String,
    },
    ListRemote(String),
    AddFolder {
        account: String,
        local: String,
        exclude: Vec<String>,
        /// `_syncMode == VirtualFiles` (`createSyncFolder`).
        virtual_files: bool,
    },
    OpenUrl(String),
    CopyText(String),
    PickFolder,
    /// The account was re-authenticated: sign it in again.
    SignIn(String),
    /// Close the wizard; the account (if any) is shown.
    Close(Option<String>),
}

pub struct Wizard {
    pub step: Step,
    pub server: String,
    pub user: String,
    pub password: String,
    pub error: Option<String>,
    pub busy: bool,
    /// The account being re-authenticated.
    pub reauth: Option<String>,
    pub local: String,
    pub choose: bool,
    /// `canUseVirtualFiles()`: the "Virtual files" choice is offered
    /// (`showVirtualFilesOption` and a VFS mode available). Set by the
    /// application from the daemon's settings.
    pub vfs_offer: bool,
    /// `_syncMode == VirtualFiles`, the default when offered
    /// (`AccountWizardController` constructor).
    pub virtual_files: bool,
    pub tree: Option<Tree>,
    pub copied: bool,
    /// Local folders already synchronized (to pick a free default).
    pub used: Vec<String>,
}

/// Adds `https://` to an address without a scheme (`OwncloudSetupPage`).
pub fn normalize_server(input: &str) -> String {
    let s = input.trim().trim_end_matches('/');
    if s.is_empty() || s.contains("://") {
        s.to_owned()
    } else {
        format!("https://{s}")
    }
}

/// `FolderMan::findGoodPathForNewSyncFolder` with the default folder name
/// (`Theme::defaultClientFolder`): `~/Nextcloud`, then `~/Nextcloud2`, …
/// skipping folders already synchronized or not empty.
pub fn default_local_folder(home: &Path, used: &[String]) -> String {
    let free = |p: &PathBuf| {
        let s = p.to_string_lossy();
        let in_use = used
            .iter()
            .any(|u| u.trim_end_matches('/') == s.trim_end_matches('/'));
        let empty = std::fs::read_dir(p).map_or(true, |mut d| d.next().is_none());
        !in_use && empty
    };
    let mut candidate = home.join("Nextcloud");
    let mut n = 2;
    while !free(&candidate) && n < 100 {
        candidate = home.join(format!("Nextcloud{n}"));
        n += 1;
    }
    candidate.to_string_lossy().into_owned()
}

impl Wizard {
    pub fn new(used: Vec<String>) -> Self {
        Self {
            step: Step::Server,
            server: String::new(),
            user: String::new(),
            password: String::new(),
            error: None,
            busy: false,
            reauth: None,
            local: String::new(),
            choose: false,
            vfs_offer: false,
            virtual_files: false,
            tree: None,
            copied: false,
            used,
        }
    }

    /// The re-authentication window of an account: the browser page for
    /// its server, started at once.
    pub fn reauth(account: &str, user: &str, server: &str) -> (Self, Out) {
        let mut w = Self::new(Vec::new());
        w.reauth = Some(account.to_owned());
        w.user = user.to_owned();
        w.server = server.to_owned();
        w.step = Step::Browser {
            login: None,
            url: None,
        };
        w.busy = true;
        (w, Out::StartLogin(server.to_owned()))
    }

    /// The wizard of an `nc://login/server:<url>` link
    /// (`startQmlWizardForLoginFlow`): the browser page for that server,
    /// started at once.
    pub fn login(server: &str, used: Vec<String>) -> (Self, Out) {
        let mut w = Self::new(used);
        w.server = server.to_owned();
        w.step = Step::Browser {
            login: None,
            url: None,
        };
        w.busy = true;
        (w, Out::StartLogin(server.to_owned()))
    }

    /// The answer to `start-login`.
    pub fn on_login_started(&mut self, v: &Value) -> Vec<Out> {
        self.busy = false;
        if v["ok"] != true {
            self.error = Some(v["error"].as_str().unwrap_or("error").to_owned());
            self.step = Step::Server;
            return Vec::new();
        }
        let url = v["login_url"].as_str().map(str::to_owned);
        self.step = Step::Browser {
            login: v["login"].as_u64(),
            url: url.clone(),
        };
        // upstream opens the browser at once
        url.map(Out::OpenUrl).into_iter().collect()
    }

    /// A `login-finished` event; ignored when it is not this wizard's.
    pub fn on_login_finished(
        &mut self,
        login: u64,
        account: Option<&str>,
        error: Option<&str>,
        home: &Path,
    ) -> Vec<Out> {
        let Step::Browser { login: Some(l), .. } = &self.step else {
            return Vec::new();
        };
        if *l != login {
            return Vec::new();
        }
        match (account, error) {
            (Some(a), _) => self.account_ready(a, home),
            (None, Some("cancelled")) => Vec::new(),
            (None, e) => {
                self.error = Some(e.unwrap_or("error").to_owned());
                self.step = Step::Server;
                Vec::new()
            }
        }
    }

    /// The answer to `add-account`.
    pub fn on_account_added(&mut self, v: &Value, home: &Path) -> Vec<Out> {
        self.busy = false;
        match v["account"].as_str() {
            Some(a) if v["ok"] == true => {
                let a = a.to_owned();
                self.account_ready(&a, home)
            }
            _ => {
                self.error = Some(v["error"].as_str().unwrap_or("error").to_owned());
                Vec::new()
            }
        }
    }

    fn account_ready(&mut self, account: &str, home: &Path) -> Vec<Out> {
        self.error = None;
        self.password.clear();
        if let Some(a) = self.reauth.take() {
            return vec![Out::SignIn(a.clone()), Out::Close(Some(a))];
        }
        self.local = default_local_folder(home, &self.used);
        // AccountWizardController: VirtualFiles by default when offered
        self.virtual_files = self.vfs_offer;
        self.step = Step::SyncOptions {
            account: account.to_owned(),
        };
        Vec::new()
    }

    /// The answer to `add-folder` (the wizard's last step).
    pub fn on_folder_added(&mut self, v: &Value) -> Vec<Out> {
        self.busy = false;
        if v["ok"] == true {
            let account = match &self.step {
                Step::SyncOptions { account } => Some(account.clone()),
                _ => None,
            };
            vec![Out::Close(account)]
        } else {
            self.error = Some(v["error"].as_str().unwrap_or("error").to_owned());
            Vec::new()
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) -> Vec<Out> {
        let mut out = Vec::new();
        match self.step.clone() {
            Step::Server => self.server_page(ui, &mut out),
            Step::Browser { login, url } => self.browser_page(ui, login, url, &mut out),
            Step::Password => self.password_page(ui, &mut out),
            Step::SyncOptions { account } => self.sync_options_page(ui, &account, &mut out),
        }
        if let Some(e) = &self.error {
            ui.add_space(8.0);
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        out
    }

    fn server_page(&mut self, ui: &mut egui::Ui, out: &mut Vec<Out>) {
        ui.heading(t!("wizard_title"));
        ui.add_space(8.0);
        let label = ui.label(t!("wizard_server"));
        let r = ui
            .add(
                egui::TextEdit::singleline(&mut self.server)
                    .hint_text("https://cloud.example.com")
                    .desired_width(f32::INFINITY),
            )
            .labelled_by(label.id);
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        ui.add_space(8.0);
        let ready = !self.server.trim().is_empty() && !self.busy;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(ready, egui::Button::new(t!("wizard_log_in")))
                .clicked()
                || (enter && ready)
            {
                self.server = normalize_server(&self.server);
                self.error = None;
                self.busy = true;
                out.push(Out::StartLogin(self.server.clone()));
            }
            if ui
                .add_enabled(ready, egui::Button::new(t!("wizard_use_password")))
                .clicked()
            {
                self.server = normalize_server(&self.server);
                self.error = None;
                self.step = Step::Password;
            }
            if self.busy {
                ui.spinner();
                ui.label(t!("wizard_checking"));
            }
        });
        ui.add_space(12.0);
        if ui.button(t!("wizard_cancel")).clicked() {
            out.push(Out::Close(None));
        }
    }

    fn browser_page(
        &mut self,
        ui: &mut egui::Ui,
        login: Option<u64>,
        url: Option<String>,
        out: &mut Vec<Out>,
    ) {
        if self.reauth.is_some() {
            ui.heading(t!("reauth_title"));
            ui.label(t!("reauth_text", account = self.user, server = self.server));
        } else {
            ui.heading(t!("wizard_browser_title"));
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.spinner();
            if self.copied {
                ui.label(t!("wizard_link_copied"));
            } else {
                ui.label(t!("wizard_waiting"));
            }
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button(t!("wizard_cancel")).clicked() {
                if let Some(l) = login {
                    out.push(Out::CancelLogin(l));
                }
                if self.reauth.is_some() {
                    out.push(Out::Close(None));
                } else {
                    self.step = Step::Server;
                    self.busy = false;
                }
            }
            if let Some(u) = &url {
                if ui.button(t!("wizard_copy_link")).clicked() {
                    self.copied = true;
                    out.push(Out::CopyText(u.clone()));
                }
                if ui.button(t!("wizard_open_browser")).clicked() {
                    out.push(Out::OpenUrl(u.clone()));
                }
            }
        });
        // the link itself, for a browser on another machine
        if let Some(u) = &url {
            ui.add_space(4.0);
            ui.add(egui::Label::new(egui::RichText::new(u).small().weak()).wrap());
        }
    }

    fn password_page(&mut self, ui: &mut egui::Ui, out: &mut Vec<Out>) {
        ui.heading(t!("wizard_password_title"));
        ui.label(&self.server);
        ui.add_space(8.0);
        let mut submit = false;
        egui::Grid::new("password")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                let l = ui.label(t!("wizard_user"));
                ui.text_edit_singleline(&mut self.user).labelled_by(l.id);
                ui.end_row();
                let l = ui.label(t!("wizard_password"));
                let r = ui
                    .add(egui::TextEdit::singleline(&mut self.password).password(true))
                    .labelled_by(l.id);
                submit = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.end_row();
            });
        ui.weak(t!("wizard_password_hint"));
        ui.add_space(8.0);
        let ready = !self.user.trim().is_empty() && !self.password.is_empty() && !self.busy;
        ui.horizontal(|ui| {
            if ui.button(t!("wizard_back")).clicked() {
                self.step = Step::Server;
            }
            if ui
                .add_enabled(ready, egui::Button::new(t!("wizard_log_in")))
                .clicked()
                || (submit && ready)
            {
                self.busy = true;
                self.error = None;
                out.push(Out::AddAccount {
                    server: self.server.clone(),
                    user: self.user.trim().to_owned(),
                    password: self.password.clone(),
                });
            }
            if self.busy {
                ui.spinner();
            }
        });
    }

    fn sync_options_page(&mut self, ui: &mut egui::Ui, account: &str, out: &mut Vec<Out>) {
        ui.heading(t!("wizard_sync_title"));
        ui.label(t!("wizard_account_added", server = self.server));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let l = ui.label(t!("wizard_local_folder"));
            ui.add(egui::TextEdit::singleline(&mut self.local).desired_width(280.0))
                .labelled_by(l.id);
            if ui.button(t!("wizard_choose")).clicked() {
                out.push(Out::PickFolder);
            }
        });
        if let Ok(mut d) = std::fs::read_dir(&self.local)
            && d.next().is_some()
        {
            ui.colored_label(ui.visuals().warn_fg_color, t!("wizard_folder_not_empty"));
        }
        ui.add_space(8.0);
        // SyncOptionsPage.qml: "Virtual files" first, when offered
        if self.vfs_offer {
            ui.radio_value(
                &mut self.virtual_files,
                true,
                format!(
                    "{} — {}",
                    t!("wizard_virtual_files"),
                    t!("wizard_virtual_files_description")
                ),
            );
        } else {
            self.virtual_files = false;
        }
        if ui
            .radio(
                !self.virtual_files && !self.choose,
                t!("wizard_sync_everything"),
            )
            .clicked()
        {
            self.virtual_files = false;
            self.choose = false;
        }
        if ui
            .radio(!self.virtual_files && self.choose, t!("wizard_choose_what"))
            .clicked()
        {
            self.virtual_files = false;
            self.choose = true;
        }
        if self.choose && !self.virtual_files {
            let tree = self
                .tree
                .get_or_insert_with(|| Tree::new("/", Mode::Check, Vec::<String>::new()));
            egui::Frame::group(ui.style()).show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(220.0)
                    .show(ui, |ui| {
                        for p in tree.ui(ui) {
                            out.push(Out::ListRemote(p));
                        }
                    });
            });
        }
        // requiredLocalSpace(): nothing to show for virtual files
        if let Some(size) = self
            .tree
            .as_ref()
            .and_then(Tree::estimated_size)
            .filter(|_| !self.virtual_files)
        {
            let size = if self.choose {
                size
            } else {
                self.tree
                    .as_ref()
                    .and_then(|t| t.nodes.get(&t.root))
                    .map_or(size, |n| n.size)
            };
            ui.weak(t!("wizard_size", size = selective::human_size(size)));
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button(t!("wizard_later")).clicked() {
                out.push(Out::Close(Some(account.to_owned())));
            }
            let ready = !self.local.trim().is_empty() && !self.busy;
            if ui
                .add_enabled(ready, egui::Button::new(t!("wizard_done")))
                .clicked()
            {
                self.busy = true;
                self.error = None;
                let exclude = if self.choose && !self.virtual_files {
                    self.tree
                        .as_ref()
                        .map(|t| t.blacklist.iter().cloned().collect())
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                out.push(Out::AddFolder {
                    account: account.to_owned(),
                    local: self.local.trim().to_owned(),
                    exclude,
                    virtual_files: self.virtual_files,
                });
            }
            if self.busy {
                ui.spinner();
            }
        });
        // the size of everything, for the label above
        if self.tree.is_none() {
            let mut t = Tree::new("/", Mode::Check, Vec::<String>::new());
            for p in t.wanted() {
                out.push(Out::ListRemote(p));
            }
            self.tree = Some(t);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn server_addresses() {
        assert_eq!(
            normalize_server(" cloud.example.com/ "),
            "https://cloud.example.com"
        );
        assert_eq!(
            normalize_server("http://127.0.0.1:18080"),
            "http://127.0.0.1:18080"
        );
    }

    #[test]
    fn default_folder_skips_used_and_full() {
        let home = tempfile::tempdir().unwrap();
        let first = home.path().join("Nextcloud");
        assert_eq!(
            default_local_folder(home.path(), &[]),
            first.to_string_lossy()
        );
        let used = vec![first.to_string_lossy().into_owned()];
        assert!(default_local_folder(home.path(), &used).ends_with("Nextcloud2"));
        std::fs::create_dir_all(home.path().join("Nextcloud2/x")).unwrap();
        assert!(default_local_folder(home.path(), &used).ends_with("Nextcloud3"));
    }

    #[test]
    fn virtual_files_choice() {
        let home = tempfile::tempdir().unwrap();
        let mut w = Wizard::new(Vec::new());
        w.vfs_offer = true;
        w.on_login_started(&json!({"ok": true, "login": 1, "login_url": "u"}));
        w.on_login_finished(1, Some("0"), None, home.path());
        // offered: virtual files is the default sync mode
        assert!(w.virtual_files);

        let mut w = Wizard::new(Vec::new());
        w.on_login_started(&json!({"ok": true, "login": 1, "login_url": "u"}));
        w.on_login_finished(1, Some("0"), None, home.path());
        assert!(!w.virtual_files);
    }

    #[test]
    fn login_flow() {
        let home = tempfile::tempdir().unwrap();
        let mut w = Wizard::new(Vec::new());
        let out =
            w.on_login_started(&json!({"ok": true, "login": 3, "login_url": "https://x/login"}));
        assert_eq!(out, vec![Out::OpenUrl("https://x/login".to_owned())]);
        assert!(
            w.on_login_finished(2, Some("0"), None, home.path())
                .is_empty()
        );
        assert!(matches!(w.step, Step::Browser { .. }));
        w.on_login_finished(3, Some("0"), None, home.path());
        assert_eq!(
            w.step,
            Step::SyncOptions {
                account: "0".to_owned()
            }
        );

        let (mut r, start) = Wizard::reauth("1", "alice", "https://x");
        assert_eq!(start, Out::StartLogin("https://x".to_owned()));
        r.on_login_started(&json!({"ok": true, "login": 4, "login_url": "u"}));
        let out = r.on_login_finished(4, Some("1"), None, home.path());
        assert_eq!(
            out,
            vec![
                Out::SignIn("1".to_owned()),
                Out::Close(Some("1".to_owned()))
            ]
        );
    }
}
