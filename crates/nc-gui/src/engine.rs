// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Connecting the GUI to an engine (§2.3 and decision D3 of
//! `docs/gui-plan.md`):
//!
//! 1. take the configuration's guard: the engine then runs in this process
//!    ([`InProcess`]), and serves the control endpoint so that `ncsync` and
//!    a second launch of the GUI reach it;
//! 2. if another GUI holds it, send it `show` and stop (single instance);
//! 3. if `ncsyncd` holds it, attach to it over its control endpoint
//!    ([`Remote`]).

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, OnceLock};

use nc_daemon::client::{EngineClient, InProcess, PendingResponse, Remote, Subscription};
use nc_daemon::config_file::{ConfigFile, ConfigLocation};
use nc_daemon::control::{Request, Response};
use nc_daemon::daemon::{DaemonHooks, ReloadResult};
use nc_daemon::event::Event;
use nc_daemon::folder_man::{FolderMan, ManagerRequest};
use nc_daemon::guard::{GuardError, InstanceGuard};
use nc_daemon::settings::Settings;
use nc_daemon::startup::{self, Options, ReloadHooks, StartupError};
use nc_daemon::ui_event::{Snapshot, UiEvent};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

/// The program name written in the lock file.
pub const PROGRAM: &str = "nc-client";

/// Wakes the GUI's event loop from another thread (set once the egui
/// context exists).
#[derive(Clone, Default)]
pub struct Waker(Arc<OnceLock<egui::Context>>);

impl Waker {
    pub fn set(&self, ctx: &egui::Context) {
        let _ = self.0.set(ctx.clone());
    }

    pub fn wake(&self) {
        if let Some(ctx) = self.0.get() {
            ctx.request_repaint();
        }
    }

    pub fn context(&self) -> Option<&egui::Context> {
        self.0.get()
    }
}

/// What the engine thread tells the GUI besides the [`UiEvent`]s.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// A second launch asked to raise the window.
    Show,
    /// An `nc://login/server:<url>` link: the account wizard on that
    /// server.
    Login(String),
    /// An event of the engine.
    Ui(Box<UiEvent>),
    /// The event stream ended (the engine stopped or the connection broke).
    Closed,
}

/// How the GUI reaches the engine.
pub enum Engine {
    /// The engine runs here; the guard is held until the GUI exits.
    Owned {
        engine: InProcess,
        _guard: InstanceGuard,
        socket: PathBuf,
    },
    /// `ncsyncd` runs it; the GUI drives it remotely.
    Attached { engine: Remote, holder: String },
}

impl Engine {
    pub fn client(&self) -> &dyn EngineClient {
        match self {
            Engine::Owned { engine, .. } => engine,
            Engine::Attached { engine, .. } => engine,
        }
    }

    pub fn request(&self, request: Request) -> PendingResponse {
        self.client().request(request)
    }

    pub fn subscribe(&self) -> Subscription {
        self.client().subscribe()
    }

    /// Whether the GUI drives a daemon it does not own (decision D10:
    /// "Sign out" becomes "Pause").
    pub fn is_attached(&self) -> bool {
        matches!(self, Engine::Attached { .. })
    }

    /// Stops an owned engine (running syncs get the shutdown grace).
    pub fn shutdown(self) {
        if let Engine::Owned { engine, socket, .. } = self {
            engine.shutdown();
            let _ = std::fs::remove_file(socket);
        }
    }
}

/// Why the GUI does not run.
#[derive(Debug)]
pub enum StartError {
    /// Another GUI already runs on this configuration and was raised.
    AlreadyRunning,
    /// Anything else, as a message for the user.
    Failed(String),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartError::AlreadyRunning => {
                f.write_str("nc-client already runs on this configuration; its window was raised")
            }
            StartError::Failed(m) => f.write_str(m),
        }
    }
}

/// The engine hooks of the GUI: the configuration hooks of `ncsyncd`, plus
/// `show`, which raises the window.
pub struct GuiHooks {
    inner: ReloadHooks,
    notices: mpsc::Sender<Notice>,
    waker: Waker,
}

impl DaemonHooks for GuiHooks {
    fn started(&mut self, tx: &UnboundedSender<Event>) {
        self.inner.started(tx);
    }

    fn reload(
        &mut self,
        fm: &mut FolderMan,
        config: Option<&str>,
        wipe: &[String],
    ) -> ReloadResult {
        self.inner.reload(fm, config, wipe)
    }

    fn control(
        &mut self,
        fm: &mut FolderMan,
        request: Request,
        tx: &UnboundedSender<Event>,
        reply: oneshot::Sender<Response>,
    ) {
        if request == Request::Show {
            let _ = self.notices.send(Notice::Show);
            self.waker.wake();
            let _ = reply.send(serde_json::json!({"ok": true}));
            return;
        }
        if let Request::LoginLink { server_url } = request {
            let _ = self.notices.send(Notice::Login(server_url));
            self.waker.wake();
            let _ = reply.send(serde_json::json!({"ok": true}));
            return;
        }
        self.inner.control(fm, request, tx, reply);
    }

    fn manager_request(&mut self, fm: &mut FolderMan, request: ManagerRequest) {
        // CredentialsNeeded also went out as a UiEvent; the
        // re-authentication window comes with P5.
        self.inner.manager_request(fm, request);
    }
}

/// Builds the folder manager like `ncsyncd` does, but a configuration
/// without accounts is fine: the GUI then offers to add one.
fn build(
    tx: &UnboundedSender<Event>,
    options: Options,
    socket: PathBuf,
    notices: mpsc::Sender<Notice>,
    waker: Waker,
) -> Result<nc_daemon::client::Built, String> {
    let settings = Settings::load(&options.location.config_file).map_err(|e| e.to_string())?;
    let cfg = ConfigFile::new(&settings);
    let fm_settings = startup::folder_man_settings(&cfg, startup::exclude_files(&options.location));
    let watcher = if options.no_watch {
        nc_daemon::folder_man::no_watcher()
    } else {
        nc_daemon::daemon::default_watcher_factory()
    };
    let mut fm = FolderMan::new(
        tx,
        fm_settings,
        Box::new(
            startup::FileSettingsStore::new(&options.location.config_file)
                .with_mode(options.location.mode.clone()),
        ),
        watcher,
    );
    match startup::setup(&mut fm, &options) {
        Ok(()) | Err(StartupError::NoAccount(_)) => {}
        Err(e) => return Err(e.to_string()),
    }
    nc_daemon::control::serve(&socket, tx.clone(), fm.ui_sender())
        .map_err(|e| format!("control endpoint {}: {e}", socket.display()))?;
    nc_daemon::shellext::start(&socket, tx);
    nc_daemon::socket_api::start(tx, &fm.ui_sender());
    let hooks = GuiHooks {
        inner: ReloadHooks::new(options),
        notices,
        waker,
    };
    Ok((fm, Box::new(hooks)))
}

/// Connects to the engine of `location` (see the module documentation).
/// `notices` receives [`Notice::Show`] from a second launch. With `show`
/// false, a GUI already running is only checked, not raised (a launch to
/// open a virtual file).
pub fn connect(
    location: &ConfigLocation,
    notices: mpsc::Sender<Notice>,
    waker: Waker,
    show: bool,
) -> Result<Engine, StartError> {
    let socket = nc_daemon::control::default_socket_path(location);
    match InstanceGuard::acquire(location, PROGRAM) {
        Ok(guard) => {
            let options = Options {
                location: location.clone(),
                trust: false,
                http_proxy: None,
                no_watch: false,
                no_push: false,
                official_config: None,
            };
            let s = socket.clone();
            let engine = InProcess::start(move |tx| build(tx, options, s, notices, waker))
                .map_err(StartError::Failed)?;
            Ok(Engine::Owned {
                engine,
                _guard: guard,
                socket,
            })
        }
        Err(GuardError::Held { holder, .. }) => {
            // KDSingleApplication: the message goes to the running instance.
            let remote = Remote::new(&socket);
            let program = holder.map(|h| h.program).unwrap_or_default();
            if program == PROGRAM {
                let request = if show { Request::Show } else { Request::Status };
                return match remote.request(request).blocking_recv() {
                    Ok(r) if r["ok"] == true => Err(StartError::AlreadyRunning),
                    _ => Err(StartError::Failed(format!(
                        "another nc-client holds {} but does not answer on {}",
                        location.config_file.display(),
                        socket.display()
                    ))),
                };
            }
            // ncsyncd (or ncsync while it edits): attach.
            match remote.request(Request::Status).blocking_recv() {
                Ok(r) if r["ok"] == true => Ok(Engine::Attached {
                    engine: remote,
                    holder: if program.is_empty() {
                        "ncsyncd".to_owned()
                    } else {
                        program
                    },
                }),
                Ok(r) => Err(StartError::Failed(format!(
                    "{} is in use by {program}, which refused the connection: {}",
                    location.config_file.display(),
                    r["error"]
                ))),
                Err(_) => Err(StartError::Failed(format!(
                    "{} is in use by {program}, which cannot be reached on {}",
                    location.config_file.display(),
                    socket.display()
                ))),
            }
        }
        Err(e) => Err(StartError::Failed(e.to_string())),
    }
}

/// Forwards the engine's events to `notices` on a thread of its own, and
/// wakes the GUI for each.
pub fn pump(mut sub: Subscription, notices: mpsc::Sender<Notice>, waker: Waker) {
    let spawned = std::thread::Builder::new()
        .name("nc-gui-events".to_owned())
        .spawn(move || {
            while let Some(e) = sub.blocking_recv() {
                if notices.send(Notice::Ui(Box::new(e))).is_err() {
                    return;
                }
                waker.wake();
            }
            let _ = notices.send(Notice::Closed);
            waker.wake();
        });
    if let Err(e) = spawned {
        log::error!(target: "nextcloud.gui", "cannot start the event thread: {e}");
    }
}

/// The current status, asked synchronously (at start and after
/// [`UiEvent::Lagged`]).
pub fn status(engine: &Engine) -> Option<Snapshot> {
    let r = engine.request(Request::Status).blocking_recv().ok()?;
    Snapshot::from_response(&r)
}
