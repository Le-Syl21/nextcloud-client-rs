// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! "Add Folder Sync Connection" (`FolderWizard`): the local folder, the
//! remote folder (a tree with "Create folder" and "Refresh"), then what to
//! synchronize in it. The engine checks the local path
//! (`checkPathValidityForNewFolder`) when the folder is added; the remote
//! page warns about folders already synchronized like
//! `FolderWizardRemotePath::checkAndRaiseWarning`. The last page offers
//! virtual files like `FolderWizardSelectiveSync` when
//! `Theme::showVirtualFilesOption()` (suffix mode only with
//! `showExperimentalOptions`, `docs/vfs-plan.md` D8).

use rust_i18n::t;
use serde_json::Value;

use crate::selective::{Mode, Tree};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Local,
    Remote,
    Selective,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Out {
    ListRemote(String),
    CreateRemoteFolder(String),
    PickFolder,
    AddFolder {
        local: String,
        remote: String,
        exclude: Vec<String>,
        virtual_files: bool,
    },
    Close,
}

pub struct FolderWizard {
    pub account: String,
    pub page: Page,
    pub local: String,
    pub remote: Tree,
    pub selective: Option<Tree>,
    pub new_folder: String,
    /// Remote paths (relative to the DAV root) already synchronized by this
    /// account.
    pub synced: Vec<String>,
    pub error: Option<String>,
    pub busy: bool,
    /// The virtual files checkbox, when offered: `Some(experimental)`
    /// (suffix mode is experimental, the Windows Cloud Files API is not).
    pub vfs_offer: Option<bool>,
    /// "Use virtual files instead of downloading content immediately".
    pub use_virtual_files: bool,
    /// The experimental feature question is open
    /// (`Utility::askExperimentalVirtualFilesFeature`).
    pub asking_experimental: bool,
}

/// `Utility::askExperimentalVirtualFilesFeature` for suffix mode
/// (`guiutility.cpp:127-146`): `Some(true)` to enable, `Some(false)` for
/// "Stay safe".
pub fn experimental_question(ui: &mut egui::Ui) -> Option<bool> {
    let mut answer = None;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.strong(t!("vfs_experimental_title"));
        ui.label(t!(
            "vfs_experimental_text",
            suffix = nc_daemon::ui_event::APPLICATION_DOTVIRTUALFILE_SUFFIX
        ));
        ui.horizontal(|ui| {
            if ui.button(t!("vfs_stay_safe")).clicked() {
                answer = Some(false);
            }
            if ui.button(t!("vfs_experimental_button")).clicked() {
                answer = Some(true);
            }
        });
    });
    answer
}

/// `FolderWizardRemotePath::checkAndRaiseWarning`: the folder, a parent or
/// a child of it already synchronized.
pub fn remote_warning(selected: &str, synced: &[String]) -> Option<String> {
    let sel = format!("/{}", selected.trim_matches('/'));
    let sel = if sel == "/" { sel } else { format!("{sel}/") };
    for s in synced {
        let s = format!("/{}", s.trim_matches('/'));
        let s = if s == "/" { s } else { format!("{s}/") };
        if s == sel {
            return Some(t!("folder_wizard_already_synced", path = s).into_owned());
        }
        if sel.starts_with(&s) {
            return Some(t!("folder_wizard_parent_synced", path = s).into_owned());
        }
        if s.starts_with(&sel) {
            return Some(t!("folder_wizard_child_synced", path = s).into_owned());
        }
    }
    None
}

impl FolderWizard {
    /// `vfs_offer`: see [`FolderWizard::vfs_offer`].
    pub fn new(account: &str, synced: Vec<String>, vfs_offer: Option<bool>) -> Self {
        let mut remote = Tree::new("/", Mode::Pick, Vec::<String>::new());
        remote.selected = Some(String::new());
        Self {
            account: account.to_owned(),
            page: Page::Local,
            local: String::new(),
            remote,
            selective: None,
            new_folder: String::new(),
            synced,
            error: None,
            busy: false,
            vfs_offer,
            // checked by default only for the Windows Cloud Files API
            use_virtual_files: vfs_offer == Some(false),
            asking_experimental: false,
        }
    }

    fn selected(&self) -> String {
        self.remote.selected.clone().unwrap_or_default()
    }

    /// The answer to "Create folder": the new folder is selected and its
    /// parent listed again.
    pub fn on_created(&mut self, v: &Value) -> Vec<Out> {
        self.busy = false;
        if v["ok"] != true {
            self.error = Some(v["error"].as_str().unwrap_or("error").to_owned());
            return Vec::new();
        }
        let path = v["path"].as_str().unwrap_or_default().to_owned();
        let parent = path.rsplit_once('/').map_or("", |(p, _)| p).to_owned();
        self.new_folder.clear();
        self.remote.reload(&parent);
        self.remote.selected = Some(path);
        vec![Out::ListRemote(parent)]
    }

    pub fn on_added(&mut self, v: &Value) -> Vec<Out> {
        self.busy = false;
        if v["ok"] == true {
            vec![Out::Close]
        } else {
            self.error = Some(v["error"].as_str().unwrap_or("error").to_owned());
            // a bad local path is fixed on the first page
            self.page = Page::Local;
            Vec::new()
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) -> Vec<Out> {
        let mut out = Vec::new();
        ui.heading(t!("folder_wizard_title"));
        ui.add_space(8.0);
        match self.page {
            Page::Local => {
                ui.label(t!("folder_wizard_local"));
                ui.horizontal(|ui| {
                    let l = ui.label(t!("wizard_local_folder"));
                    ui.add(egui::TextEdit::singleline(&mut self.local).desired_width(300.0))
                        .labelled_by(l.id);
                    if ui.button(t!("wizard_choose")).clicked() {
                        out.push(Out::PickFolder);
                    }
                });
            }
            Page::Remote => {
                ui.label(t!("folder_wizard_remote"));
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(240.0)
                        .show(ui, |ui| {
                            for p in self.remote.ui(ui) {
                                out.push(Out::ListRemote(p));
                            }
                        });
                });
                ui.horizontal(|ui| {
                    let l = ui.label(t!("folder_wizard_new_folder"));
                    ui.text_edit_singleline(&mut self.new_folder)
                        .labelled_by(l.id);
                    let name = self.new_folder.trim().trim_matches('/');
                    if ui
                        .add_enabled(
                            !name.is_empty() && !self.busy,
                            egui::Button::new(t!("folder_wizard_create")),
                        )
                        .clicked()
                    {
                        let parent = self.selected();
                        let path = if parent.is_empty() {
                            name.to_owned()
                        } else {
                            format!("{parent}/{name}")
                        };
                        self.busy = true;
                        self.error = None;
                        out.push(Out::CreateRemoteFolder(path));
                    }
                    if ui.button(t!("folder_wizard_refresh")).clicked() {
                        let root = self.remote.root.clone();
                        self.remote = Tree::new(&root, Mode::Pick, Vec::<String>::new());
                        self.remote.selected = Some(String::new());
                    }
                });
                ui.label(t!(
                    "folder_wizard_selected",
                    path = format!("/{}", self.selected())
                ));
                if let Some(w) = remote_warning(&self.selected(), &self.synced) {
                    ui.colored_label(ui.visuals().warn_fg_color, w);
                }
            }
            Page::Selective => {
                ui.label(t!("selective_text"));
                let root = self.selected();
                let tree = self
                    .selective
                    .get_or_insert_with(|| Tree::new(&root, Mode::Check, Vec::<String>::new()));
                // the tree is disabled while virtual files are checked
                ui.add_enabled_ui(!self.use_virtual_files, |ui| {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(240.0)
                            .show(ui, |ui| {
                                for p in tree.ui(ui) {
                                    out.push(Out::ListRemote(p));
                                }
                            });
                    });
                });
                // folderwizard.cpp:619-625: no virtual files for a drive root
                let drive_root = cfg!(windows)
                    && nc_platform::paths::is_path_windows_drive_partition_root(self.local.trim());
                if self.vfs_offer.is_some() && drive_root {
                    self.use_virtual_files = false;
                    ui.add_enabled(
                        false,
                        egui::Checkbox::new(&mut false, t!("vfs_drive_root")),
                    );
                } else if let Some(experimental) = self.vfs_offer {
                    let text = t!(
                        "vfs_use_virtual_files",
                        experimental = if experimental {
                            t!("vfs_experimental")
                        } else {
                            "".into()
                        }
                    );
                    if ui
                        .checkbox(&mut self.use_virtual_files, text.trim_end())
                        .clicked()
                        && self.use_virtual_files
                        && experimental
                    {
                        // virtualFilesCheckboxClicked
                        self.asking_experimental = true;
                    }
                    if self.asking_experimental
                        && let Some(enable) = experimental_question(ui)
                    {
                        self.asking_experimental = false;
                        if !enable {
                            self.use_virtual_files = false;
                        }
                    }
                }
            }
        }
        if let Some(e) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button(t!("wizard_cancel")).clicked() {
                out.push(Out::Close);
            }
            if self.page != Page::Local && ui.button(t!("wizard_back")).clicked() {
                self.page = match self.page {
                    Page::Selective => Page::Remote,
                    _ => Page::Local,
                };
            }
            match self.page {
                Page::Local => {
                    if ui
                        .add_enabled(
                            !self.local.trim().is_empty(),
                            egui::Button::new(t!("wizard_next")),
                        )
                        .clicked()
                    {
                        self.error = None;
                        self.page = Page::Remote;
                    }
                }
                Page::Remote => {
                    let blocked =
                        remote_warning(&self.selected(), &self.synced).is_some_and(|_| {
                            self.synced
                                .iter()
                                .any(|s| s.trim_matches('/') == self.selected())
                        });
                    if ui
                        .add_enabled(!blocked, egui::Button::new(t!("wizard_next")))
                        .clicked()
                    {
                        if self
                            .selective
                            .as_ref()
                            .is_some_and(|t| t.root != self.selected())
                        {
                            self.selective = None;
                        }
                        self.page = Page::Selective;
                    }
                }
                Page::Selective => {
                    if ui
                        .add_enabled(
                            !self.busy && !self.asking_experimental,
                            egui::Button::new(t!("wizard_done")),
                        )
                        .clicked()
                    {
                        self.busy = true;
                        self.error = None;
                        // validatePage: no blacklist with virtual files
                        let virtual_files = self.vfs_offer.is_some() && self.use_virtual_files;
                        out.push(Out::AddFolder {
                            local: self.local.trim().to_owned(),
                            remote: format!("/{}", self.selected()),
                            exclude: if virtual_files {
                                Vec::new()
                            } else {
                                self.selective
                                    .as_ref()
                                    .map(|t| t.blacklist.iter().cloned().collect())
                                    .unwrap_or_default()
                            },
                            virtual_files,
                        });
                    }
                }
            }
            if self.busy {
                ui.spinner();
            }
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warnings() {
        crate::i18n::apply(Some("en"));
        let synced = vec!["/".to_owned()];
        assert!(remote_warning("Docs", &synced).unwrap().contains("parent"));
        let synced = vec!["/Docs".to_owned()];
        assert!(remote_warning("Docs", &synced).unwrap().contains("already"));
        assert!(remote_warning("", &synced).unwrap().contains("subfolder"));
        assert!(remote_warning("Photos", &synced).is_none());
    }
}
