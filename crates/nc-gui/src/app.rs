// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The eframe application: the main window (status and settings pages),
//! the tray, and the engine's events.

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use nc_daemon::client::PendingResponse;
use nc_daemon::control::Request;
use nc_daemon::sync_result::SyncStatus;
use nc_daemon::tray_status::{StateIcon, TooltipStyle, sync_state_icon};
use nc_daemon::ui_event::{AccountSnapshot, FolderSnapshot, Snapshot};
use rust_i18n::t;
use serde::{Deserialize, Serialize};

use crate::autostart::Autostart;
use crate::engine::{Engine, Notice, Waker};
use crate::icons::{self, Flavour};
use crate::model::Model;
use crate::theme::{self, Theme};
use crate::tray::{Action, Tray};

/// The key of [`Prefs`] in eframe's storage.
const PREFS_KEY: &str = "nc-client-prefs";

/// The window's own preferences (upstream has no such keys, so they stay
/// out of `nextcloud.cfg`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub theme: Theme,
    pub zoom: f32,
    /// A [`crate::i18n::LANGUAGES`] code; `None`: the system's language.
    pub language: Option<String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            zoom: 1.0,
            language: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Status,
    Settings,
}

/// What the window needs besides the engine.
pub struct Options {
    /// Start without showing the window (`--background`).
    pub background: bool,
    /// The configuration file, shown in the settings.
    pub config_file: String,
}

pub struct App {
    engine: Option<Engine>,
    notices_tx: Option<mpsc::Sender<Notice>>,
    notices: mpsc::Receiver<Notice>,
    actions_tx: mpsc::Sender<Action>,
    actions: mpsc::Receiver<Action>,
    waker: Waker,
    pub model: Model,
    tray: Option<Tray>,
    /// Whether to try the tray (off in tests).
    want_tray: bool,
    pub page: Page,
    pub prefs: Prefs,
    autostart: Autostart,
    autostart_error: Option<String>,
    pending_status: Option<PendingResponse>,
    /// Recompute the tray at this time (2 s after a sync is done).
    recompute_at: Option<Instant>,
    visible: bool,
    quitting: bool,
    home: String,
    config_file: String,
    textures: HashMap<StateIcon, egui::TextureHandle>,
    started: bool,
}

impl App {
    /// The application around a connected engine.
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        engine: Engine,
        (notices_tx, notices): (mpsc::Sender<Notice>, mpsc::Receiver<Notice>),
        waker: Waker,
        options: Options,
    ) -> Self {
        waker.set(&cc.egui_ctx);
        let prefs: Prefs = cc
            .storage
            .and_then(|s| eframe::get_value(s, PREFS_KEY))
            .unwrap_or_default();
        let snapshot = crate::engine::status(&engine).unwrap_or_default();
        let mut app = Self::with_parts(Some(engine), notices, waker, Model::new(snapshot), prefs);
        app.notices_tx = Some(notices_tx);
        app.visible = !options.background;
        app.config_file = options.config_file;
        app.want_tray = true;
        app.start(&cc.egui_ctx);
        app
    }

    /// The application without an engine and without a tray (tests): the
    /// model is given; it starts on its first [`Self::draw`].
    pub fn for_test(snapshot: Snapshot) -> Self {
        let (_tx, rx) = mpsc::channel();
        let mut app = Self::with_parts(None, rx, Waker::default(), Model::new(snapshot), Prefs::default());
        app.prefs.language = Some("en".to_owned());
        app
    }

    fn with_parts(
        engine: Option<Engine>,
        notices: mpsc::Receiver<Notice>,
        waker: Waker,
        model: Model,
        prefs: Prefs,
    ) -> Self {
        let (actions_tx, actions) = mpsc::channel();
        Self {
            engine,
            notices_tx: None,
            notices,
            actions_tx,
            actions,
            waker,
            model,
            tray: None,
            want_tray: false,
            page: Page::Status,
            prefs,
            autostart: Autostart::native(),
            autostart_error: None,
            pending_status: None,
            recompute_at: None,
            visible: true,
            quitting: false,
            home: dirs::home_dir()
                .map(|h| h.to_string_lossy().into_owned())
                .unwrap_or_default(),
            config_file: String::new(),
            textures: HashMap::new(),
            started: false,
        }
    }

    fn start(&mut self, ctx: &egui::Context) {
        self.started = true;
        self.waker.set(ctx);
        crate::i18n::apply(self.prefs.language.as_deref());
        theme::apply(ctx, self.prefs.theme, self.prefs.zoom);
        if self.want_tray && crate::tray::host_available() {
            let tx = self.actions_tx.clone();
            let waker = self.waker.clone();
            match Tray::new(&self.model, move |a| {
                let _ = tx.send(a);
                waker.wake();
            }) {
                Ok(t) => self.tray = Some(t),
                Err(e) => log::warn!(target: "nextcloud.gui", "no tray icon: {e}"),
            }
        }
        if self.tray.is_none() && !self.visible {
            // Without a tray the window is the only way in.
            self.show_window(ctx);
        }
        if let (Some(engine), Some(tx)) = (&self.engine, &self.notices_tx) {
            crate::engine::pump(engine.subscribe(), tx.clone(), self.waker.clone());
        }
        self.refresh_tray();
    }

    pub fn has_tray(&self) -> bool {
        self.tray.is_some()
    }

    pub fn is_attached(&self) -> bool {
        self.engine.as_ref().is_some_and(Engine::is_attached)
    }

    fn request(&self, request: Request) {
        if let Some(engine) = &self.engine {
            // the answer shows up as events
            drop(engine.request(request));
        }
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.visible = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn open_path(path: &str) {
        if let Err(e) = opener::open(path) {
            log::warn!(target: "nextcloud.gui", "cannot open {path}: {e}");
        }
    }

    fn handle_action(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::Open => {
                self.page = Page::Status;
                self.show_window(ctx);
            }
            // The wizard comes with P5: the status page says what to do.
            Action::AddAccount => {
                self.page = Page::Status;
                self.show_window(ctx);
            }
            Action::Settings => {
                self.page = Page::Settings;
                self.show_window(ctx);
            }
            Action::PauseAll => self.request(Request::Pause { folder: None }),
            Action::ResumeAll => self.request(Request::Resume { folder: None }),
            Action::Quit => {
                self.quitting = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Action::OpenFolder(alias) => {
                if let Some(f) = self.model.snapshot.folders.iter().find(|f| f.alias == alias) {
                    Self::open_path(&f.local_path);
                }
            }
            Action::OpenFirstFolder => {
                if let Some(f) = self.model.snapshot.folders.first() {
                    Self::open_path(&f.local_path);
                }
            }
        }
    }

    /// Takes in the engine's notices and the tray's actions.
    fn drain(&mut self, ctx: &egui::Context) {
        let mut changed = false;
        while let Ok(n) = self.notices.try_recv() {
            match n {
                Notice::Show => self.show_window(ctx),
                Notice::Ui(e) => {
                    let a = self.model.apply(*e);
                    changed |= a.changed;
                    if a.done {
                        self.recompute_at = Some(Instant::now() + Duration::from_secs(2));
                    }
                    if a.resync && self.pending_status.is_none() {
                        self.pending_status =
                            self.engine.as_ref().map(|e| e.request(Request::Status));
                    }
                }
                Notice::Closed => {
                    self.model.disconnected = true;
                    changed = true;
                }
            }
        }
        if let Some(rx) = &mut self.pending_status {
            match rx.try_recv() {
                Ok(r) => {
                    if let Some(s) = Snapshot::from_response(&r) {
                        self.model.snapshot = s;
                        changed = true;
                    }
                    self.pending_status = None;
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    self.pending_status = None;
                }
            }
        }
        while let Ok(a) = self.actions.try_recv() {
            self.handle_action(ctx, a);
        }
        if self.recompute_at.is_some_and(|t| Instant::now() >= t) {
            self.recompute_at = None;
            changed = true;
        }
        if let Some(t) = self.recompute_at {
            ctx.request_repaint_after(t.saturating_duration_since(Instant::now()));
        }
        if changed {
            self.refresh_tray();
        }
        // a throttled menu rebuild still waiting
        if let Some(tray) = &mut self.tray
            && let Some(after) = tray.update(
                self.model.tray_state(TooltipStyle::native(), &self.home),
                &self.model,
            )
        {
            ctx.request_repaint_after(after);
        }
    }

    fn refresh_tray(&mut self) {
        let state = self.model.tray_state(TooltipStyle::native(), &self.home);
        if let Some(tray) = &mut self.tray {
            tray.update(state, &self.model);
        }
    }

    fn texture(&mut self, ctx: &egui::Context, icon: StateIcon) -> egui::TextureHandle {
        self.textures
            .entry(icon)
            .or_insert_with(|| {
                let img = icons::render(icon, Flavour::Colored, 48);
                let size = [img.size as usize, img.size as usize];
                ctx.load_texture(
                    format!("state-{icon:?}"),
                    egui::ColorImage::from_rgba_unmultiplied(size, &img.pixels),
                    egui::TextureOptions::LINEAR,
                )
            })
            .clone()
    }

    fn state_icon(&mut self, ui: &mut egui::Ui, icon: StateIcon) {
        let tex = self.texture(ui.ctx(), icon);
        ui.add(egui::Image::new(&tex).fit_to_exact_size(egui::vec2(18.0, 18.0)));
    }

    fn status_page(&mut self, ui: &mut egui::Ui) {
        if self.model.disconnected {
            ui.colored_label(ui.visuals().error_fg_color, t!("status_disconnected"));
            ui.add_space(8.0);
        }
        if let Some(Engine::Attached { holder, .. }) = &self.engine {
            ui.label(t!("status_attached", holder = holder));
            ui.add_space(8.0);
        }
        if self.model.snapshot.accounts.is_empty() {
            ui.heading(t!("status_no_account"));
            ui.add_space(4.0);
            ui.label(t!("status_no_account_hint"));
            return;
        }
        let accounts = self.model.snapshot.accounts.clone();
        for account in &accounts {
            self.account_section(ui, account);
            ui.add_space(12.0);
        }
    }

    fn account_section(&mut self, ui: &mut egui::Ui, account: &AccountSnapshot) {
        let icon = if !account.connected || account.signed_out {
            StateIcon::Offline
        } else {
            StateIcon::Ok
        };
        ui.horizontal(|ui| {
            self.state_icon(ui, icon);
            ui.heading(&account.display_name);
        });
        let state = if account.signed_out {
            t!("account_signed_out").into_owned()
        } else if account.connected {
            t!("account_connected").into_owned()
        } else {
            account.state_string.clone()
        };
        ui.label(format!("{} — {state}", account.url));
        for e in &account.errors {
            ui.colored_label(ui.visuals().warn_fg_color, e);
        }
        let folders: Vec<FolderSnapshot> = self.model.folders_of(&account.id).cloned().collect();
        if folders.is_empty() {
            ui.label(t!("status_no_folders"));
        }
        for f in &folders {
            ui.separator();
            self.folder_row(ui, f);
        }
    }

    fn folder_row(&mut self, ui: &mut egui::Ui, f: &FolderSnapshot) {
        let icon = if f.paused {
            StateIcon::Pause
        } else if f.syncing {
            StateIcon::Sync
        } else if f.status == SyncStatus::Success && f.unresolved_conflicts {
            StateIcon::Warning
        } else {
            sync_state_icon(f.status)
        };
        ui.horizontal(|ui| {
            self.state_icon(ui, icon);
            ui.strong(nc_daemon::tray_status::short_gui_local_path(
                &f.local_path,
                &self.home,
            ));
            ui.weak(&f.remote_path);
        });
        // the folder's line of the tray tooltip (upstream's wording)
        let mut status = nc_daemon::tray_status::tray_tooltip_status_string(
            f.status,
            f.unresolved_conflicts,
            f.paused,
            f.progress.as_ref(),
        );
        if status.is_empty() {
            status = f.status_string.clone();
        }
        ui.label(status);
        for e in &f.errors {
            ui.colored_label(ui.visuals().warn_fg_color, e);
        }
        ui.horizontal(|ui| {
            let folder = Some(f.alias.clone());
            if f.paused {
                if ui.button(t!("folder_resume")).clicked() {
                    self.request(Request::Resume { folder });
                }
            } else if ui.button(t!("folder_pause")).clicked() {
                self.request(Request::Pause { folder });
            }
            if ui
                .add_enabled(!f.paused, egui::Button::new(t!("folder_sync_now")))
                .clicked()
            {
                self.request(Request::SyncNow {
                    folder: Some(f.alias.clone()),
                });
            }
            if ui.button(t!("folder_open")).clicked() {
                Self::open_path(&f.local_path);
            }
        });
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        let before = self.prefs.clone();
        ui.heading(t!("settings_appearance"));
        egui::Grid::new("appearance")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                ui.label(t!("settings_theme"));
                ui.horizontal(|ui| {
                    for th in Theme::ALL {
                        ui.selectable_value(&mut self.prefs.theme, th, t!(th.label_key()));
                    }
                });
                ui.end_row();

                let label = ui.label(t!("settings_zoom"));
                egui::ComboBox::from_id_salt("zoom")
                    .selected_text(format!("{:.0} %", self.prefs.zoom * 100.0))
                    .show_ui(ui, |ui| {
                        for z in theme::ZOOMS {
                            ui.selectable_value(
                                &mut self.prefs.zoom,
                                z,
                                format!("{:.0} %", z * 100.0),
                            );
                        }
                    })
                    .response
                    .labelled_by(label.id);
                ui.end_row();

                let label = ui.label(t!("settings_language"));
                let current = match &self.prefs.language {
                    None => t!("settings_language_system").into_owned(),
                    Some(code) => crate::i18n::LANGUAGES
                        .iter()
                        .find(|(c, _)| c == code)
                        .map(|(_, name)| (*name).to_owned())
                        .unwrap_or_else(|| code.clone()),
                };
                egui::ComboBox::from_id_salt("language")
                    .selected_text(current)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.prefs.language,
                            None,
                            t!("settings_language_system"),
                        );
                        for (code, name) in crate::i18n::LANGUAGES {
                            ui.selectable_value(
                                &mut self.prefs.language,
                                Some((*code).to_owned()),
                                *name,
                            );
                        }
                    })
                    .response
                    .labelled_by(label.id);
                ui.end_row();
            });
        if self.prefs != before {
            crate::i18n::apply(self.prefs.language.as_deref());
            theme::apply(ui.ctx(), self.prefs.theme, self.prefs.zoom);
            self.refresh_tray();
        }

        ui.add_space(16.0);
        ui.heading(t!("settings_general"));
        let system = self.autostart.system_enabled();
        let mut on = system || self.autostart.enabled();
        let r = ui
            .add_enabled(!system, egui::Checkbox::new(&mut on, t!("settings_autostart")))
            .on_disabled_hover_text(t!("settings_autostart_system"));
        if r.changed() {
            self.autostart_error = self
                .autostart
                .set_enabled(on)
                .err()
                .map(|e| t!("settings_autostart_error", error = e.to_string()).into_owned());
        }
        if let Some(e) = &self.autostart_error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        ui.add_space(8.0);
        if self.tray.is_some() {
            ui.label(t!("settings_close_to_tray"));
        } else if self.want_tray {
            ui.label(t!("settings_no_tray"));
        }
        if !self.config_file.is_empty() {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(t!("settings_config"));
                ui.monospace(&self.config_file);
            });
        }
    }

    /// The window's content (also what the UI tests drive).
    pub fn draw(&mut self, ui: &mut egui::Ui) {
        if !self.started {
            self.start(ui.ctx());
        }
        egui::Panel::top("pages").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.page, Page::Status, t!("page_status"));
                ui.selectable_value(&mut self.page, Page::Settings, t!("page_settings"));
            });
        });
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| match self.page {
                Page::Status => self.status_page(ui),
                Page::Settings => self.settings_page(ui),
            });
        });
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain(ctx);
        if ctx.input(|i| i.viewport().close_requested()) {
            if self.tray.is_some() && !self.quitting {
                // hide to the tray
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.visible = false;
            } else {
                self.quitting = true;
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, PREFS_KEY, &self.prefs);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(engine) = self.engine.take() {
            engine.shutdown();
        }
    }
}
