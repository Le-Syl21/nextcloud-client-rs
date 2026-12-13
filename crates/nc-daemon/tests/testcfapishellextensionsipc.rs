// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later
#![cfg(unix)] // the server's endpoint is a fixed per-user pipe on Windows

//! testcfapishellextensionsipc.cpp (v35.0.5): the shell extensions'
//! requests ([`nc_shellext::protocol`], as the DLL sends them) through the
//! server's socket, the event queue and [`nc_daemon::shellext`], against
//! the FakeFolder server.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nc_daemon::control::Request;
use nc_daemon::event::Event;
use nc_daemon::folder::Definition;
use nc_daemon::folder_man::{FolderMan, FolderManSettings, NullSettingsStore};
use nc_daemon::shellext;
use nc_shellext::protocol;
use nc_testutils::server::file_path_from_url;
use nc_testutils::{FakeFolder, FakeReply, FileInfo, FileModifier};

/// A 1×1 PNG.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
    0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// The DLL's side: one exchange on a blocking thread.
async fn ask(endpoint: &Path, request: Vec<u8>) -> Vec<u8> {
    let endpoint = endpoint.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut stream = std::os::unix::net::UnixStream::connect(endpoint).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        protocol::exchange(&mut stream, &request).unwrap()
    })
    .await
    .unwrap()
}

#[test]
fn test_request_thumbnails_and_custom_states() {
    let mut fake_folder = FakeFolder::new(FileInfo::A12_B12_C12_S12());
    let images = ["A/imageJpg.jpg", "A/imagePng.png", "A/imagePng.bmp"];
    for image in images {
        fake_folder.remote_modifier().insert(image, 256, b'I');
    }
    assert!(fake_folder.sync_once());
    let image_ids: Vec<String> = images
        .iter()
        .map(|i| {
            fake_folder
                .current_remote_state()
                .find(*i)
                .unwrap()
                .file_id
                .clone()
        })
        .collect();
    let propfinds = Arc::new(Mutex::new(Vec::<String>::new()));
    let p = propfinds.clone();
    fake_folder.set_server_override(move |request, _| {
        let path = file_path_from_url(request.uri()).unwrap_or_default();
        if request.method().as_str() == "PROPFIND" {
            p.lock().unwrap().push(path);
            return None;
        }
        if request.uri().path().ends_with("/index.php/core/preview") {
            let query = request.uri().query().unwrap_or_default().to_owned();
            assert!(query.contains("&x=256&y=256&a=true"), "{query}");
            let known = image_ids
                .iter()
                .any(|id| query.contains(&format!("fileId={id}&")));
            let reply = if known {
                http::Response::builder()
                    .status(200)
                    .header("Content-Type", "image/png")
                    .body(PNG.to_vec().into())
                    .unwrap()
            } else {
                http::Response::builder()
                    .status(404)
                    .body(Vec::new().into())
                    .unwrap()
            };
            return Some(FakeReply::Response(reply));
        }
        None
    });
    let local = fake_folder.local_path();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    tokio::task::LocalSet::new().block_on(&rt, async move {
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
        // "just add records from fake folder's journal to real one's"
        let mut records = Vec::new();
        fake_folder
            .sync_journal()
            .get_files_below_path(b"", |r| records.push(r.clone()))
            .unwrap();
        let journal = fm.folder("0").unwrap().journal().clone();
        for record in &records {
            journal.set_file_record(record).unwrap();
        }
        let fm = Rc::new(RefCell::new(fm));
        // the server's interval, short (`setIsSharedInvalidationInterval`)
        let interval = Rc::new(RefCell::new(i64::MAX));
        {
            let fm = fm.clone();
            let interval = interval.clone();
            tokio::task::spawn_local(async move {
                while let Some(event) = rx.recv().await {
                    match event {
                        Event::Control(Request::ShellCustomStates { path }, reply) => {
                            shellext::custom_states(&fm.borrow(), &path, reply, *interval.borrow())
                        }
                        Event::Control(
                            Request::ShellThumbnail {
                                path,
                                width,
                                height,
                            },
                            reply,
                        ) => shellext::thumbnail(&fm.borrow(), &path, width, height, reply),
                        _ => {}
                    }
                }
            });
        }
        let dir = tempfile::tempdir().unwrap();
        let endpoint = shellext::endpoint(&dir.path().join("control.sock"));
        shellext::serve(&endpoint, tx.clone()).unwrap();

        // #1 every image's thumbnail
        for image in images {
            let reply = ask(
                &endpoint,
                protocol::thumbnail_request(&format!("{local}{image}"), 256, 256),
            )
            .await;
            assert_eq!(protocol::parse_thumbnail(&reply), PNG, "{image}");
        }
        // #2 a file without a record
        let reply = ask(
            &endpoint,
            protocol::thumbnail_request(&format!("{local}A/photos/wrong.jpg"), 256, 256),
        )
        .await;
        assert!(protocol::parse_thumbnail(&reply).is_empty());
        // #3 no size
        let reply = ask(
            &endpoint,
            protocol::thumbnail_request(&format!("{local}{}", images[0]), 0, 0),
        )
        .await;
        assert!(protocol::parse_thumbnail(&reply).is_empty());
        let mut raw =
            serde_json::from_slice::<serde_json::Value>(&protocol::thumbnail_request("x", 1, 1))
                .unwrap();
        raw["thumbnailProviderRequest"]["fileSize"] = serde_json::json!({});
        assert!(
            protocol::parse_thumbnail(&ask(&endpoint, serde_json::to_vec(&raw).unwrap()).await)
                .is_empty()
        );

        // custom states: (file, locked, shared), the share state fresh
        let files = [
            ("A/a1", true, true),
            ("A/a2", true, false),
            ("B/b1", false, true),
            ("B/b2", false, false),
        ];
        let now = nc_sync::item::current_msecs_since_epoch();
        {
            let fm = fm.borrow();
            let journal = fm.folder("0").unwrap().journal().clone();
            for (file, locked, shared) in files {
                let mut record = journal.get_file_record(file.as_bytes()).unwrap().unwrap();
                record.is_shared = shared;
                record.lockstate.locked = locked;
                if locked {
                    record.lockstate.lock_owner_id = "admin@example.cloud.com".to_owned();
                    record.lockstate.lock_owner_display_name = "Admin".to_owned();
                    record.lockstate.lock_time = now / 1000;
                    record.lockstate.lock_timeout = 60 * 60;
                }
                record.last_share_state_fetched_timestamp = now;
                journal.set_file_record(&record).unwrap();
            }
        }
        *interval.borrow_mut() = shellext::IS_SHARED_INVALIDATION_INTERVAL_MS;
        propfinds.lock().unwrap().clear();
        for (file, locked, shared) in files {
            let states = protocol::parse_custom_states(
                &ask(
                    &endpoint,
                    protocol::custom_states_request(&format!("{local}{file}")),
                )
                .await,
            );
            assert_eq!(states.contains(&protocol::STATE_LOCKED), locked, "{file}");
            assert_eq!(states.contains(&protocol::STATE_SHARED), shared, "{file}");
        }
        assert!(propfinds.lock().unwrap().is_empty());
        // #2 a file without a record; a native path works the same
        let wrong = ask(
            &endpoint,
            protocol::custom_states_request(&format!("{local}A/files/wrong.jpg")),
        )
        .await;
        assert!(protocol::parse_custom_states(&wrong).is_empty());
        let native = format!("{local}A/a1").replace('/', "\\");
        assert!(protocol::parse_request(&protocol::custom_states_request(&native)).is_some());
        assert!(propfinds.lock().unwrap().is_empty());

        // #4 the share states get old: a listing of each directory
        // refreshes them from the server (S/ is shared there, A/ and B/ not)
        *interval.borrow_mut() = 1;
        tokio::time::sleep(Duration::from_millis(10)).await;
        let s1 = protocol::parse_custom_states(
            &ask(
                &endpoint,
                protocol::custom_states_request(&format!("{local}S/s1")),
            )
            .await,
        );
        assert_eq!(s1, [protocol::STATE_SHARED], "S/s1 is shared on the server");
        let b1 = protocol::parse_custom_states(
            &ask(
                &endpoint,
                protocol::custom_states_request(&format!("{local}B/b1")),
            )
            .await,
        );
        assert!(b1.is_empty(), "B/b1 is no longer shared: {b1:?}");
        let a1 = protocol::parse_custom_states(
            &ask(
                &endpoint,
                protocol::custom_states_request(&format!("{local}A/a1")),
            )
            .await,
        );
        assert_eq!(
            a1,
            [protocol::STATE_LOCKED],
            "the lock stays, the share goes"
        );
        let listed = propfinds.lock().unwrap().clone();
        assert_eq!(listed, ["S", "B", "A"], "one listing per directory");
        let fm = fm.borrow();
        let record = fm
            .folder("0")
            .unwrap()
            .journal()
            .get_file_record(b"S/s2")
            .unwrap()
            .unwrap();
        assert!(record.is_shared && !record.shared_by_me);
        assert!(record.last_share_state_fetched_timestamp >= now);
    });
}
