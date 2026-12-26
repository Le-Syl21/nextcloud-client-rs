// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The desktop GUI of nextcloud-client-rs (`nc-client`): an egui window
//! and a tray icon on top of the engine of `nc-daemon`, run in this
//! process or attached to a running `ncsyncd` (see `docs/gui-plan.md`).

rust_i18n::i18n!("locales", fallback = "en");

pub mod activity;
pub mod app;
pub mod assistant;
pub mod autostart;
pub mod calls;
pub mod cloud_providers;
pub mod conflict;
pub mod engine;
pub mod file_actions;
pub mod folder_wizard;
pub mod i18n;
pub mod icons;
pub mod ignore_editor;
pub mod logging;
pub mod model;
pub mod notify;
pub mod search;
pub mod selective;
pub mod share;
pub mod status_text;
pub mod talk;
pub mod theme;
pub mod tray;
pub mod updater;
pub mod uri_scheme;
pub mod userstatus;
pub mod wizard;

use std::process::ExitCode;

use nc_daemon::config_file::ConfigLocation;

/// The suffix of the virtual files `nc-client` opens
/// (`APPLICATION_DOTVIRTUALFILE_SUFFIX`).
pub const VIRTUAL_FILE_SUFFIX: &str = nc_daemon::ui_event::APPLICATION_DOTVIRTUALFILE_SUFFIX;

/// How the GUI is started.
#[derive(Clone, Debug, Default)]
pub struct RunOptions {
    /// No window at start (an automatic start): only the tray.
    pub background: bool,
    /// Another configuration file than the user's `ncsyncd.cfg`.
    pub config: Option<std::path::PathBuf>,
    /// Virtual files to open (`name.nextcloud`, a double click in the file
    /// manager): hydrated, then opened (`Application::openVirtualFile`).
    pub virtual_files: Vec<std::path::PathBuf>,
    /// `nc://` links ([`uri_scheme`]): "Edit locally" of the web interface
    /// and the login links.
    pub links: Vec<String>,
}

/// Runs the GUI until the user quits.
pub fn run(options: RunOptions) -> ExitCode {
    let mut location = match ConfigLocation::user() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("nc-client: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(c) = &options.config {
        location = location.with_config_file(c);
    }
    let waker = engine::Waker::default();
    let (notices_tx, notices_rx) = std::sync::mpsc::channel();
    let socket = nc_daemon::control::default_socket_path(&location);
    // Application::parseOptions and handleUriSchemeRequest
    let mut edits = Vec::new();
    let mut logins = Vec::new();
    for link in &options.links {
        match uri_scheme::parse(link) {
            Ok(uri_scheme::Action::Login { server_url }) => logins.push(server_url),
            Ok(edit) => edits.push(edit),
            Err(e) => {
                log::warn!(target: "nextcloud.gui.urischemehandler", "Could not handle URI scheme request: {e}");
                uri_scheme::show_warning(&e);
            }
        }
    }
    // Opening a file does not show the window; a login link does.
    let show = (options.virtual_files.is_empty() && edits.is_empty()) || !logins.is_empty();
    let engine = match engine::connect(&location, notices_tx.clone(), waker.clone(), show) {
        Ok(e) => e,
        Err(engine::StartError::AlreadyRunning) => {
            // The running instance syncs; this launch waits and opens.
            use nc_daemon::client::EngineClient;
            let client = nc_daemon::client::Remote::new(&socket);
            let mut ok = open_virtual_files(&socket, &options.virtual_files);
            ok &= open_links(&client, &edits);
            for server_url in logins {
                let r = client.request(nc_daemon::control::Request::LoginLink { server_url });
                ok &= r.blocking_recv().is_ok_and(|r| r["ok"] == true);
            }
            if show {
                log::info!(target: "nextcloud.gui", "{}", engine::StartError::AlreadyRunning);
            }
            return if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
        Err(e) => {
            eprintln!("nc-client: {e}");
            return ExitCode::FAILURE;
        }
    };
    let viewport = egui::ViewportBuilder::default()
        .with_title(autostart::APP_NAME)
        .with_app_id(autostart::APP_ID)
        .with_icon({
            let icon = icons::app_icon(128);
            egui::IconData {
                rgba: icon.pixels,
                width: icon.size,
                height: icon.size,
            }
        })
        .with_inner_size([560.0, 640.0])
        .with_min_inner_size([360.0, 320.0])
        .with_visible(!options.background && show);
    let native = eframe::NativeOptions {
        viewport,
        persistence_path: dirs::config_dir().map(|d| d.join("nc-client/window.ron")),
        // See the eframe entry of the Windows dependencies in Cargo.toml.
        #[cfg(windows)]
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    let config_file = location.config_file.to_string_lossy().into_owned();
    // Opening a virtual file does not show the window.
    let background = options.background || !show;
    for server_url in logins {
        let _ = notices_tx.send(engine::Notice::Login(server_url));
    }
    // macOS sends the links as Apple events (QFileOpenEvent upstream).
    #[cfg(target_os = "macos")]
    {
        let (socket, notices, waker) = (socket.clone(), notices_tx.clone(), waker.clone());
        nc_platform::macos_url_events::install(move |url| {
            handle_link_event(&url, &socket, &notices, &waker)
        });
    }
    // FolderMan's constructor
    let _ = std::thread::Builder::new()
        .name("nc-uri-handler".to_owned())
        .spawn(uri_scheme::register_uri_handler_for_local_editing);
    if !options.virtual_files.is_empty() || !edits.is_empty() {
        let files = options.virtual_files.clone();
        let spawned = std::thread::Builder::new()
            .name("nc-open-virtual-files".to_owned())
            .spawn(move || {
                open_virtual_files(&socket, &files);
                open_links(&nc_daemon::client::Remote::new(&socket), &edits);
            });
        if let Err(e) = spawned {
            log::error!(target: "nextcloud.gui", "cannot open the virtual files: {e}");
        }
    }
    let result = eframe::run_native(
        autostart::APP_NAME,
        native,
        Box::new(move |cc| {
            Ok(Box::new(app::App::new(
                cc,
                engine,
                (notices_tx, notices_rx),
                waker,
                app::Options {
                    background,
                    config_file,
                },
            )))
        }),
    );
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("nc-client: {e}");
            ExitCode::FAILURE
        }
    }
}

/// A link the system sent the running GUI (macOS): `handleUriSchemeRequest`.
#[cfg(target_os = "macos")]
fn handle_link_event(
    url: &str,
    socket: &std::path::Path,
    notices: &std::sync::mpsc::Sender<engine::Notice>,
    waker: &engine::Waker,
) {
    let socket = socket.to_owned();
    match uri_scheme::parse(url) {
        Ok(uri_scheme::Action::Login { server_url }) => {
            let _ = notices.send(engine::Notice::Login(server_url));
            waker.wake();
        }
        parsed => {
            // The job waits for a sync: not on the event loop's thread.
            let _ = std::thread::Builder::new()
                .name("nc-open-link".to_owned())
                .spawn(move || match parsed {
                    Ok(edit) => {
                        open_links(&nc_daemon::client::Remote::new(&socket), &[edit]);
                    }
                    Err(e) => {
                        log::warn!(target: "nextcloud.gui.urischemehandler", "Could not handle URI scheme request: {e}");
                        uri_scheme::show_warning(&e);
                    }
                });
        }
    }
}

/// The "Edit locally" links ([`uri_scheme::edit_locally`]), one after the
/// other. False when one of them failed.
fn open_links(client: &dyn nc_daemon::client::EngineClient, edits: &[uri_scheme::Action]) -> bool {
    let mut ok = true;
    for edit in edits {
        if let uri_scheme::Action::OpenLocalEdit {
            user_id,
            rel_path,
            token,
        } = edit
        {
            ok &= uri_scheme::edit_locally(client, user_id, rel_path, token);
        }
    }
    ok
}

/// `Application::openVirtualFile(filename)` (`application.cpp:1375-1395`)
/// through the engine's control endpoint (this process' engine or the
/// running instance's): hydrate each file, wait for the folder's sync,
/// then open the real file. False when one of them failed.
pub fn open_virtual_files(socket: &std::path::Path, files: &[std::path::PathBuf]) -> bool {
    let client = nc_daemon::client::Remote::new(socket);
    let mut ok = true;
    for f in files {
        let path = std::path::absolute(f).unwrap_or_else(|_| f.clone());
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        let path = nc_platform::paths::from_native(&path.to_string_lossy());
        match nc_daemon::client::hydrate_and_wait(
            &client,
            &path,
            nc_daemon::client::HYDRATION_TIMEOUT,
        ) {
            Ok(Some(file)) => {
                if let Err(e) = opener::open(&file) {
                    log::warn!(target: "nextcloud.gui", "cannot open {}: {e}", file.display());
                    ok = false;
                }
            }
            Ok(None) => {
                log::warn!(target: "nextcloud.gui", "{path} was not downloaded by the sync");
                ok = false;
            }
            Err(e) => {
                // Upstream only logs ("TODO: show a QMessageBox for errors").
                log::warn!(target: "nextcloud.gui", "Can't open {path}: {e}");
                ok = false;
            }
        }
    }
    ok
}
