// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! `nc-client`: the desktop sync client (window and tray icon).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;

/// Desktop sync client for Nextcloud (unofficial Rust port of the official
/// client). A second launch raises the running window.
#[derive(Parser, Debug)]
#[command(version)]
struct Cli {
    /// Start in the system tray, without showing the window.
    #[arg(long)]
    background: bool,
    /// Use this configuration file instead of the user's ncsyncd.cfg.
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Log debug messages.
    #[arg(long)]
    logdebug: bool,
    /// Virtual files to open (`name.nextcloud`): they are downloaded by
    /// the running client, then opened with their default application.
    #[arg(value_name = "FILE")]
    files: Vec<PathBuf>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    nc_gui::logging::init(cli.logdebug);
    // Application::parseOptions: an argument ending in the virtual file
    // suffix is a virtual file to open; other arguments are ignored.
    let virtual_files = cli
        .files
        .into_iter()
        .filter(|f| f.to_string_lossy().ends_with(nc_gui::VIRTUAL_FILE_SUFFIX))
        .collect();
    nc_gui::run(nc_gui::RunOptions {
        background: cli.background,
        config: cli.config,
        virtual_files,
    })
}
