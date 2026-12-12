// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The virtual files actions (`docs/vfs-plan.md` §6), which upstream
//! offers in the file manager extensions and the settings folder menu:
//!
//! * `ncsync availability PATH... [--always-local | --online-only]`: the
//!   socket API's availability text, `MAKE_AVAILABLE_LOCALLY` and
//!   `MAKE_ONLINE_ONLY` (`socketapi.cpp:1017-1060,1492-1560`);
//! * `ncsync hydrate FILE.nextcloud... [--wait | --open]`: a double click on
//!   a suffix file (`Application::openVirtualFile`);
//! * `ncsync folder vfs FOLDER on|off`: "Enable / Disable virtual file
//!   support" (`AccountSettings::slotEnableVfsCurrentFolder`,
//!   `slotDisableVfsCurrentFolder`).
//!
//! They go through the running engine (`ncsyncd` or `nc-client`). Without
//! one, what does not need it is applied to the folder's journal (suffix
//! pin states, a file marked for download), and picked up at the engine's
//! next start, which runs a full local discovery; switching virtual files
//! on or off and waiting for a download need the engine.

use std::path::Path;
use std::process::ExitCode;

use clap::Args;
use nc_daemon::control::{PinStateArg, Request};
use nc_daemon::manage::{self, Context};
use nc_daemon::ui_event::Availability;

use crate::config_cmds::{DaemonAnswer, ask_daemon, fail};

/// The suffix of a suffix-mode virtual file (`APPLICATION_DOTVIRTUALFILE_SUFFIX`).
const SUFFIX: &str = nc_sync::vfs::APPLICATION_DOTVIRTUALFILE_SUFFIX;

#[derive(Args, Debug)]
pub struct AvailabilityArgs {
    /// Files or folders inside a virtual files folder (local paths; the
    /// folder's own path is its root).
    #[arg(required = true, value_name = "PATH")]
    paths: Vec<String>,
    /// "Make always available locally": download them and keep them.
    #[arg(long = "always-local", conflicts_with = "online_only")]
    always_local: bool,
    /// "Free up local space": replace them with virtual files.
    #[arg(long = "online-only")]
    online_only: bool,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
pub struct HydrateArgs {
    /// Virtual files to download (`name.nextcloud`; the name without the
    /// suffix is accepted when the suffix file exists).
    #[arg(required = true, value_name = "FILE")]
    paths: Vec<String>,
    /// Wait until the folder's sync downloaded them (needs a running
    /// ncsyncd or nc-client).
    #[arg(long)]
    wait: bool,
    /// Open each file with the default application once downloaded, like
    /// a double click on the .nextcloud file (implies --wait).
    #[arg(long)]
    open: bool,
}

/// A path as the engine compares it: absolute, with its symbolic links
/// resolved when it exists (the folders' paths are canonical).
fn engine_path(path: &str) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| Path::new(path).to_path_buf());
    let resolved = std::fs::canonicalize(&abs).unwrap_or(abs);
    nc_platform::paths::from_native(&resolved.to_string_lossy())
}

/// The folder and relative path of `path` in the configuration, for the
/// actions without an engine.
fn offline_target(ctx: &Context, path: &str) -> Result<(manage::FolderSummary, String), String> {
    let settings = ctx.load().map_err(|e| e.to_string())?;
    manage::folder_for_path(&settings, path)
        .or_else(|_| manage::folder_for_path(&settings, &engine_path(path)))
        .map_err(|e| e.to_string())
}

/// Whether the engine answered that it has no folder for the path: its
/// journal is then free to edit here.
fn not_loaded(e: &str) -> bool {
    e.ends_with("is not inside a synced folder")
}

fn label(state: PinStateArg) -> &'static str {
    match state {
        PinStateArg::AlwaysLocal => "always available locally",
        PinStateArg::OnlineOnly => "online only",
        PinStateArg::Unspecified => "unspecified",
        PinStateArg::Inherited => "inherited",
    }
}

/// `ncsync availability`.
pub fn run_availability(ctx: &Context, args: AvailabilityArgs) -> ExitCode {
    let state = if args.always_local {
        Some(PinStateArg::AlwaysLocal)
    } else if args.online_only {
        Some(PinStateArg::OnlineOnly)
    } else {
        None
    };
    let mut code = ExitCode::SUCCESS;
    let mut out = Vec::new();
    for path in &args.paths {
        let request = match state {
            Some(state) => Request::SetPinState {
                path: engine_path(path),
                state,
            },
            None => Request::Availability {
                path: engine_path(path),
            },
        };
        let result = match ask_daemon(ctx, &request) {
            DaemonAnswer::Done(v) => Ok((v, true)),
            DaemonAnswer::Refused(e) if !not_loaded(&e) => Err(format!("ncsyncd: {e}")),
            _ => offline_availability(ctx, path, state).map(|v| (v, false)),
        };
        match result {
            Ok((v, by_engine)) => {
                let folder = v["folder"].as_str().unwrap_or_default();
                match state {
                    Some(state) => {
                        if !args.json {
                            println!(
                                "{path}: made {} (folder {folder}); {}",
                                label(state),
                                if by_engine {
                                    "the running engine syncs it now."
                                } else {
                                    "ncsyncd is not running: its next start applies it."
                                }
                            );
                        }
                    }
                    None => {
                        if !args.json {
                            let a: Option<Availability> =
                                serde_json::from_value(v["availability"].clone()).ok();
                            println!("{path}: {}", a.map(Availability::text).unwrap_or("unknown"));
                        }
                    }
                }
                let mut v = v;
                v["local_path"] = serde_json::Value::String(path.clone());
                out.push(v);
            }
            Err(e) => {
                eprintln!("Error: {path}: {e}");
                code = ExitCode::FAILURE;
            }
        }
    }
    if args.json {
        println!("{}", serde_json::Value::Array(out));
    }
    code
}

fn offline_availability(
    ctx: &Context,
    path: &str,
    state: Option<PinStateArg>,
) -> Result<serde_json::Value, String> {
    let (folder, rel) = offline_target(ctx, path)?;
    match state {
        Some(state) => {
            manage::set_pin_state_offline(&folder, &rel, state.into())
                .map_err(|e| e.to_string())?;
            Ok(serde_json::json!({"ok": true, "folder": folder.alias, "path": rel}))
        }
        None => {
            let a = manage::availability_offline(&folder, &rel).map_err(|e| e.to_string())?;
            Ok(serde_json::json!({
                "ok": true,
                "folder": folder.alias,
                "path": rel,
                "availability": Availability::from(a),
            }))
        }
    }
}

/// The suffix file of a path given to `hydrate`.
fn virtual_file(path: &str) -> String {
    let with_suffix = format!("{path}{SUFFIX}");
    if !path.ends_with(SUFFIX) && Path::new(&with_suffix).exists() {
        with_suffix
    } else {
        path.to_owned()
    }
}

/// `ncsync hydrate`.
pub fn run_hydrate(ctx: &Context, args: HydrateArgs) -> ExitCode {
    let mut code = ExitCode::SUCCESS;
    let socket = nc_daemon::control::default_socket_path(&ctx.location);
    for path in &args.paths {
        let file = virtual_file(path);
        if args.wait || args.open {
            let client = nc_daemon::client::Remote::new(&socket);
            match nc_daemon::client::hydrate_and_wait(
                &client,
                &engine_path(&file),
                nc_daemon::client::HYDRATION_TIMEOUT,
            ) {
                Ok(Some(hydrated)) => {
                    println!("{path}: downloaded to {}", hydrated.display());
                    if args.open
                        && let Err(e) = opener::open(&hydrated)
                    {
                        eprintln!("Error: cannot open {}: {e}", hydrated.display());
                        code = ExitCode::FAILURE;
                    }
                }
                Ok(None) => {
                    eprintln!("Error: {path}: the sync ended without downloading it");
                    code = ExitCode::FAILURE;
                }
                Err(e) => {
                    eprintln!("Error: {path}: {e}");
                    code = ExitCode::FAILURE;
                }
            }
            continue;
        }
        let request = Request::Hydrate {
            path: engine_path(&file),
        };
        let result = match ask_daemon(ctx, &request) {
            DaemonAnswer::Done(_) => Ok("the running engine downloads it now."),
            DaemonAnswer::Refused(e) if !not_loaded(&e) => Err(format!("ncsyncd: {e}")),
            _ => offline_target(ctx, &file)
                .and_then(|(folder, rel)| {
                    manage::hydrate_offline(&folder, &rel).map_err(|e| e.to_string())
                })
                .map(|()| "ncsyncd is not running: its next start downloads it."),
        };
        match result {
            Ok(how) => println!("{path}: marked for download; {how}"),
            Err(e) => {
                eprintln!("Error: {path}: {e}");
                code = ExitCode::FAILURE;
            }
        }
    }
    code
}

/// `ncsync folder vfs FOLDER on|off`.
pub fn run_folder_vfs(ctx: &Context, folder: &str, enabled: bool) -> ExitCode {
    let folder = match ctx.load().and_then(|s| manage::find_folder(&s, folder)) {
        Ok(f) => f,
        Err(e) => return fail(e),
    };
    let request = Request::SetVirtualFiles {
        folder: folder.alias.clone(),
        enabled,
    };
    match ask_daemon(ctx, &request) {
        DaemonAnswer::Done(v) => {
            if enabled {
                println!(
                    "Enabled virtual files for folder {} ({}).",
                    folder.alias, folder.local_path
                );
                if nc_sync::vfs::best_available_vfs_mode() == nc_sync::vfs::VfsMode::WithSuffix {
                    // askExperimentalVirtualFilesFeature (guiutility.cpp:127-146)
                    println!(
                        "This is the experimental suffix mode: a file you make online only becomes a tiny \"{SUFFIX}\" file; download it with `ncsync hydrate`. The files already there are kept, excluded subfolders become online only and the selective sync is reset."
                    );
                }
            } else {
                println!(
                    "Disabled virtual files for folder {} ({}): the files that are online only are downloaded.",
                    folder.alias, folder.local_path
                );
            }
            if v["pending"] == true {
                println!("The switch happens once the running sync has stopped.");
            }
            ExitCode::SUCCESS
        }
        DaemonAnswer::NotRunning => fail(format!(
            "switching virtual files needs the engine: start ncsyncd (or nc-client) for folder {}, then try again",
            folder.alias
        )),
        DaemonAnswer::Refused(e) => fail(format!("ncsyncd: {e}")),
    }
}
