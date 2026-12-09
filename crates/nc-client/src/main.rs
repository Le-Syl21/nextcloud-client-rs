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
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let level = if cli.logdebug { "debug" } else { "info" };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(level)).init();
    nc_gui::run(nc_gui::RunOptions {
        background: cli.background,
        config: cli.config,
    })
}
