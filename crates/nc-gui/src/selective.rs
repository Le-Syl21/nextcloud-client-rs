// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The remote folder tree with tri-state checkboxes of the selective sync
//! dialog and of the wizard's "Choose what to sync"
//! (`SelectiveSyncWidget`), and the single-selection tree of the folder
//! wizard's remote page (`FolderWizardRemotePath`), and the subfolders of
//! a virtual files folder with their "Availability" menu (the folder
//! tree of `AccountSettings`, `slotSubfolderContextMenuRequested`).
//!
//! Folders are loaded one level at a time with `list-remote`; the widget
//! asks for a listing by returning its path from [`Tree::ui`], and gets it
//! back through [`Tree::loaded`]. The selective sync paths
//! (`blacklist`) are relative to the tree's root (the sync folder's remote
//! path) and end with a slash, like the journal's lists.

use std::collections::{BTreeMap, BTreeSet};

use rust_i18n::t;
use serde_json::Value;

/// One remote folder.
#[derive(Clone, Debug, Default)]
pub struct Node {
    /// The size in bytes (`oc:size`), -1 when unknown.
    pub size: i64,
    /// The subfolders' paths (relative to the DAV root), once listed.
    pub children: Option<Vec<String>>,
    pub loading: bool,
    pub error: Option<String>,
}

/// What a tree shows checkboxes for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Tri-state checkboxes (selective sync).
    Check,
    /// One selected folder (the folder wizard).
    Pick,
    /// An "Availability" menu per folder (virtual files).
    Availability,
}

/// A choice of an "Availability" menu (`slotSetSubFolderAvailability`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvailabilityChoice {
    /// The folder, relative to the tree's root, without slashes.
    pub path: String,
    /// "Make always available locally" (else "Free up local space").
    pub always_local: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckState {
    Checked,
    Partial,
    Unchecked,
}

/// A lazily loaded remote folder tree.
#[derive(Clone, Debug)]
pub struct Tree {
    /// The root's path relative to the DAV root, without slashes ("" for
    /// the user's root).
    pub root: String,
    pub nodes: BTreeMap<String, Node>,
    /// Excluded folders, relative to the root, with a trailing slash.
    pub blacklist: BTreeSet<String>,
    /// The picked folder (Pick mode), relative to the DAV root.
    pub selected: Option<String>,
    pub mode: Mode,
    /// The root's quota (bytes used, bytes available), when the server
    /// sent it.
    pub quota: Option<(i64, i64)>,
    /// The "Availability" choices made since the last call (Availability
    /// mode).
    pub choices: Vec<AvailabilityChoice>,
}

/// Formats a byte count like upstream's `Utility::octetsToString`.
pub fn human_size(bytes: i64) -> String {
    if bytes < 0 {
        return String::new();
    }
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if v < 10.0 {
        format!("{v:.1} {}", UNITS[unit])
    } else {
        format!("{v:.0} {}", UNITS[unit])
    }
}

fn name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

impl Tree {
    pub fn new(root: &str, mode: Mode, blacklist: impl IntoIterator<Item = String>) -> Self {
        let root = root.trim_matches('/').to_owned();
        let mut nodes = BTreeMap::new();
        nodes.insert(
            root.clone(),
            Node {
                size: -1,
                ..Node::default()
            },
        );
        Self {
            root,
            nodes,
            blacklist: blacklist.into_iter().map(|p| normalize(&p)).collect(),
            selected: None,
            mode,
            quota: None,
            choices: Vec::new(),
        }
    }

    /// The path of a folder relative to the root, without slashes.
    pub fn relative_path(&self, path: &str) -> String {
        self.relative(path).trim_end_matches('/').to_owned()
    }

    /// The path of a folder relative to the root, with a trailing slash
    /// (a blacklist entry).
    fn relative(&self, path: &str) -> String {
        let rel = if self.root.is_empty() {
            path
        } else {
            path.strip_prefix(&self.root)
                .map(|r| r.trim_start_matches('/'))
                .unwrap_or(path)
        };
        format!("{rel}/")
    }

    /// The listing paths still to request (the root at first).
    pub fn wanted(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(n) = self.nodes.get_mut(&self.root)
            && n.children.is_none()
            && !n.loading
            && n.error.is_none()
        {
            n.loading = true;
            out.push(self.root.clone());
        }
        out
    }

    /// Takes in a `list-remote` answer for `path`.
    pub fn loaded(&mut self, path: &str, response: &Value) {
        let path = path.trim_matches('/').to_owned();
        if response["ok"] != true {
            let node = self.nodes.entry(path).or_default();
            node.loading = false;
            node.error = Some(response["error"].as_str().unwrap_or("error").to_owned());
            return;
        }
        let mut children = Vec::new();
        for e in response["entries"].as_array().into_iter().flatten() {
            let Some(p) = e["path"].as_str() else {
                continue;
            };
            let size = e["size"].as_i64().unwrap_or(-1);
            let node = self.nodes.entry(p.to_owned()).or_default();
            node.size = size;
            children.push(p.to_owned());
        }
        if path == self.root
            && let (Some(u), Some(a)) = (
                response["quota_used"].as_i64(),
                response["quota_available"].as_i64(),
            )
        {
            self.quota = Some((u, a));
        }
        let node = self.nodes.entry(path).or_default();
        node.loading = false;
        node.error = None;
        if let Some(s) = response["size"].as_i64() {
            node.size = s;
        }
        node.children = Some(children);
    }

    /// Forgets a folder's listing so it is requested again (Refresh).
    pub fn reload(&mut self, path: &str) {
        if let Some(n) = self.nodes.get_mut(path.trim_matches('/')) {
            n.children = None;
            n.loading = false;
            n.error = None;
        }
    }

    pub fn state(&self, path: &str) -> CheckState {
        let rel = self.relative(path);
        if self.blacklist.iter().any(|b| rel.starts_with(b.as_str())) {
            return CheckState::Unchecked;
        }
        if self.blacklist.iter().any(|b| b.starts_with(&rel)) {
            return CheckState::Partial;
        }
        CheckState::Checked
    }

    /// Checks or unchecks a folder (`SelectiveSyncWidget::slotItemChanged`):
    /// checking a folder under an excluded one excludes its siblings
    /// instead, level by level.
    pub fn toggle(&mut self, path: &str) {
        let rel = self.relative(path);
        match self.state(path) {
            CheckState::Checked | CheckState::Partial => {
                self.blacklist.retain(|b| !b.starts_with(&rel));
                self.blacklist.insert(rel);
            }
            CheckState::Unchecked => {
                // the excluded ancestor (or the folder itself)
                let Some(ancestor) = self
                    .blacklist
                    .iter()
                    .find(|b| rel.starts_with(b.as_str()))
                    .cloned()
                else {
                    return;
                };
                self.blacklist.remove(&ancestor);
                // walk down from the ancestor to the folder, excluding the
                // siblings on the way
                let mut level = self.absolute(&ancestor);
                let target = path.trim_matches('/').to_owned();
                while level != target {
                    let next = target[..target.len()]
                        .strip_prefix(&format!("{level}/"))
                        .and_then(|rest| rest.split('/').next())
                        .map(|seg| format!("{level}/{seg}"));
                    let Some(next) = next else { break };
                    if let Some(children) = self.nodes.get(&level).and_then(|n| n.children.clone())
                    {
                        for c in children {
                            if c != next {
                                self.blacklist.insert(self.relative(&c));
                            }
                        }
                    }
                    level = next;
                }
            }
        }
    }

    /// A blacklist entry back to a path relative to the DAV root.
    fn absolute(&self, rel: &str) -> String {
        let rel = rel.trim_end_matches('/');
        if self.root.is_empty() {
            rel.to_owned()
        } else {
            format!("{}/{rel}", self.root)
        }
    }

    /// The estimated size of what is synchronized (`estimatedSize`).
    pub fn estimated_size(&self) -> Option<i64> {
        let root = self.nodes.get(&self.root)?;
        if root.size < 0 {
            return None;
        }
        let excluded: i64 = self
            .blacklist
            .iter()
            .filter_map(|b| self.nodes.get(&self.absolute(b)))
            .map(|n| n.size.max(0))
            .sum();
        Some((root.size - excluded).max(0))
    }

    /// Draws the tree; returns the folders to list (expanded for the first
    /// time).
    pub fn ui(&mut self, ui: &mut egui::Ui) -> Vec<String> {
        let mut wanted = self.wanted();
        let root = self.root.clone();
        let error = self.nodes.get(&root).and_then(|n| n.error.clone());
        if let Some(e) = error {
            ui.colored_label(ui.visuals().error_fg_color, e);
            return wanted;
        }
        match self.nodes.get(&root).and_then(|n| n.children.clone()) {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(t!("selective_loading"));
                });
            }
            Some(c) if c.is_empty() && self.mode != Mode::Pick => {
                ui.label(t!("selective_empty"));
            }
            Some(children) => {
                if self.mode == Mode::Pick {
                    let selected = self.selected.as_deref() == Some(root.as_str());
                    let label = if root.is_empty() {
                        "/".to_owned()
                    } else {
                        root.clone()
                    };
                    if ui.selectable_label(selected, label).clicked() {
                        self.selected = Some(root.clone());
                    }
                }
                for c in children {
                    self.node_ui(ui, &c, &mut wanted);
                }
            }
        }
        wanted
    }

    fn node_ui(&mut self, ui: &mut egui::Ui, path: &str, wanted: &mut Vec<String>) {
        let Some(node) = self.nodes.get(path).cloned() else {
            return;
        };
        let id = ui.make_persistent_id(("remote-tree", self.mode as u8, path));
        let header =
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
        let mut size = human_size(node.size);
        if !size.is_empty() {
            size = format!(" ({size})");
        }
        let label = format!("{}{size}", name_of(path));
        let (_, header_resp, body) = header
            .show_header(ui, |ui| match self.mode {
                Mode::Check => {
                    let state = self.state(path);
                    let mut checked = state != CheckState::Unchecked;
                    let r = ui.add(
                        egui::Checkbox::new(&mut checked, label)
                            .indeterminate(state == CheckState::Partial),
                    );
                    if r.clicked() {
                        self.toggle(path);
                    }
                }
                Mode::Pick => {
                    let selected = self.selected.as_deref() == Some(path);
                    if ui.selectable_label(selected, label).clicked() {
                        self.selected = Some(path.to_owned());
                    }
                }
                Mode::Availability => {
                    ui.label(label);
                    ui.menu_button(t!("vfs_availability"), |ui| {
                        let rel = self.relative_path(path);
                        if ui.button(t!("vfs_pin_action")).clicked() {
                            self.choices.push(AvailabilityChoice {
                                path: rel.clone(),
                                always_local: true,
                            });
                            ui.close();
                        }
                        if ui.button(t!("vfs_free_space_action")).clicked() {
                            self.choices.push(AvailabilityChoice {
                                path: rel,
                                always_local: false,
                            });
                            ui.close();
                        }
                    });
                }
            })
            .body(|ui| match &node.children {
                None if node.error.is_some() => {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        node.error.clone().unwrap_or_default(),
                    );
                }
                None => {
                    ui.spinner();
                }
                Some(children) => {
                    for c in children.clone() {
                        self.node_ui(ui, &c, wanted);
                    }
                }
            });
        let _ = header_resp;
        let open = body.is_some();
        if open
            && let Some(n) = self.nodes.get_mut(path)
            && n.children.is_none()
            && !n.loading
            && n.error.is_none()
        {
            n.loading = true;
            wanted.push(path.to_owned());
        }
    }
}

/// A selective sync path with a trailing slash and no leading one.
pub fn normalize(path: &str) -> String {
    let p = path.trim_matches('/');
    format!("{p}/")
}

/// The changes from `old` to `new`: (exclude, include).
pub fn diff(old: &BTreeSet<String>, new: &BTreeSet<String>) -> (Vec<String>, Vec<String>) {
    (
        new.difference(old).cloned().collect(),
        old.difference(new).cloned().collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tree() -> Tree {
        let mut t = Tree::new("/", Mode::Check, Vec::<String>::new());
        t.loaded(
            "",
            &json!({"ok": true, "size": 300, "quota_used": 300, "quota_available": 1000,
                "entries": [{"path": "A", "size": 100}, {"path": "B", "size": 200}]}),
        );
        t.loaded(
            "A",
            &json!({"ok": true, "size": 100,
                "entries": [{"path": "A/x", "size": 60}, {"path": "A/y", "size": 40}]}),
        );
        t
    }

    #[test]
    fn toggling_and_states() {
        let mut t = tree();
        assert_eq!(t.quota, Some((300, 1000)));
        assert_eq!(t.state("A"), CheckState::Checked);
        t.toggle("A/x");
        assert_eq!(t.state("A/x"), CheckState::Unchecked);
        assert_eq!(t.state("A"), CheckState::Partial);
        assert_eq!(t.estimated_size(), Some(240));
        t.toggle("A");
        assert_eq!(t.blacklist, BTreeSet::from(["A/".to_owned()]));
        // checking a child of an excluded folder excludes its siblings
        t.toggle("A/y");
        assert_eq!(t.blacklist, BTreeSet::from(["A/x/".to_owned()]));
        t.toggle("A");
        t.toggle("A");
        assert!(t.blacklist.is_empty());
    }

    #[test]
    fn sub_root_paths_and_diff() {
        let mut t = Tree::new("/Docs/", Mode::Check, vec!["old".to_owned()]);
        t.loaded(
            "Docs",
            &json!({"ok": true, "size": 10,
            "entries": [{"path": "Docs/old", "size": 1}, {"path": "Docs/new", "size": 2}]}),
        );
        assert_eq!(t.state("Docs/old"), CheckState::Unchecked);
        t.toggle("Docs/new");
        t.toggle("Docs/old");
        let old = BTreeSet::from(["old/".to_owned()]);
        assert_eq!(t.blacklist, BTreeSet::from(["new/".to_owned()]));
        assert_eq!(
            diff(&old, &t.blacklist),
            (vec!["new/".to_owned()], vec!["old/".to_owned()])
        );
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(-1), "");
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(50 * 1024 * 1024), "50 MB");
    }
}
