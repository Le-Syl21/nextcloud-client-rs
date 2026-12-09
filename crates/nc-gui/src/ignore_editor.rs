// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The ignore list editors (`IgnoreListEditor`, `IgnoreListTableWidget`):
//! the user's global `sync-exclude.lst` next to the configuration file, or
//! a folder's `.sync-exclude.lst`. One pattern per line; a leading `]`
//! allows the deletion of matching files ("Allow deletion"), a leading `#`
//! is a comment. The system patterns are shown read-only.

use std::path::PathBuf;

use rust_i18n::t;

pub struct IgnoreEditor {
    pub path: PathBuf,
    pub text: String,
    /// The global editor shows the system patterns too.
    pub global: bool,
    pub error: Option<String>,
}

pub enum Out {
    /// Saved: the engine reloads the configuration (global list).
    Saved {
        global: bool,
    },
    Close,
}

impl IgnoreEditor {
    pub fn open(path: PathBuf, global: bool) -> Self {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        Self {
            path,
            text,
            global,
            error: None,
        }
    }

    fn save(&mut self) -> Result<(), String> {
        let mut text = self.text.clone();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&self.path, text).map_err(|e| format!("{}: {e}", self.path.display()))
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) -> Option<Out> {
        let mut out = None;
        ui.heading(t!("ignore_title"));
        ui.label(t!("ignore_text"));
        ui.monospace(self.path.to_string_lossy());
        ui.add_space(4.0);
        egui::ScrollArea::vertical()
            .id_salt("ignore-text")
            .max_height(260.0)
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut self.text)
                        .code_editor()
                        .desired_rows(12)
                        .desired_width(f32::INFINITY),
                );
            });
        if self.global {
            egui::CollapsingHeader::new(t!("ignore_system")).show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("ignore-system")
                    .max_height(160.0)
                    .show(ui, |ui| {
                        ui.monospace(nc_journal::exclude::DEFAULT_SYNC_EXCLUDE_LST);
                    });
            });
        }
        if let Some(e) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        ui.horizontal(|ui| {
            if ui.button(t!("wizard_cancel")).clicked() {
                out = Some(Out::Close);
            }
            if ui.button(t!("ignore_save")).clicked() {
                match self.save() {
                    Ok(()) => {
                        out = Some(Out::Saved {
                            global: self.global,
                        })
                    }
                    Err(e) => self.error = Some(e),
                }
            }
        });
        out
    }
}
