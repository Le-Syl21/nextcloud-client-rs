// SPDX-FileCopyrightText: 2021 Nextcloud GmbH and Nextcloud contributors
// SPDX-License-Identifier: GPL-2.0-or-later
//
// The user status window: the egui counterpart of upstream's
// `UserStatusWindow.qml` (nextcloud/desktop v35.0.5) over the models of
// [`crate::userstatus`], and the status shown on an account page.

use jiff::Timestamp;
use nc_daemon::control::Request;
use nc_daemon::ui_event::AccountSnapshot;
use rust_i18n::t;
use serde_json::Value;

use super::{App, Dialog};
use crate::calls::Call;
use crate::userstatus::{
    CLEAR_STAGES, ClearAtText, ClearStageType, Connector, ModelError, OcsConnector, OnlineStatus,
    SelectorModel, UserStatus, clear_at_readable,
};

/// The user status window of one account.
pub struct UserStatusDialog {
    pub account: String,
    pub model: SelectorModel<OcsConnector>,
    message: String,
    emoji: String,
    stage: Option<ClearStageType>,
}

pub fn online_status_text(s: OnlineStatus) -> String {
    match s {
        OnlineStatus::Online => t!("status_online"),
        OnlineStatus::Away => t!("status_away"),
        OnlineStatus::Busy => t!("status_busy"),
        OnlineStatus::DoNotDisturb => t!("status_dnd"),
        OnlineStatus::Invisible | OnlineStatus::Offline => t!("status_invisible"),
    }
    .into_owned()
}

/// The colour of a status dot (`Theme::status*ImageSource`).
fn status_color(s: OnlineStatus) -> egui::Color32 {
    match s {
        OnlineStatus::Online => egui::Color32::from_rgb(0x2d, 0x7b, 0x41),
        OnlineStatus::Away => egui::Color32::from_rgb(0xc9, 0x8d, 0x00),
        OnlineStatus::Busy | OnlineStatus::DoNotDisturb => {
            egui::Color32::from_rgb(0xdb, 0x07, 0x07)
        }
        OnlineStatus::Invisible | OnlineStatus::Offline => egui::Color32::GRAY,
    }
}

fn status_dot(ui: &mut egui::Ui, s: OnlineStatus) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
    ui.painter()
        .circle_filled(rect.center(), 5.0, status_color(s));
}

pub fn clear_at_text(c: ClearAtText) -> String {
    match c {
        ClearAtText::DontClear => t!("status_dont_clear").into_owned(),
        ClearAtText::LessThanAMinute => t!("status_less_than_a_minute").into_owned(),
        ClearAtText::Minutes(n) => t!("status_minutes", count = n).into_owned(),
        ClearAtText::Hours(n) => t!("status_hours", count = n).into_owned(),
        ClearAtText::Days(n) => t!("status_days", count = n).into_owned(),
        ClearAtText::Today => t!("status_today").into_owned(),
        ClearAtText::ThisWeek => t!("status_this_week").into_owned(),
    }
}

/// `clearAtStageToString`.
fn stage_text(s: ClearStageType) -> String {
    match s {
        ClearStageType::DontClear => t!("status_dont_clear"),
        ClearStageType::HalfHour => t!("status_30_minutes"),
        ClearStageType::OneHour => t!("status_1_hour"),
        ClearStageType::FourHour => t!("status_4_hours"),
        ClearStageType::Today => t!("status_today"),
        ClearStageType::Week => t!("status_this_week"),
    }
    .into_owned()
}

fn error_text(e: ModelError) -> String {
    match e {
        ModelError::CouldNotFetchPredefined => t!("status_error_predefined"),
        ModelError::CouldNotFetchStatus => t!("status_error_fetch"),
        ModelError::NotSupported => t!("status_error_not_supported"),
        ModelError::EmojisNotSupported => t!("status_error_emojis"),
        ModelError::CouldNotSet => t!("status_error_set"),
        ModelError::CouldNotClear => t!("status_error_clear"),
    }
    .into_owned()
}

impl App {
    /// Shows the status of an account and "Set status…" on its page.
    pub(super) fn user_status_line(&mut self, ui: &mut egui::Ui, account: &AccountSnapshot) {
        if !account.user_status.enabled {
            return;
        }
        let status = self
            .activities
            .user_status
            .get(&account.id)
            .cloned()
            .unwrap_or_default();
        ui.horizontal(|ui| {
            status_dot(ui, status.state);
            let mut text = online_status_text(status.state);
            let message = [status.icon.as_str(), status.message.as_str()]
                .iter()
                .filter(|s| !s.is_empty())
                .copied()
                .collect::<Vec<_>>()
                .join(" ");
            if !message.is_empty() {
                text = format!("{text} — {message}");
            }
            ui.label(text);
            if ui
                .add_enabled(account.connected, egui::Button::new(t!("status_set")))
                .clicked()
            {
                self.open_user_status(account);
            }
        });
    }

    /// `UserStatusWindow`: the status and the predefined statuses are
    /// fetched at once.
    pub fn open_user_status(&mut self, account: &AccountSnapshot) {
        let mut model = SelectorModel::new(Some(OcsConnector::new(account.user_status)));
        model.set_finish_on_online_status_set(false);
        self.dialog = Some(Dialog::UserStatus(Box::new(UserStatusDialog {
            account: account.id.clone(),
            model,
            message: String::new(),
            emoji: String::new(),
            stage: None,
        })));
        self.send_user_status_ops();
    }

    fn send_user_status_ops(&mut self) {
        let Some(Dialog::UserStatus(d)) = &mut self.dialog else {
            return;
        };
        let account = d.account.clone();
        let ops = d
            .model
            .connector_mut()
            .map(OcsConnector::take_ops)
            .unwrap_or_default();
        for op in ops {
            self.call(
                Call::UserStatusOp(account.clone(), op.id),
                Request::Ocs {
                    account: account.clone(),
                    method: op.method.to_owned(),
                    path: op.path,
                    body: op.body,
                },
            );
        }
    }

    /// The answers of the status window's requests, and of the status
    /// poll.
    pub(super) fn user_status_answer(&mut self, call: Call, v: &Value) {
        match call {
            Call::UserStatus(account) => {
                if v["ok"] == true {
                    self.activities
                        .user_status
                        .insert(account, crate::userstatus::parse_user_status(v));
                }
            }
            Call::UserStatusOp(account, id) => {
                let Some(Dialog::UserStatus(d)) = &mut self.dialog else {
                    return;
                };
                if d.account != account {
                    return;
                }
                let was_loaded = d.model.user_status_loaded();
                if let Some(c) = d.model.connector_mut() {
                    c.on_reply(id, v);
                }
                d.model.process();
                if !was_loaded && d.model.user_status_loaded() {
                    d.message = d.model.user_status_message().to_owned();
                    d.emoji = d.model.user_status_emoji().to_owned();
                }
                self.user_status_changed();
                self.send_user_status_ops();
            }
            _ => {}
        }
    }

    /// Keeps the account's status and closes the window when the model
    /// says it is done (`finished`).
    fn user_status_changed(&mut self) {
        let Some(Dialog::UserStatus(d)) = &mut self.dialog else {
            return;
        };
        if let Some(c) = d.model.connector()
            && d.model.user_status_loaded()
        {
            let s: UserStatus = c.user_status();
            self.activities.user_status.insert(d.account.clone(), s);
        }
        if d.model.finished > 0 {
            // The window closes: keep what was set until the server's
            // status is fetched again.
            let account = d.account.clone();
            let mut s = d.model.user_status().clone();
            if let Some(c) = d.model.connector() {
                s.state = c.user_status().state;
            }
            self.activities.user_status.insert(account.clone(), s);
            self.dialog = None;
            self.call(
                Call::UserStatus(account.clone()),
                Request::Ocs {
                    account,
                    method: "GET".to_owned(),
                    path: format!("{}/user_status", crate::userstatus::BASE),
                    body: None,
                },
            );
        }
    }

    pub(super) fn user_status_ui(&mut self, ui: &mut egui::Ui) {
        let Some(Dialog::UserStatus(d)) = &mut self.dialog else {
            return;
        };
        let close = user_status_dialog_ui(d, ui);
        self.user_status_changed();
        if close {
            self.dialog = None;
        } else {
            self.send_user_status_ops();
        }
    }
}

/// Draws the window; true to close it.
fn user_status_dialog_ui(d: &mut UserStatusDialog, ui: &mut egui::Ui) -> bool {
    let now = Timestamp::now();
    let loaded = d.model.user_status_loaded();
    ui.heading(t!("status_title"));
    if let Some(e) = d.model.error() {
        ui.colored_label(ui.visuals().error_fg_color, error_text(e));
    }
    if !loaded && d.model.error().is_none() {
        ui.spinner();
    }
    ui.add_space(4.0);
    ui.strong(t!("status_online_status"));
    let current = d.model.online_status();
    let mut choices = vec![OnlineStatus::Online, OnlineStatus::Away];
    if d.model.busy_status_supported() {
        choices.push(OnlineStatus::Busy);
    }
    choices.extend([OnlineStatus::DoNotDisturb, OnlineStatus::Invisible]);
    for s in choices {
        let selected = loaded
            && (current == s || (s == OnlineStatus::Invisible && current == OnlineStatus::Offline));
        ui.horizontal(|ui| {
            status_dot(ui, s);
            let r = ui.add_enabled(
                loaded,
                egui::Button::selectable(selected, online_status_text(s)),
            );
            match s {
                OnlineStatus::DoNotDisturb => {
                    ui.weak(t!("status_dnd_hint"));
                }
                OnlineStatus::Invisible => {
                    ui.weak(t!("status_invisible_hint"));
                }
                _ => {}
            }
            if r.clicked() {
                d.model.set_online_status(s);
            }
        });
    }
    ui.add_space(8.0);
    ui.strong(t!("status_message"));
    ui.horizontal(|ui| {
        let l = ui.label(t!("status_emoji"));
        let r = ui
            .add_enabled(
                loaded,
                egui::TextEdit::singleline(&mut d.emoji)
                    .char_limit(8)
                    .desired_width(40.0),
            )
            .labelled_by(l.id);
        if r.changed() {
            d.model.set_user_status_emoji(d.emoji.trim());
        }
        let l = ui.label(t!("status_message_label"));
        let r = ui
            .add_enabled(
                loaded,
                egui::TextEdit::singleline(&mut d.message)
                    .hint_text(t!("status_message_hint"))
                    .desired_width(f32::INFINITY),
            )
            .labelled_by(l.id);
        if r.changed() {
            d.model.set_user_status_message(&d.message);
        }
    });
    let predefined = d.model.predefined_statuses().to_vec();
    for p in &predefined {
        let selected =
            d.model.user_status_message() == p.message && d.model.user_status_emoji() == p.icon;
        let text = format!(
            "{} {} — {}",
            p.icon,
            p.message,
            clear_at_text(clear_at_readable(&p.clear_at, now))
        );
        if ui
            .add_enabled(
                loaded,
                egui::Button::selectable(selected, text.trim_start()),
            )
            .clicked()
        {
            d.model.set_predefined_status(p);
            d.message = d.model.user_status_message().to_owned();
            d.emoji = d.model.user_status_emoji().to_owned();
            d.stage = None;
        }
    }
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        let l = ui.label(t!("status_clear_after"));
        egui::ComboBox::from_id_salt("status_clear_after")
            .selected_text(clear_at_text(d.model.clear_at_display_string(now)))
            .show_ui(ui, |ui| {
                for stage in CLEAR_STAGES {
                    if ui
                        .selectable_label(d.stage == Some(stage), stage_text(stage))
                        .clicked()
                    {
                        d.stage = Some(stage);
                        d.model.set_clear_at(stage);
                    }
                }
            })
            .response
            .labelled_by(l.id);
    });
    ui.add_space(8.0);
    let mut close = false;
    ui.horizontal(|ui| {
        if ui
            .add_enabled(loaded, egui::Button::new(t!("status_clear_message")))
            .clicked()
        {
            d.model.clear_user_status();
        }
        if ui
            .add_enabled(loaded, egui::Button::new(t!("status_set_message")))
            .clicked()
        {
            d.model.set_user_status();
        }
        if ui.button(t!("close")).clicked() {
            close = true;
        }
    });
    close
}
