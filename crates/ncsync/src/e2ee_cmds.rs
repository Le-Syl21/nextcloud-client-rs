// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! `ncsync e2ee setup|status|show-mnemonic|forget` (docs/e2ee-plan.md §7).

use std::io::IsTerminal as _;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Subcommand};
use nc_daemon::e2ee::{Initialized, VaultSource};
use nc_daemon::manage;

use crate::config_cmds::{ConfigArgs, HttpArgs, context, fail, init_logging, keyring, runtime};

#[derive(Subcommand, Debug)]
pub enum E2eeCommand {
    /// Show whether end-to-end encryption is set up for an account.
    Status(AccountArg),
    /// Set up end-to-end encryption for an account: read the keys stored on
    /// the server with the 12-word mnemonic, or generate them (first device,
    /// --generate) and print the new mnemonic once.
    Setup(SetupArgs),
    /// Print the stored mnemonic of an account (asks for confirmation).
    ShowMnemonic(ShowArgs),
    /// Delete the locally stored keys and mnemonic of an account (the
    /// server keeps them; encrypted folders stop syncing here).
    Forget(AccountArg),
}

#[derive(Args, Debug)]
pub struct AccountArg {
    /// Account id (see `ncsync account list`).
    id: String,
    #[command(flatten)]
    http: HttpArgs,
}

#[derive(Args, Debug)]
pub struct SetupArgs {
    /// Account id (see `ncsync account list`).
    id: String,
    /// Read the mnemonic from FILE instead of asking for it.
    #[arg(long = "mnemonic-file", value_name = "FILE")]
    mnemonic_file: Option<PathBuf>,
    /// When the user has no keys on the server, generate them (the mnemonic
    /// is printed once: write it down).
    #[arg(long)]
    generate: bool,
    #[command(flatten)]
    http: HttpArgs,
}

#[derive(Args, Debug)]
pub struct ShowArgs {
    /// Account id.
    id: String,
    /// Do not ask for confirmation.
    #[arg(long)]
    yes: bool,
}

pub fn run(cmd: E2eeCommand, config: ConfigArgs) -> ExitCode {
    init_logging();
    let http = match &cmd {
        E2eeCommand::Status(a) | E2eeCommand::Forget(a) => Some(&a.http),
        E2eeCommand::Setup(a) => Some(&a.http),
        E2eeCommand::ShowMnemonic(_) => None,
    };
    let ctx = match context(&config, http) {
        Ok(c) => c,
        Err(e) => return fail(e),
    };
    let store = keyring(&ctx);
    let store = store.as_deref();
    let rt = match runtime() {
        Ok(rt) => rt,
        Err(e) => return fail(e),
    };
    match cmd {
        E2eeCommand::Status(a) => match rt.block_on(manage::e2ee_status(&ctx, &a.id, store)) {
            Ok(s) => {
                println!(
                    "Account {}: {}@{}",
                    s.account.id,
                    s.account.credentials_user(),
                    s.account.url
                );
                if !s.available {
                    println!("End-to-end encryption: not offered by the server.");
                    return ExitCode::SUCCESS;
                }
                println!("End-to-end encryption API version: {:.1}", s.api_version);
                println!(
                    "Keys on the server: {}",
                    if s.keys_on_server { "yes" } else { "no" }
                );
                match s.stored_fingerprint {
                    Some(f) => println!("Set up here: yes (certificate SHA-256 {f})"),
                    None => println!("Set up here: no (`ncsync e2ee setup {}`)", s.account.id),
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },
        E2eeCommand::Setup(a) => {
            let mnemonic = match &a.mnemonic_file {
                Some(f) => match std::fs::read_to_string(f) {
                    Ok(s) => Some(s.trim().to_owned()),
                    Err(e) => return fail(format!("cannot read {}: {e}", f.display())),
                },
                None => None,
            };
            let mut result = rt.block_on(manage::e2ee_setup(
                &ctx,
                &a.id,
                mnemonic.as_deref(),
                a.generate,
                store,
            ));
            if mnemonic.is_none()
                && matches!(&result, Err(manage::ManageError::Server(m)) if m.contains("mnemonic"))
                && std::io::stdin().is_terminal()
            {
                let typed =
                    match rpassword::prompt_password("End-to-end encryption mnemonic (12 words): ")
                    {
                        Ok(t) => t,
                        Err(e) => return fail(e),
                    };
                result = rt.block_on(manage::e2ee_setup(
                    &ctx,
                    &a.id,
                    Some(typed.trim()),
                    a.generate,
                    store,
                ));
            }
            match result {
                Ok((init, source)) => {
                    let where_ = match source {
                        VaultSource::Keyring => "the keyring".to_owned(),
                        VaultSource::Files(d) => format!("files in {} (mode 0600)", d.display()),
                    };
                    match &init {
                        Initialized::Generated(k) => {
                            println!(
                                "Generated new end-to-end encryption keys; the server signed the certificate."
                            );
                            println!(
                                "Your mnemonic, needed on every other device (write it down, it is shown once):"
                            );
                            println!();
                            println!("    {}", k.mnemonic.as_str());
                            println!();
                        }
                        Initialized::Fetched(_) => {
                            println!("Read the end-to-end encryption keys from the server.")
                        }
                    }
                    println!(
                        "Certificate SHA-256: {}",
                        init.keys().certificate_fingerprint()
                    );
                    println!("Stored in {where_}.");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        E2eeCommand::ShowMnemonic(a) => {
            if !a.yes {
                if !std::io::stdin().is_terminal() {
                    return fail("refusing to print the mnemonic without a terminal (use --yes)");
                }
                eprint!(
                    "Print the mnemonic of account {} on this terminal? [y/N] ",
                    a.id
                );
                let mut line = String::new();
                if std::io::stdin().read_line(&mut line).is_err()
                    || !line.trim().eq_ignore_ascii_case("y")
                {
                    return ExitCode::FAILURE;
                }
            }
            match manage::e2ee_stored_keys(&ctx, &a.id, store) {
                Ok(Some(k)) => {
                    println!("{}", k.mnemonic.as_str());
                    ExitCode::SUCCESS
                }
                Ok(None) => fail(format!(
                    "end-to-end encryption is not set up for account {}",
                    a.id
                )),
                Err(e) => fail(e),
            }
        }
        E2eeCommand::Forget(a) => match manage::e2ee_forget(&ctx, &a.id, store) {
            Ok(n) => {
                println!(
                    "Deleted {n} stored end-to-end encryption item(s) of account {}.",
                    a.id
                );
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },
    }
}
