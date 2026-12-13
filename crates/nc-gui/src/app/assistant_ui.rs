// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The Assistant page of an account (`AssistantWindow.qml` and its
//! delegates, v35.0.5), on [`crate::assistant::Controller`]: the task
//! type, then either the conversations and their messages (chat) or the
//! tasks of the type, and the input.

use std::time::Instant;

use rust_i18n::t;
use serde_json::Value;

use super::*;
use crate::assistant::{self, Controller};

/// The page's state per account.
#[derive(Debug)]
pub struct AssistantPage {
    pub controller: Controller,
    pub input: String,
}

impl App {
    /// "Assistant" (`AccountSettings::showAssistant`): opens the page and
    /// loads its data.
    pub fn open_assistant(&mut self, account: &AccountSnapshot) {
        let page = self
            .assistants
            .entry(account.id.clone())
            .or_insert_with(|| AssistantPage {
                controller: Controller::new(account.assistant),
                input: String::new(),
            });
        page.controller.enabled = account.assistant;
        page.controller.load_data();
        self.page = Page::Assistant(account.id.clone());
        self.send_assistant_ops(&account.id.clone());
    }

    /// Sends the controller's queued requests.
    fn send_assistant_ops(&mut self, account: &str) {
        let Some(page) = self.assistants.get_mut(account) else {
            return;
        };
        for op in page.controller.take_ops() {
            self.call(
                Call::Assistant(account.to_owned(), op.kind, op.generation),
                Request::Ocs {
                    account: account.to_owned(),
                    method: op.method.to_owned(),
                    path: op.path,
                    body: op.body,
                },
            );
        }
    }

    pub(super) fn assistant_answer(&mut self, call: Call, v: &Value) -> bool {
        let Call::Assistant(account, kind, generation) = call else {
            return false;
        };
        let Some(page) = self.assistants.get_mut(&account) else {
            return false;
        };
        page.controller
            .on_reply(kind, generation, &v["data"], assistant::answer_status(v));
        self.send_assistant_ops(&account);
        true
    }

    /// The poll timers of the open pages.
    pub(super) fn assistant_timers(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        let accounts: Vec<String> = self.assistants.keys().cloned().collect();
        for a in accounts {
            let Some(page) = self.assistants.get_mut(&a) else {
                continue;
            };
            page.controller.tick(now);
            if let Some(next) = page.controller.next_deadline() {
                ctx.request_repaint_after(next.saturating_duration_since(now));
            }
            self.send_assistant_ops(&a);
        }
    }

    pub(super) fn assistant_page(&mut self, ui: &mut egui::Ui, id: &str) {
        let Some(account) = self.model.account(id).cloned() else {
            self.page = Page::Status;
            return;
        };
        let offline = (!account.connected).then(|| self.connection_label(&account));
        let Some(page) = self.assistants.get_mut(id) else {
            self.page = Page::Account(id.to_owned());
            return;
        };
        let c = &mut page.controller;
        ui.heading(format!("{} — {}", t!("assistant"), account.display_name));
        if let Some(text) = offline {
            ui.colored_label(ui.visuals().warn_fg_color, text);
        }
        // the task type
        if !c.task_types.is_empty() {
            let mut selected = c.selected_task_type_id().to_owned();
            ui.horizontal(|ui| {
                let l = ui.label(t!("assistant_task_type"));
                egui::ComboBox::from_id_salt("assistant-type")
                    .selected_text(c.selected_task_type_name())
                    .show_ui(ui, |ui| {
                        for ty in &c.task_types {
                            ui.selectable_value(&mut selected, ty.id.clone(), &ty.name);
                        }
                    })
                    .response
                    .labelled_by(l.id);
            });
            if selected != c.selected_task_type_id() {
                c.select_task_type(&selected);
            }
            if !c.selected_task_type_description().is_empty() {
                ui.weak(c.selected_task_type_description());
            }
        }
        ui.add_space(6.0);
        if c.selected_task_type_is_chat() {
            chat_ui(ui, c);
        } else if !c.selected_task_type_id().is_empty() {
            tasks_ui(ui, c);
        }
        ui.add_space(6.0);
        if !c.error.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &c.error);
        }
        if !c.response.is_empty() {
            ui.weak(&c.response);
        }
        // the input
        let mut send = false;
        ui.horizontal(|ui| {
            let l = ui.label(t!("assistant_ask"));
            let field = ui
                .add(
                    egui::TextEdit::singleline(&mut page.input)
                        .desired_width(ui.available_width() - 80.0),
                )
                .labelled_by(l.id);
            if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                send = true;
            }
            let enabled = !page.input.trim().is_empty() && !page.controller.request_in_progress;
            send |= ui
                .add_enabled(enabled, egui::Button::new(t!("assistant_send")))
                .clicked();
        });
        if send && !page.input.trim().is_empty() && !page.controller.request_in_progress {
            let q = std::mem::take(&mut page.input);
            page.controller.submit_question(&q);
        }
        self.send_assistant_ops(id);
    }
}

fn chat_ui(ui: &mut egui::Ui, c: &mut Controller) {
    let mut select = None;
    let mut new_chat = false;
    ui.columns(2, |cols| {
        let ui = &mut cols[0];
        ui.strong(t!("assistant_conversations"));
        if ui.button(t!("assistant_new_chat")).clicked() {
            new_chat = true;
        }
        if c.conversations.is_empty() {
            ui.weak(t!("assistant_no_conversations"));
        }
        for conv in &c.conversations {
            if ui.selectable_label(conv.selected, &conv.title).clicked() {
                select = Some(conv.id);
            }
        }
        let ui = &mut cols[1];
        if !c.selected_conversation_title().is_empty() {
            ui.strong(c.selected_conversation_title());
        }
        for m in &c.messages {
            let who = if m.role == "user" {
                t!("assistant_you").into_owned()
            } else {
                t!("assistant").into_owned()
            };
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.strong(who);
                    ui.weak(&m.date_text);
                });
                ui.add(egui::Label::new(&m.text).wrap());
            });
        }
        if c.thinking {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(t!("assistant_thinking"));
            });
        }
        if c.show_retry_response_generation && ui.button(t!("assistant_retry_response")).clicked() {
            c.retry_response_generation();
        }
    });
    if new_chat {
        c.start_new_chat();
    }
    if let Some(id) = select {
        c.select_chat_conversation(id);
    }
}

fn tasks_ui(ui: &mut egui::Ui, c: &mut Controller) {
    ui.horizontal(|ui| {
        ui.strong(t!("assistant_tasks"));
        if ui
            .add_enabled(
                !c.request_in_progress,
                egui::Button::new(t!("assistant_refresh")),
            )
            .clicked()
        {
            c.refresh_tasks();
        }
        if c.request_in_progress {
            ui.spinner();
        }
    });
    if c.tasks.is_empty() {
        ui.weak(t!("assistant_no_tasks"));
    }
    let mut retry = None;
    let mut delete = None;
    for task in &c.tasks {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.strong(&task.status_text);
                ui.weak(&task.date_text);
            });
            ui.add(egui::Label::new(&task.input).wrap());
            if !task.output.is_empty() {
                ui.separator();
                ui.add(egui::Label::new(&task.output).wrap());
            }
            ui.horizontal(|ui| {
                if ui.small_button(t!("assistant_retry")).clicked() {
                    retry = Some(task.id);
                }
                if ui.small_button(t!("assistant_delete")).clicked() {
                    delete = Some(task.id);
                }
            });
        });
    }
    if let Some(id) = retry {
        c.retry_task(id);
    }
    if let Some(id) = delete {
        c.delete_task(id);
    }
}
