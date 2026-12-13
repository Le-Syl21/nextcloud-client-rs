// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later
#![cfg(all(unix, not(target_os = "macos")))]

//! rust_only: the socket API (`socketapi.cpp`) as the Nautilus extension
//! (`syncstate.py`) drives it: the registered paths, `VERSION`,
//! `GET_STRINGS`, the file statuses and their pushes, the menu, the
//! actions that go to the window, against the FakeFolder server.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use nc_daemon::control::Request;
use nc_daemon::event::Event;
use nc_daemon::folder::Definition;
use nc_daemon::folder_man::{FolderMan, FolderManSettings, NullSettingsStore};
use nc_daemon::socket_api::{self, RECORD_SEPARATOR};
use nc_daemon::ui_event::{CompletedItem, UiEvent};
use nc_testutils::{FakeFolder, FileInfo, FileModifier};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct Client {
    lines: tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    write: tokio::net::unix::OwnedWriteHalf,
}

impl Client {
    async fn send(&mut self, line: &str) {
        self.write
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn next(&mut self) -> String {
        tokio::time::timeout(Duration::from_secs(10), self.lines.next_line())
            .await
            .expect("a line within 10 s")
            .unwrap()
            .expect("the connection is open")
    }

    /// The lines up to `end`, included.
    async fn until(&mut self, end: &str) -> Vec<String> {
        let mut out = Vec::new();
        loop {
            let l = self.next().await;
            let done = l == end;
            out.push(l);
            if done {
                return out;
            }
        }
    }
}

struct Server {
    ui: tokio::sync::broadcast::Sender<UiEvent>,
    window: tokio::sync::broadcast::Receiver<UiEvent>,
    path: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

/// The engine of folder "0" on `fake_folder` (its records copied into a
/// journal of its own) and the socket API's server, in the `LocalSet`.
fn server(fake_folder: &FakeFolder, local: &str) -> Server {
    let local = local.to_owned();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut fm = FolderMan::new(
        &tx,
        FolderManSettings::default(),
        Box::new(NullSettingsStore),
        nc_daemon::folder_man::no_watcher(),
    );
    fm.add_fake_connected_account("0", fake_folder.account().clone());
    fm.add_folder_from_settings(
        "0",
        Definition {
            alias: "0".to_owned(),
            local_path: local.clone(),
            journal_path: ".sync_fm.db".to_owned(),
            target_path: "/".to_owned(),
            ..Definition::default()
        },
        true,
    )
    .unwrap();
    let mut records = Vec::new();
    fake_folder
        .sync_journal()
        .get_files_below_path(b"", |r| records.push(r.clone()))
        .unwrap();
    let journal = fm.folder("0").unwrap().journal().clone();
    for record in &records {
        journal.set_file_record(record).unwrap();
    }
    let ui = fm.ui_sender();
    let window = fm.subscribe();
    let fm = Rc::new(RefCell::new(fm));
    {
        let fm = fm.clone();
        tokio::task::spawn_local(async move {
            while let Some(event) = rx.recv().await {
                if let Event::Control(Request::SocketApi { name, argument }, reply) = event {
                    socket_api::handle(&mut fm.borrow_mut(), &name, &argument, reply);
                }
            }
        });
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nc-client").join("socket");
    socket_api::serve(&path, tx.clone(), ui.clone()).unwrap();
    Server {
        ui,
        window,
        path,
        _dir: dir,
    }
}

#[test]
fn rust_only_socket_api_for_the_file_manager_extensions() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    fake_folder.local_modifier().insert("A/new-local", 8, b'N');
    let local = fake_folder.local_path();
    let root = local.trim_end_matches('/').to_owned();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    tokio::task::LocalSet::new().block_on(&rt, async move {
        let Server {
            ui,
            mut window,
            path,
            _dir,
        } = server(&fake_folder, &local);
        let (read, write) = tokio::net::UnixStream::connect(&path)
            .await
            .unwrap()
            .into_split();
        let mut c = Client {
            lines: BufReader::new(read).lines(),
            write,
        };

        // slotNewConnection: the folders that can sync
        assert_eq!(c.next().await, format!("REGISTER_PATH:{root}"));
        // what syncstate.py sends first
        c.send("VERSION:").await;
        assert_eq!(
            c.next().await,
            format!("VERSION:{}:1.1", env!("CARGO_PKG_VERSION"))
        );
        c.send("GET_STRINGS:").await;
        let strings = c.until("GET_STRINGS:END").await;
        assert_eq!(strings[0], "GET_STRINGS:BEGIN");
        assert!(strings.contains(&"STRING:CONTEXT_MENU_TITLE:nc-client".to_owned()));
        assert!(strings.contains(&"STRING:SHARE_MENU_TITLE:Share Options".to_owned()));
        assert_eq!(strings.len(), 9);

        // statuses
        c.send(&format!("RETRIEVE_FILE_STATUS:{local}A/a1")).await;
        assert_eq!(c.next().await, format!("STATUS:OK:{local}A/a1"));
        c.send(&format!("RETRIEVE_FOLDER_STATUS:{local}S")).await;
        assert_eq!(c.next().await, format!("STATUS:OK+SWM:{local}S"));
        // syncstate.py asks for the directories with a trailing slash
        c.send(&format!("RETRIEVE_FOLDER_STATUS:{local}S/")).await;
        assert_eq!(c.next().await, format!("STATUS:OK+SWM:{local}S/"));
        c.send(&format!("RETRIEVE_FILE_STATUS:{local}A/new-local"))
            .await;
        let new = c.next().await;
        // not in the journal and not syncing: the tracker has no status
        assert_eq!(new, format!("STATUS:NOP:{local}A/new-local"));
        c.send("RETRIEVE_FILE_STATUS:/elsewhere/file").await;
        assert_eq!(c.next().await, "STATUS:NOP:/elsewhere/file");

        // the menu of a synced file
        c.send(&format!("GET_MENU_ITEMS:{local}A/a1")).await;
        let menu = c.until("GET_MENU_ITEMS:END").await;
        assert_eq!(menu[0], "GET_MENU_ITEMS:BEGIN");
        assert!(
            menu.contains(&"MENU_ITEM:ACTIVITY::Activity".to_owned()),
            "{menu:?}"
        );
        assert!(menu.contains(&"MENU_ITEM:OPEN_PRIVATE_LINK::Open in Browser".to_owned()));
        // files of two folders: nothing
        c.send(&format!(
            "GET_MENU_ITEMS:{local}A/a1{RECORD_SEPARATOR}/elsewhere/x"
        ))
        .await;
        assert_eq!(
            c.until("GET_MENU_ITEMS:END").await,
            ["GET_MENU_ITEMS:BEGIN", "GET_MENU_ITEMS:END"]
        );

        // an action for the window, with the internal link
        c.send(&format!("COPY_PRIVATE_LINK:{local}A/a1")).await;
        let action = loop {
            match window.recv().await.unwrap() {
                UiEvent::ShellAction { action, path, link } => break (action, path, link),
                _ => continue,
            }
        };
        assert_eq!(action.0, "copy-private-link");
        assert_eq!(action.1, format!("{local}A/a1"));
        let id = fake_folder
            .current_remote_state()
            .find("A/a1")
            .unwrap()
            .file_id
            .clone();
        let numeric = id
            .trim_start_matches('0')
            .split("oc")
            .next()
            .unwrap()
            .to_owned();
        assert!(
            action
                .2
                .as_deref()
                .unwrap()
                .ends_with(&format!("/index.php/f/{numeric}")),
            "{:?}",
            action.2
        );

        // a completed item is pushed to the connections watching its
        // directory (A/ is, since its status was asked)
        let item = |file: &str| CompletedItem {
            file: file.to_owned(),
            rename_target: String::new(),
            instruction: String::new(),
            direction: String::new(),
            status: String::new(),
            error_string: String::new(),
            size: 0,
            category: String::new(),
        };
        ui.send(UiEvent::ItemCompleted {
            folder: "0".into(),
            item: item("C/c1"),
        })
        .unwrap();
        ui.send(UiEvent::ItemCompleted {
            folder: "0".into(),
            item: item("A/a2"),
        })
        .unwrap();
        assert_eq!(
            c.next().await,
            format!("STATUS:OK:{local}A/a2"),
            "C/ is not watched"
        );

        // an unknown command
        c.send("LOCK_FILE:x").await;
        assert!(c.next().await.starts_with("ERROR:"));
        // a removed folder is unregistered
        ui.send(UiEvent::FolderRemoved { folder: "0".into() })
            .unwrap();
        assert_eq!(c.next().await, format!("UNREGISTER_PATH:{root}"));
    });
}

/// The extension itself (contrib/linux/file-manager/syncstate.py, upstream's
/// Nautilus extension) with a stand-in for Nautilus and GObject
/// (tests/data/fake_nautilus.py): emblems, menu, and its "Share Options".
#[test]
fn rust_only_nautilus_extension_against_the_socket_api() {
    if std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipped: no python3");
        return;
    }
    let fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    let local = fake_folder.local_path();
    let root = local.trim_end_matches('/').to_owned();
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = manifest.join("../../contrib/linux/file-manager/syncstate.py");
    let harness = manifest.join("tests/data/fake_nautilus.py");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    tokio::task::LocalSet::new().block_on(&rt, async move {
        let Server {
            mut window,
            path,
            _dir,
            ..
        } = server(&fake_folder, &local);
        let output = tokio::time::timeout(
            Duration::from_secs(30),
            tokio::process::Command::new("python3")
                .arg("-I")
                .arg(&harness)
                .arg(&script)
                .arg(format!("{local}A/a1"))
                .arg(format!("{local}S"))
                .env("XDG_RUNTIME_DIR", path.parent().unwrap().parent().unwrap())
                .output(),
        )
        .await
        .expect("the extension within 30 s")
        .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let out: serde_json::Value = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
        assert_eq!(out["registered"], serde_json::json!([root]));
        assert_eq!(out["version"], "1.1");
        assert_eq!(out["file_emblems"], serde_json::json!(["nc-client_ok"]));
        assert_eq!(
            out["directory_emblems"],
            serde_json::json!(["nc-client_a_shared", "nc-client_ok"])
        );
        assert_eq!(out["menu_title"], "nc-client");
        assert_eq!(
            out["menu"],
            serde_json::json!([
                ["ACTIVITY", "Activity", true],
                ["OPEN_PRIVATE_LINK", "Open in Browser", true],
                ["SHARE", "Share Options", true],
                ["COPY_PRIVATE_LINK", "Copy Internal Link", true]
            ])
        );
        let action = loop {
            if let UiEvent::ShellAction { action, path, .. } = window.recv().await.unwrap() {
                break (action, path);
            }
        };
        assert_eq!(action, ("share".to_owned(), format!("{local}A/a1")));
    });
}
