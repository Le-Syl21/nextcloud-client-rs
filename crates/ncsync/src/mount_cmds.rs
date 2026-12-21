// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! `ncsync mount`: shows a remote folder of a configured account as a
//! local filesystem, without syncing it (see `docs/mount-plan.md`).

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::Args;
use nc_daemon::manage;

use crate::config_cmds::{self, ConfigArgs, HttpArgs, fail};

#[derive(Args, Debug)]
pub struct MountArgs {
    /// Where to show the files: an empty folder (Linux, macOS); a free
    /// drive letter such as N: or a folder that does not exist yet
    /// (Windows, with WinFsp - Windows File System Proxy, Copyright (C) Bill
    /// Zissimopoulos, https://github.com/winfsp/winfsp; get it from
    /// https://winfsp.dev/rel/ or the installer's "Drive mount" component).
    mountpoint: PathBuf,
    /// Account id (needed when several accounts are configured; see
    /// `ncsync account list`).
    #[arg(long, value_name = "ID")]
    account: Option<String>,
    /// Remote folder to show (default: all files).
    #[arg(long, value_name = "PATH", default_value = "/")]
    remote: String,
    /// Refuse every change.
    #[arg(long)]
    read_only: bool,
    /// Where files read are cached and files written wait for their upload
    /// (default: the user's cache folder, ncsync/mount/ACCOUNT/REMOTE).
    #[arg(long, value_name = "DIR")]
    cache_dir: Option<PathBuf>,
    /// How much of the files read to keep in the cache (e.g. 500M, 5G).
    #[arg(long, value_name = "SIZE", default_value = "5G", value_parser = parse_size)]
    cache_size: u64,
    /// How long a folder listing is reused when the server has no push
    /// notifications (e.g. 10s, 2m).
    #[arg(long, value_name = "DURATION", default_value = "10s", value_parser = parse_duration)]
    dir_cache_ttl: Duration,
    /// Let other users access the files too (needs user_allow_other in
    /// /etc/fuse.conf; ignored on Windows).
    #[arg(long)]
    allow_other: bool,
    #[command(flatten)]
    http: HttpArgs,
}

/// `500M`, `5G`, `1024` (bytes); `K`/`M`/`G`/`T` are powers of 1024.
pub(crate) fn parse_size(s: &str) -> Result<u64, String> {
    let s = s.trim();
    let (num, unit) = match s.find(|c: char| !c.is_ascii_digit()) {
        Some(i) => (&s[..i], s[i..].trim().to_ascii_uppercase()),
        None => (s, String::new()),
    };
    let n: u64 = num.parse().map_err(|_| format!("invalid size {s:?}"))?;
    let shift = match unit.trim_end_matches(['B', 'I']) {
        "" => 0,
        "K" => 10,
        "M" => 20,
        "G" => 30,
        "T" => 40,
        _ => return Err(format!("invalid size {s:?}")),
    };
    n.checked_mul(1 << shift)
        .ok_or_else(|| format!("size {s:?} too large"))
}

/// `10s`, `2m`, `1h`, or seconds.
pub(crate) fn parse_duration(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let (num, mult) = match s.chars().last() {
        Some('s') => (&s[..s.len() - 1], 1),
        Some('m') => (&s[..s.len() - 1], 60),
        Some('h') => (&s[..s.len() - 1], 3600),
        _ => (s, 1),
    };
    let n: u64 = num
        .trim()
        .parse()
        .map_err(|_| format!("invalid duration {s:?}"))?;
    Ok(Duration::from_secs(n * mult))
}

/// A folder name for a remote path (`/Photos/2024` → `Photos_2024`).
fn cache_name(remote: &str) -> String {
    let t = remote.trim_matches('/');
    if t.is_empty() {
        return "_root".to_owned();
    }
    t.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// FUSE mounts on an empty folder.
#[cfg(not(windows))]
fn check_mountpoint(mountpoint: &std::path::Path) -> Result<(), String> {
    match std::fs::read_dir(mountpoint) {
        Ok(mut rd) => match rd.next() {
            Some(_) => Err(format!("{} is not empty", mountpoint.display())),
            None => Ok(()),
        },
        Err(e) => Err(format!("{}: {e}", mountpoint.display())),
    }
}

/// WinFsp mounts on a free drive letter or makes the folder. Without
/// WinFsp, says so before anything else.
#[cfg(windows)]
fn check_mountpoint(mountpoint: &std::path::Path) -> Result<(), String> {
    nc_mount::win::load_winfsp()?;
    nc_mount::win::check_mountpoint(mountpoint)
}

pub fn run(args: MountArgs, config: ConfigArgs) -> ExitCode {
    config_cmds::init_logging();
    let ctx = match config_cmds::context(&config, Some(&args.http)) {
        Ok(c) => c,
        Err(e) => return fail(e),
    };
    let settings = match ctx.load() {
        Ok(s) => s,
        Err(e) => return fail(e),
    };
    let accounts = manage::list_accounts(&settings);
    let id = match (&args.account, accounts.as_slice()) {
        (Some(id), _) => id.clone(),
        (None, [one]) => one.id.clone(),
        (None, []) => return fail("no account configured (see `ncsync account add`)"),
        (None, _) => return fail("several accounts are configured: choose one with --account"),
    };
    if let Err(e) = check_mountpoint(&args.mountpoint) {
        return fail(e);
    }
    let cache_dir = match args.cache_dir.clone().or_else(|| {
        dirs::cache_dir().map(|d| {
            d.join("ncsync")
                .join("mount")
                .join(&id)
                .join(cache_name(&args.remote))
        })
    }) {
        Some(d) => d,
        None => return fail("no cache folder: give one with --cache-dir"),
    };
    let rt = match nc_mount::runtime() {
        Ok(rt) => rt,
        Err(e) => return fail(format!("Could not start the event loop: {e}")),
    };
    let store = config_cmds::keyring(&ctx);
    let account = match rt.block_on(manage::connected_account(&ctx, &id, store.as_deref())) {
        Ok((_, account)) => Arc::new(account),
        Err(e) => return fail(e),
    };
    let mut opts = nc_mount::MountOptions::new(cache_dir);
    opts.remote_root = args.remote.clone();
    opts.read_only = args.read_only;
    opts.cache_size = args.cache_size;
    opts.dir_cache_ttl = args.dir_cache_ttl;
    println!(
        "Showing {} of {} in {} (Ctrl-C to stop).",
        args.remote,
        account.display_name(),
        args.mountpoint.display()
    );
    #[cfg(windows)]
    println!("{}", nc_mount::win::WINFSP_NOTICE);
    match nc_mount::run(
        &rt,
        account,
        ctx.http.clone(),
        &args.mountpoint,
        opts,
        args.allow_other,
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_durations() {
        assert_eq!(parse_size("1024"), Ok(1024));
        assert_eq!(parse_size("500M"), Ok(500 << 20));
        assert_eq!(parse_size("5G"), Ok(5 << 30));
        assert_eq!(parse_size("2GiB"), Ok(2 << 30));
        assert!(parse_size("5X").is_err());
        assert_eq!(parse_duration("10s"), Ok(Duration::from_secs(10)));
        assert_eq!(parse_duration("2m"), Ok(Duration::from_secs(120)));
        assert_eq!(parse_duration("30"), Ok(Duration::from_secs(30)));
        assert_eq!(cache_name("/"), "_root");
        assert_eq!(cache_name("/Photos/2024 x/"), "Photos_2024_x");
    }
}
