// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The desktop GUI of nextcloud-client-rs (`nc-client`): an egui window
//! and a tray icon on top of the engine of `nc-daemon`, run in this
//! process or attached to a running `ncsyncd` (see `docs/gui-plan.md`).

rust_i18n::i18n!("locales", fallback = "en");

pub mod activity;
pub mod app;
pub mod autostart;
pub mod calls;
pub mod conflict;
pub mod engine;
pub mod folder_wizard;
pub mod i18n;
pub mod icons;
pub mod ignore_editor;
pub mod logging;
pub mod model;
pub mod notify;
pub mod selective;
pub mod theme;
pub mod tray;
pub mod wizard;

use std::process::ExitCode;

use nc_daemon::config_file::ConfigLocation;

/// How the GUI is started.
#[derive(Clone, Debug, Default)]
pub struct RunOptions {
    /// No window at start (an automatic start): only the tray.
    pub background: bool,
    /// Another configuration file than the user's `ncsyncd.cfg`.
    pub config: Option<std::path::PathBuf>,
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
    let engine = match engine::connect(&location, notices_tx.clone(), waker.clone()) {
        Ok(e) => e,
        Err(engine::StartError::AlreadyRunning) => {
            log::info!(target: "nextcloud.gui", "{}", engine::StartError::AlreadyRunning);
            return ExitCode::SUCCESS;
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
        .with_visible(!options.background);
    let native = eframe::NativeOptions {
        viewport,
        persistence_path: dirs::config_dir().map(|d| d.join("nc-client/window.ron")),
        // See the eframe entry of the Windows dependencies in Cargo.toml.
        #[cfg(windows)]
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    let config_file = location.config_file.to_string_lossy().into_owned();
    let background = options.background;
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
