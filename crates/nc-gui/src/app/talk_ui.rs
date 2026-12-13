// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Talk: the reply field of a chat notification (`TalkReplyTextField.qml`,
//! `ActivityListModel::slotTriggerAction` → `TalkReply`) and the incoming
//! call dialog (`CallNotificationDialog.qml` with `CallStateChecker` and
//! `NotificationSoundPlayer`), on the models of [`crate::talk`].

use std::time::Instant;

use rust_i18n::t;
use serde_json::Value;

use super::*;
use crate::activity::Item;
use crate::talk::{self, CallDialog, CallTick};
use crate::userstatus::OnlineStatus;

/// The ringtone (`call-notification.wav`, CC0, Feandesign).
static RINGTONE: &[u8] = include_bytes!("../../assets/call-notification.wav");

/// `loops: 9 // about 45 seconds of audio playing`.
const RINGTONE_LOOPS: u32 = 9;

impl App {
    /// `User::slotBuildIncomingCallDialogs` and
    /// `Systray::createCallDialog`: a dialog per new recent call.
    pub(super) fn incoming_calls(&mut self, account: &str) {
        let dnd = self
            .activities
            .user_status
            .get(account)
            .is_some_and(|s| s.state == OnlineStatus::DoNotDisturb);
        if dnd
            || !self.setting("optionalServerNotifications", true)
            || !self.setting("showCallNotifications", true)
        {
            return;
        }
        let items = self
            .activities
            .notifications
            .get(account)
            .cloned()
            .unwrap_or_default();
        let now = Instant::now();
        for item in talk::incoming_calls(&items, crate::activity::now()) {
            let key = (account.to_owned(), item.id);
            if !self.calls_notified.insert(key.clone()) {
                continue;
            }
            if let Some(d) = CallDialog::new(item, now) {
                log::debug!(target: "nextcloud.gui.systray", "Starting a new call dialog for notification with id: {}", item.id);
                if self.ring {
                    self.ringtones.insert(
                        key,
                        nc_platform::ringtone::Ringtone::play(RINGTONE, RINGTONE_LOOPS),
                    );
                }
                self.call_dialogs.push(d);
            }
        }
    }

    /// `closeNotification`: the dialog, its checker and its ringtone.
    fn close_call(&mut self, account: &str, id: i64) {
        self.call_dialogs
            .retain(|d| !(d.account == account && d.id == id));
        self.ringtones.remove(&(account.to_owned(), id));
    }

    /// The calls' timers and windows.
    pub(super) fn calls_ui(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        let mut checks = Vec::new();
        let mut timed_out = Vec::new();
        for d in &mut self.call_dialogs {
            match d.tick(now) {
                CallTick::Nothing => {}
                CallTick::Check => checks.push((d.account.clone(), d.id, d.token.clone())),
                CallTick::TimedOut => timed_out.push((d.account.clone(), d.id)),
            }
        }
        for (a, id) in timed_out {
            log::info!(target: "nextcloud.gui.callstatechecker", "Notification timer elapsed, stopping call checking");
            self.close_call(&a, id);
        }
        for (a, id, token) in checks {
            let major = self
                .model
                .account(&a)
                .map_or(0, |acc| talk::server_major(&acc.server_version));
            let path = talk::call_state_path(&token, major);
            self.ocs(Call::CallState(a.clone(), id), &a, "GET", &path);
        }
        if let Some(next) = self
            .call_dialogs
            .iter()
            .map(CallDialog::next_deadline)
            .min()
        {
            ctx.request_repaint_after(next.saturating_duration_since(now));
        }
        let mut answered = Vec::new();
        let mut declined = Vec::new();
        for d in &self.call_dialogs {
            let id = egui::ViewportId::from_hash_of(("talk-call", &d.account, d.id));
            let builder = egui::ViewportBuilder::default()
                .with_title(t!("talk_call_title"))
                .with_inner_size([380.0, 150.0])
                .with_resizable(false)
                .with_always_on_top();
            ctx.show_viewport_immediate(id, builder, |ui, _class| {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.add_space(8.0);
                    ui.vertical_centered(|ui| {
                        ui.heading(&d.subject);
                        if let Some(acc) = self.model.account(&d.account) {
                            ui.weak(acc.display_name.clone());
                        }
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            let label = if d.answer_label.is_empty() {
                                t!("talk_call_answer").into_owned()
                            } else {
                                d.answer_label.clone()
                            };
                            if !d.answer_link.is_empty()
                                && ui.add(egui::Button::new(label).selected(true)).clicked()
                            {
                                answered.push((d.account.clone(), d.id, d.answer_link.clone()));
                            }
                            if ui.button(t!("talk_call_decline")).clicked() {
                                declined.push((d.account.clone(), d.id));
                            }
                        });
                    });
                });
                if ui.ctx().input(|i| i.viewport().close_requested()) {
                    declined.push((d.account.clone(), d.id));
                }
            });
        }
        for (a, id, link) in answered {
            Self::open_url(&link);
            self.close_call(&a, id);
        }
        for (a, id) in declined {
            self.close_call(&a, id);
        }
    }

    /// The answers of the Talk requests.
    pub(super) fn talk_answer(&mut self, call: Call, v: &Value) -> bool {
        match call {
            Call::TalkReply(a, id) => {
                match talk::reply_sent(v) {
                    Some(m) if v["ok"] == true => {
                        self.talk_sent.insert((a.clone(), id), m);
                        self.talk_drafts.remove(&(a, id));
                    }
                    _ => {
                        log::warn!(target: "nextcloud.gui.talkreply", "Status code {}", v["http_status"]);
                        self.banner = Some(
                            error_of(v).unwrap_or_else(|| format!("HTTP {}", v["http_status"])),
                        );
                    }
                }
                true
            }
            Call::CallState(a, id) => {
                let own = self
                    .model
                    .account(&a)
                    .map(|acc| (acc.user.clone(), talk::server_major(&acc.server_version)));
                if let Some(d) = self
                    .call_dialogs
                    .iter_mut()
                    .find(|d| d.account == a && d.id == id)
                {
                    d.checking = false;
                }
                if let Some((user, major)) = own
                    && talk::call_over(v, &user, major)
                {
                    log::info!(target: "nextcloud.gui.callstatechecker", "Call abandoned or joined: stop notifying");
                    self.close_call(&a, id);
                }
                true
            }
            _ => false,
        }
    }

    /// The reply field under a Talk notification, or the reply sent.
    pub(super) fn talk_reply_ui(&mut self, ui: &mut egui::Ui, item: &Item) {
        let Some(data) = &item.talk else { return };
        let key = (item.account.clone(), item.id);
        if let Some(sent) = self.talk_sent.get(&key) {
            ui.weak(t!("talk_you", message = sent));
            return;
        }
        let Some(draft) = self.talk_drafts.get_mut(&key) else {
            return;
        };
        let mut send = false;
        ui.horizontal(|ui| {
            let l = ui.label(t!("talk_reply_hint"));
            // The button is laid out first, at the right edge, and the field
            // takes the rest: a fixed allowance pushed a long button label
            // ("Send reply to chat") out of the card.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let b =
                    ui.add_enabled(!draft.trim().is_empty(), egui::Button::new(t!("talk_send")));
                send |= b.clicked();
                let field = ui
                    .add(egui::TextEdit::singleline(draft).desired_width(ui.available_width()))
                    .labelled_by(l.id);
                if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    send = true;
                }
            });
        });
        if send && !draft.trim().is_empty() {
            let message = draft.trim().to_owned();
            let (path, body) = talk::reply_request(&data.token, &message, &data.message_id);
            self.call(
                Call::TalkReply(key.0.clone(), key.1),
                Request::Ocs {
                    account: key.0,
                    method: "POST".to_owned(),
                    path,
                    body: Some(body),
                },
            );
        }
    }

    /// The Reply button: shown until the field is open or a reply sent.
    pub(super) fn talk_reply_visible(&self, item: &Item) -> bool {
        let key = (item.account.clone(), item.id);
        item.talk.is_some()
            && !self.talk_drafts.contains_key(&key)
            && !self.talk_sent.contains_key(&key)
    }

    pub(super) fn open_talk_reply(&mut self, item: &Item) {
        self.talk_drafts
            .insert((item.account.clone(), item.id), String::new());
    }
}
