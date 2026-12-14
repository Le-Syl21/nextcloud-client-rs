// SPDX-FileCopyrightText: 2022 Nextcloud GmbH and Nextcloud contributors
// SPDX-License-Identifier: GPL-2.0-or-later
//
// The share dialog: the egui counterpart of upstream's QML file details
// (`src/gui/filedetails/FileDetailsPage.qml`, `ShareView.qml`,
// `ShareDelegate.qml`, `ShareDetailsPage.qml`, `ShareeSearchField.qml`,
// nextcloud/desktop v35.0.5) over the models of [`crate::share`].

use std::collections::HashMap;
use std::time::{Duration, Instant};

use jiff::civil::Date;
use nc_daemon::control::Request;
use nc_daemon::share_info::ShareInfo;
use rust_i18n::t;
use serde_json::Value;

use super::{App, Dialog};
use crate::calls::{Call, error_of};
use crate::share::{
    E2eeThen, ModelEvent, Op, PermissionMode, Share, ShareIcon, ShareModel, Sharee, ShareeModel,
    Variant, share_type as st,
};

/// `ShareeModel`'s `_searchRateLimitingTimer`.
const SEARCH_RATE_LIMIT: Duration = Duration::from_millis(500);

fn today() -> Date {
    jiff::ZonedDateTime::now().date()
}

/// A share asked for a password before it is created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasswordFor {
    Link,
    Email(Sharee),
}

/// The text fields of a share's details, until they are saved.
#[derive(Clone, Debug, Default)]
pub struct ShareEdits {
    pub note: String,
    pub label: String,
    pub password: String,
    pub expire: String,
}

/// The share dialog of one local file.
pub struct ShareDialog {
    /// Tells the answers of this dialog from those of a closed one.
    pub id: u64,
    pub local_path: String,
    /// `share-info` failed.
    pub error: Option<String>,
    pub model: Option<ShareModel>,
    pub sharees: ShareeModel,
    pub search: String,
    search_changed_at: Option<Instant>,
    /// The share whose details are open.
    pub expanded: Option<String>,
    edits: HashMap<String, ShareEdits>,
    pub password_prompt: Option<(PasswordFor, String)>,
    /// The server errors (`serverError`, `displayErrorMessage`).
    pub messages: Vec<String>,
    /// "Copied to the clipboard" and the like.
    pub info: Option<String>,
}

impl ShareDialog {
    pub fn new(local_path: &str) -> Self {
        Self {
            id: fastrand::u64(..),
            local_path: local_path.to_owned(),
            error: None,
            model: None,
            sharees: ShareeModel::default(),
            search: String::new(),
            search_changed_at: None,
            expanded: None,
            edits: HashMap::new(),
            password_prompt: None,
            messages: Vec::new(),
            info: None,
        }
    }

    fn name(&self) -> String {
        std::path::Path::new(&self.local_path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.local_path.clone())
    }

    /// The model's signals, shown; the metadata steps of an encrypted
    /// folder's shares are returned for the engine.
    fn drain_events(&mut self) -> Vec<(String, bool, E2eeThen)> {
        let mut e2ee = Vec::new();
        let Some(model) = &mut self.model else {
            return e2ee;
        };
        for e in std::mem::take(&mut model.events) {
            match e {
                ModelEvent::ServerError { code, message } => {
                    self.messages.push(if code == 0 {
                        message
                    } else {
                        format!("{message} ({code})")
                    });
                }
                ModelEvent::RequestPasswordForLinkShare => {
                    self.password_prompt = Some((PasswordFor::Link, String::new()));
                }
                ModelEvent::RequestPasswordForEmailSharee(s) => {
                    self.password_prompt = Some((PasswordFor::Email(s), String::new()));
                }
                ModelEvent::PasswordSetError { message, code, .. } => {
                    self.messages.push(
                        t!(
                            "share_password_error",
                            error = format!("{message} ({code})")
                        )
                        .into_owned(),
                    );
                }
                ModelEvent::E2eeFolderUser { user, remove, then } => {
                    self.info = Some(t!("share_e2ee_updating").into_owned());
                    e2ee.push((user, remove, then));
                }
            }
        }
        e2ee
    }
}

/// The text fields of a share, filled from the share the first time.
fn edits_of<'a>(edits: &'a mut HashMap<String, ShareEdits>, share: &Share) -> &'a mut ShareEdits {
    edits.entry(share.id.clone()).or_insert_with(|| ShareEdits {
        note: share.note.clone(),
        label: share.label.clone(),
        password: String::new(),
        expire: share.expire_date.map(|d| d.to_string()).unwrap_or_default(),
    })
}

/// What the dialog asks the app to do.
enum Out {
    Close,
    Ops(Vec<Op>),
    Sharees(Op),
}

impl App {
    /// Opens the share dialog of a local file (`showFileDetails`).
    pub fn open_share_dialog(&mut self, local_path: &str) {
        let d = ShareDialog::new(local_path);
        let id = d.id;
        self.dialog = Some(Dialog::Share(Box::new(d)));
        self.call(
            Call::ShareInfo(id),
            Request::ShareInfo {
                path: local_path.to_owned(),
            },
        );
    }

    fn send_share_ops(&mut self, id: u64, ops: Vec<Op>) {
        let Some(Dialog::Share(d)) = &self.dialog else {
            return;
        };
        let Some(account) = d.model.as_ref().map(|m| m.info.account.clone()) else {
            return;
        };
        for op in ops {
            let call = if op.tag == crate::share::Tag::Sharees {
                Call::Sharees(id)
            } else {
                Call::Share(id, op.tag.clone())
            };
            self.call(
                call,
                Request::Ocs {
                    account: account.clone(),
                    method: op.method.to_owned(),
                    path: op.path,
                    body: op.body,
                },
            );
        }
    }

    /// The answers of the share dialog's requests.
    pub(super) fn share_answer(&mut self, call: Call, v: &Value) {
        let Some(Dialog::Share(d)) = &mut self.dialog else {
            return;
        };
        let ops = match call {
            Call::ShareInfo(id) if id == d.id => {
                if let Some(e) = error_of(v) {
                    d.error = Some(match e.as_str() {
                        "no-folder" => t!("share_no_folder").into_owned(),
                        "sharing-disabled" => t!("share_disabled").into_owned(),
                        _ => e,
                    });
                    return;
                }
                let info: ShareInfo = serde_json::from_value(v.clone()).unwrap_or_default();
                let (model, ops) = ShareModel::new(info, today());
                d.sharees.share_item_is_folder = model.is_folder();
                d.model = Some(model);
                ops
            }
            Call::Share(id, tag) if id == d.id => match &mut d.model {
                Some(m) => m.on_reply(tag, v),
                None => Vec::new(),
            },
            Call::Sharees(id) if id == d.id => {
                if let Some((code, message)) = d.sharees.on_reply(v) {
                    d.messages.push(format!("{message} ({code})"));
                }
                Vec::new()
            }
            // slotCreateE2eeShareJobFinised
            Call::ShareE2ee(id, then) if id == d.id => {
                d.info = None;
                match (error_of(v), &mut d.model) {
                    (None, Some(m)) => m.after_e2ee_folder_user(then),
                    (Some(e), _) => {
                        d.messages
                            .push(t!("share_e2ee_failed", error = e).into_owned());
                        Vec::new()
                    }
                    _ => Vec::new(),
                }
            }
            _ => return,
        };
        let e2ee = d.drain_events();
        let id = d.id;
        self.send_share_ops(id, ops);
        self.send_e2ee_steps(id, e2ee);
    }

    /// `UpdateE2eeFolderUsersMetadataJob` of an encrypted folder's share,
    /// run by the engine (`e2ee-folder-user`).
    fn send_e2ee_steps(&mut self, id: u64, steps: Vec<(String, bool, E2eeThen)>) {
        let Some(Dialog::Share(d)) = &self.dialog else {
            return;
        };
        let path = d.local_path.clone();
        for (user, remove, then) in steps {
            self.call(
                Call::ShareE2ee(id, then),
                Request::E2eeFolderUser {
                    path: path.clone(),
                    user,
                    remove,
                },
            );
        }
    }

    pub(super) fn share_ui(&mut self, ui: &mut egui::Ui) {
        let Some(Dialog::Share(d)) = &mut self.dialog else {
            return;
        };
        let out = share_dialog_ui(d, ui);
        let id = d.id;
        match out {
            Some(Out::Close) => self.dialog = None,
            Some(Out::Ops(ops)) => {
                let e2ee = match &mut self.dialog {
                    Some(Dialog::Share(d)) => d.drain_events(),
                    _ => Vec::new(),
                };
                self.send_share_ops(id, ops);
                self.send_e2ee_steps(id, e2ee);
            }
            Some(Out::Sharees(op)) => self.send_share_ops(id, vec![op]),
            None => {}
        }
    }
}

fn icon_text(icon: ShareIcon) -> String {
    match icon {
        ShareIcon::InternalLink => t!("share_kind_internal"),
        ShareIcon::Link => t!("share_kind_link"),
        ShareIcon::Email => t!("share_kind_email"),
        ShareIcon::Room => t!("share_kind_room"),
        ShareIcon::User => t!("share_kind_user"),
        ShareIcon::Group => t!("share_kind_group"),
        ShareIcon::None => t!("share_kind_other"),
    }
    .into_owned()
}

fn share_dialog_ui(d: &mut ShareDialog, ui: &mut egui::Ui) -> Option<Out> {
    let mut out = None;
    ui.heading(t!("share_title", name = d.name()));
    ui.weak(nc_platform::paths::to_native_separators(&d.local_path));
    ui.add_space(4.0);
    if let Some(e) = &d.error {
        ui.colored_label(ui.visuals().error_fg_color, e);
        if ui.button(t!("close")).clicked() {
            return Some(Out::Close);
        }
        return None;
    }
    let Some(model) = &d.model else {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(t!("share_loading"));
        });
        if ui.button(t!("close")).clicked() {
            return Some(Out::Close);
        }
        return None;
    };
    // The sharee search leaves out who already has the file.
    let shared = model.sharees();
    if d.sharees.sharee_blocklist() != shared.as_slice() {
        d.sharees.set_sharee_blocklist(shared);
    }
    if model.display_share_owner {
        ui.label(t!(
            "share_shared_with_you_by",
            owner = model.share_owner_display_name
        ));
        if let Some(days) = model.shared_with_me_expires_in_days {
            ui.weak(match days {
                d if d > 1 => t!("share_expires_in_days", days = d),
                1 => t!("share_expires_in_one_day"),
                _ => t!("share_expires_today"),
            });
        }
    }
    if !model.sharing_enabled() {
        ui.label(t!("share_disabled"));
    } else if model.info.share_disabled_encrypted_folder
        || (model.is_encrypted_item() && !model.is_secure_file_drop_supported_folder())
    {
        ui.label(t!("share_encrypted"));
    } else if !model.can_share() {
        ui.label(t!("share_not_allowed"));
    } else if model.user_group_sharing_enabled() {
        out = sharee_search_ui(d, ui);
    }
    if let Some(model) = &d.model
        && model.fetch_ongoing
    {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(t!("share_loading"));
        });
    }
    if let Some(o) = password_prompt_ui(d, ui) {
        out = Some(o);
    }
    for m in &d.messages {
        ui.colored_label(ui.visuals().error_fg_color, m);
    }
    if !d.messages.is_empty() && ui.small_button(t!("dismiss")).clicked() {
        d.messages.clear();
    }
    if let Some(i) = &d.info {
        ui.weak(i);
    }
    ui.separator();
    egui::ScrollArea::vertical()
        .auto_shrink([false, true])
        .max_height(ui.available_height() - 40.0)
        .show(ui, |ui| {
            let shares: Vec<Share> = d
                .model
                .as_ref()
                .map(|m| m.sorted().into_iter().cloned().collect())
                .unwrap_or_default();
            for share in &shares {
                if let Some(o) = share_row_ui(d, ui, share) {
                    out = Some(o);
                }
            }
        });
    ui.separator();
    if ui.button(t!("close")).clicked() {
        out = Some(Out::Close);
    }
    out
}

/// `ShareeSearchField`: the search, rate limited, and its results.
fn sharee_search_ui(d: &mut ShareDialog, ui: &mut egui::Ui) -> Option<Out> {
    let mut out = None;
    let l = ui.label(t!("share_with"));
    let response = ui
        .add(
            egui::TextEdit::singleline(&mut d.search)
                .hint_text(t!("share_search_hint"))
                .desired_width(f32::INFINITY),
        )
        .labelled_by(l.id);
    if response.changed() && d.sharees.set_search_string(d.search.trim()) {
        d.search_changed_at = Some(Instant::now());
    }
    if let Some(at) = d.search_changed_at {
        let left = SEARCH_RATE_LIMIT.saturating_sub(at.elapsed());
        if left.is_zero() {
            d.search_changed_at = None;
            if let Some(op) = d.sharees.fetch() {
                out = Some(Out::Sharees(op));
            }
        } else {
            ui.ctx().request_repaint_after(left);
        }
    }
    if d.sharees.fetch_ongoing {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(t!("share_searching"));
        });
    }
    if d.search.trim().is_empty() {
        return out;
    }
    let sharees = d.sharees.sharees().to_vec();
    for sharee in sharees {
        match sharee.kind {
            st::LOOKUP_SERVER_SEARCH => {
                if ui.button(&sharee.display_name).clicked()
                    && let Some(op) = d.sharees.search_globally()
                {
                    out = Some(Out::Sharees(op));
                }
            }
            st::LOOKUP_SERVER_SEARCH_RESULTS => {
                ui.weak(&sharee.display_name);
            }
            _ => {
                if ui
                    .button(sharee.format())
                    .on_hover_text(sharee.auto_completer_string_match())
                    .clicked()
                    && let Some(m) = &mut d.model
                {
                    let ops = m.create_new_user_group_share(&sharee);
                    d.search.clear();
                    d.sharees.set_search_string("");
                    out = Some(Out::Ops(ops));
                }
            }
        }
    }
    out
}

/// The password asked before a share is created.
fn password_prompt_ui(d: &mut ShareDialog, ui: &mut egui::Ui) -> Option<Out> {
    let (kind, password) = d.password_prompt.as_mut()?;
    let mut out = None;
    let mut done = false;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        let l = ui.label(match kind {
            PasswordFor::Link => t!("share_password_required_link"),
            PasswordFor::Email(_) => t!("share_password_required_email"),
        });
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(password).password(true))
                .labelled_by(l.id);
            if ui
                .add_enabled(!password.is_empty(), egui::Button::new(t!("share_create")))
                .clicked()
                && let Some(m) = &mut d.model
            {
                let ops = match kind {
                    PasswordFor::Link => m.create_new_link_share_with_password(password),
                    PasswordFor::Email(s) => {
                        m.create_new_user_group_share_with_password(s, password)
                    }
                };
                out = Some(Out::Ops(ops));
                done = true;
            }
            if ui.button(t!("wizard_cancel")).clicked() {
                done = true;
            }
        });
    });
    if done {
        d.password_prompt = None;
    }
    out
}

/// `ShareDelegate` and, when open, `ShareDetailsPage`.
fn share_row_ui(d: &mut ShareDialog, ui: &mut egui::Ui, share: &Share) -> Option<Out> {
    let model = d.model.as_ref()?;
    let mut out = None;
    let display = model.display_string(share);
    let link = model.link(share);
    let expanded = d.expanded.as_deref() == Some(share.id.as_str());
    ui.horizontal(|ui| {
        ui.weak(icon_text(ShareModel::icon(share)));
        ui.label(egui::RichText::new(&display).strong());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            match share.share_type {
                st::PLACEHOLDER_LINK => {
                    if ui.button(t!("share_create_link")).clicked()
                        && let Some(m) = &mut d.model
                    {
                        out = Some(Out::Ops(m.create_new_link_share()));
                    }
                }
                st::INTERNAL_LINK => {}
                _ => {
                    let label = if expanded {
                        t!("share_hide_details")
                    } else {
                        t!("share_details")
                    };
                    if ui.button(label).clicked() {
                        d.expanded = if expanded {
                            None
                        } else {
                            Some(share.id.clone())
                        };
                    }
                }
            }
            if let Some(url) = link.as_ref().filter(|u| !u.is_empty())
                && ui.button(t!("share_copy_link")).clicked()
            {
                ui.ctx().copy_text(url.clone());
                d.info = Some(t!("share_link_copied").into_owned());
            }
        });
    });
    if share.share_type == st::INTERNAL_LINK {
        ui.weak(t!("share_internal_link_hint"));
    }
    if expanded && let Some(o) = share_details_ui(d, ui, share) {
        out = Some(o);
    }
    out
}

/// `ShareDetailsPage`: permissions, password, expiration, note, label,
/// unshare.
fn share_details_ui(d: &mut ShareDialog, ui: &mut egui::Ui, share: &Share) -> Option<Out> {
    let mut ops: Vec<Op> = Vec::new();
    let (
        is_folder,
        in_progress,
        hide_in_progress,
        resharing,
        password_enforced,
        expire_enforced,
        max_expire,
        recent_password,
    ) = {
        let m = d.model.as_ref()?;
        (
            m.is_folder(),
            m.permissions_change_in_progress,
            m.hide_download_change_in_progress,
            m.server_allows_resharing(),
            m.password_enforced(share),
            m.expire_date_enforced(share),
            m.enforced_max_expire_date(share),
            m.password(share).map(str::to_owned),
        )
    };
    let link = share.variant == Variant::Link;
    let id = share.id.clone();
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let model = d.model.as_mut().expect("checked above");
        // Permissions
        ui.add_enabled_ui(!in_progress, |ui| {
            if is_folder {
                let current = ShareModel::permission_mode(share);
                let mut mode = current;
                ui.radio_value(&mut mode, PermissionMode::ViewOnly, t!("share_view_only"));
                ui.radio_value(
                    &mut mode,
                    PermissionMode::UploadAndEditing,
                    t!("share_upload_and_editing"),
                );
                if link {
                    ui.radio_value(
                        &mut mode,
                        PermissionMode::FileDropOnly,
                        t!("share_file_drop"),
                    );
                }
                if mode != current {
                    ops.extend(model.change_permission_mode(&id, mode));
                }
            } else {
                let mut editing = ShareModel::editing_allowed(share);
                if ui
                    .checkbox(&mut editing, t!("share_allow_editing"))
                    .changed()
                {
                    ops.extend(model.toggle_share_allow_editing(&id, editing));
                }
            }
            if !link && resharing {
                let mut reshare = ShareModel::resharing_allowed(share);
                if ui
                    .checkbox(&mut reshare, t!("share_allow_resharing"))
                    .changed()
                {
                    ops.extend(model.toggle_share_allow_resharing(&id, reshare));
                }
            }
        });
        if link {
            let mut hide = share.hide_download;
            if ui
                .add_enabled(
                    !hide_in_progress,
                    egui::Checkbox::new(&mut hide, t!("share_hide_download")),
                )
                .changed()
            {
                ops.extend(model.toggle_hide_download(&id, hide));
            }
        }
        // Password (links and mail shares)
        if link || share.share_type == st::EMAIL {
            let mut protect = share.password_set;
            if ui
                .add_enabled(
                    !(password_enforced && share.password_set),
                    egui::Checkbox::new(&mut protect, t!("share_password_protect")),
                )
                .changed()
            {
                ops.extend(model.toggle_share_password_protect(&id, protect));
            }
            if let Some(p) = &recent_password {
                ui.horizontal(|ui| {
                    ui.weak(t!("share_password_is"));
                    ui.monospace(p);
                    if ui.small_button(t!("share_copy")).clicked() {
                        ui.ctx().copy_text(p.clone());
                    }
                });
            }
        }
        // Expiration
        let mut expires = share.expire_date.is_some();
        if share.variant != Variant::Plain
            && ui
                .add_enabled(
                    !(expire_enforced && expires),
                    egui::Checkbox::new(&mut expires, t!("share_set_expiration")),
                )
                .changed()
        {
            ops.extend(model.toggle_share_expiration_date(&id, expires));
        }
        if let Some(max) = max_expire {
            ui.weak(t!("share_expiration_max", date = max.to_string()));
        }
        let model_note = share.note.clone();
        let edits = edits_of(&mut d.edits, share);
        let model = d.model.as_mut().expect("checked above");
        if share.expire_date.is_some() {
            ui.horizontal(|ui| {
                let l = ui.label(t!("share_expiration_date"));
                ui.add(
                    egui::TextEdit::singleline(&mut edits.expire)
                        .desired_width(100.0)
                        .hint_text("YYYY-MM-DD"),
                )
                .labelled_by(l.id);
                if ui.button(t!("share_save")).clicked() {
                    match edits.expire.trim().parse::<Date>() {
                        Ok(date) if max_expire.is_none_or(|m| date <= m) => {
                            ops.extend(model.set_share_expire_date(&id, Some(date)));
                        }
                        _ => model.events.push(ModelEvent::ServerError {
                            code: 0,
                            message: t!("share_bad_date").into_owned(),
                        }),
                    }
                }
            });
        }
        if link || share.share_type == st::EMAIL {
            ui.horizontal(|ui| {
                let l = ui.label(t!("share_password"));
                ui.add(
                    egui::TextEdit::singleline(&mut edits.password)
                        .password(true)
                        .desired_width(160.0),
                )
                .labelled_by(l.id);
                if ui
                    .add_enabled(
                        !edits.password.is_empty(),
                        egui::Button::new(t!("share_set_password")),
                    )
                    .clicked()
                {
                    ops.extend(model.set_share_password(&id, &edits.password));
                    edits.password.clear();
                }
            });
        }
        if link {
            ui.horizontal(|ui| {
                let l = ui.label(t!("share_label"));
                ui.add(egui::TextEdit::singleline(&mut edits.label).desired_width(160.0))
                    .labelled_by(l.id);
                if ui.button(t!("share_save")).clicked() {
                    ops.extend(model.set_link_share_label(&id, edits.label.trim()));
                }
            });
        }
        if share.variant != Variant::Plain {
            let l = ui.label(t!("share_note"));
            ui.add(egui::TextEdit::multiline(&mut edits.note).desired_rows(2))
                .labelled_by(l.id);
            if edits.note != model_note && ui.button(t!("share_save_note")).clicked() {
                ops.extend(model.set_share_note(&id, &edits.note));
            }
        }
        ui.add_space(4.0);
        let unshare = if link {
            t!("share_delete_link")
        } else {
            t!("share_unshare")
        };
        if ui.button(unshare).clicked() {
            ops.extend(model.delete_share(&id));
        }
    });
    (!ops.is_empty()).then_some(Out::Ops(ops))
}
