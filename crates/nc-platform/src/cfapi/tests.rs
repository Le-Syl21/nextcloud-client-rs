// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Tests of the cfapi layer on a real NTFS sync root (they need the Cloud
//! Files minifilter, present on Windows 10 1709 and later, and write the
//! `SyncRootManager` key of a test provider under HKLM, removed at the
//! end). Reads that must hydrate run in a child process (`cmd /c type`),
//! because the connection blocks our own implicit hydration.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

use super::*;
use crate::windows::{attributes as attr, find_directory};

const PROVIDER: &str = "ncrs-cfapi-test";
const ACCOUNT: &str = "test@localhost";
const MTIME: i64 = 1_700_000_000;

/// Held by each [`TestRoot`]: the tests register and unregister roots of
/// the same provider, which failed on the Windows Server runner when done
/// concurrently (`CfRegisterSyncRoot`: "Element not found"), never on a
/// Windows 11 client.
static REGISTRATION: Mutex<()> = Mutex::new(());

/// A registered sync root in a temp directory, unregistered on drop.
struct TestRoot {
    _dir: tempfile::TempDir,
    root: String,
    _serial: std::sync::MutexGuard<'static, ()>,
}

impl TestRoot {
    fn new(alias: &str) -> TestRoot {
        // a failed test poisons the lock: the next one still runs
        let serial = REGISTRATION.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let root = canonical_path(&dir.path().to_string_lossy());
        let reg = SyncRootRegistration {
            provider_name: PROVIDER.to_owned(),
            provider_version: "1.0".to_owned(),
            folder_alias: alias.to_owned(),
            navigation_pane_clsid: "{00000000-0000-0000-0000-000000000000}".to_owned(),
            display_name: format!("ncrs test {alias}"),
            account_display_name: ACCOUNT.to_owned(),
            flags: SYNC_ROOT_FLAGS_FULL,
            icon_resource: None,
            shell_extension_clsids: None,
        };
        register_sync_root(&format!("{}\\", native(&root)), &reg).unwrap();
        TestRoot {
            _dir: dir,
            root,
            _serial: serial,
        }
    }

    fn path(&self, rel: &str) -> String {
        format!("{}/{rel}", self.root)
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = unregister_sync_root(&format!("{}\\", native(&self.root)), PROVIDER, ACCOUNT);
    }
}

/// The `WIN32_FIND_DATA` of one entry.
fn find(path: &str) -> crate::windows::FindData {
    let name = file_name_of(path);
    find_directory(parent_of(path))
        .unwrap()
        .into_iter()
        .find(|d| d.name.as_deref() == Ok(name))
        .unwrap()
}

/// The provider of the tests: serves file contents by path, in odd-sized
/// chunks, and lists two entries for any folder.
#[derive(Default)]
struct Provider {
    root: String,
    contents: HashMap<String, Vec<u8>>,
    chunk: usize,
    requested: Mutex<Vec<String>>,
    finalized: Mutex<Vec<(String, Vec<VirtualItemCreationStatus>)>>,
    listed: Mutex<Vec<String>>,
}

impl CfCallbacks for Provider {
    type Entry = ();

    fn request_hydration(&self, _request_id: &str, path: &str) -> Option<Receiver<HydrationEvent>> {
        self.requested.lock().unwrap().push(path.to_owned());
        let content = self.contents.get(path)?.clone();
        let chunk = self.chunk;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for part in content.chunks(chunk) {
                let _ = tx.send(HydrationEvent::Data(part.to_vec()));
            }
            let _ = tx.send(HydrationEvent::Finished);
        });
        Some(rx)
    }

    fn cancel_hydration(&self, _request_id: &str, _path: &str) {}

    fn finalize_hydration(&self, _request_id: &str) -> bool {
        true
    }

    fn root_paths(&self) -> (String, String) {
        (self.root.clone(), "/".to_owned())
    }

    fn list_remote_folder(&self, _remote: &str, server_path: &str) -> Vec<NewPlaceholder<()>> {
        self.listed.lock().unwrap().push(server_path.to_owned());
        if server_path != "lazy" {
            return Vec::new();
        }
        let entry = |name: &str, size, is_directory| NewPlaceholder {
            name: name.to_owned(),
            file_id: format!("{name}-id").into_bytes(),
            size,
            modtime: MTIME,
            is_directory,
            creation_status: VirtualItemCreationStatus::Unknown,
            data: (),
        };
        vec![entry("child.txt", 5, false), entry("sub", 0, true)]
    }

    fn finalize_new_placeholders(&self, entries: &[NewPlaceholder<()>], relative: &str) -> bool {
        self.finalized.lock().unwrap().push((
            relative.to_owned(),
            entries.iter().map(|e| e.creation_status).collect(),
        ));
        true
    }
}

/// `cmd /c type`: a read by another process, which hydrates.
fn read_from_child(path: &str) -> Option<Vec<u8>> {
    let out = std::process::Command::new("cmd")
        .args(["/c", "type", &native(path)])
        .output()
        .unwrap();
    (out.status.success() && !out.stdout.is_empty()).then_some(out.stdout)
}

#[test]
fn rust_only_block_aligner() {
    let mut a = BlockAligner::default();
    assert_eq!(a.push(&[1; 1000]), None);
    let (offset, block) = a.push(&[2; 4000]).unwrap();
    assert_eq!((offset, block.len()), (0, 4096));
    let (offset, block) = a.push(&[3; 8192]).unwrap();
    assert_eq!((offset, block.len()), (4096, 8192));
    assert_eq!(a.finish().map(|(o, b)| (o, b.len())), Some((12288, 904)));
    assert_eq!(a.finish(), None);
}

#[test]
fn rust_only_error_message_for_leading_hash() {
    assert_eq!(
        create_error_message_for_placeholder_update_and_create("C:\\a\\b.txt", "Couldn't convert"),
        "Couldn't convert"
    );
    assert_eq!(
        create_error_message_for_placeholder_update_and_create("C:\\a\\#b\\c", "Couldn't convert"),
        "Couldn't convert: Paths beginning with '#' character are not supported in VFS mode."
    );
}

#[test]
fn rust_only_windows_sid_and_sync_root_id() {
    let sid = retrieve_windows_sid().unwrap();
    assert!(sid.starts_with("S-1-5-"), "{sid}");
    assert_eq!(
        sync_root_id("P", &sid, "u@h:1", "2"),
        format!("P!{sid}!u@h:1!2")
    );
}

#[test]
fn rust_only_check_availability() {
    let dir = tempfile::tempdir().unwrap();
    check_availability(&dir.path().to_string_lossy()).unwrap();
    let err = check_availability("C:/").unwrap_err();
    assert!(err.contains("is a drive"), "{err}");
}

/// docs/vfs-plan.md D5: re-registering a registered root with
/// `CF_REGISTER_FLAG_UPDATE` under another provider name (the takeover of
/// an official folder) is accepted, and the root then belongs to the new
/// provider; registering it back restores the first one (the handback).
#[test]
fn rust_only_update_registration_to_another_provider() {
    let root = TestRoot::new("d5");
    let native_root = format!("{}\\", native(&root.root));
    assert_eq!(
        sync_root_provider(&native_root).unwrap(),
        (PROVIDER.to_owned(), "1.0".to_owned())
    );
    // a dehydrated placeholder, pinned like Explorer's "Always keep on this device"
    let a = root.path("a");
    create_placeholder_info(&a, MTIME, 10, b"00000001ocid").unwrap();
    set_pin_state(&a, PinState::AlwaysLocal, SetPinRecurseMode::NoRecurse).unwrap();
    let other = SyncRootRegistration {
        provider_name: format!("{PROVIDER}-other"),
        provider_version: "2.0".to_owned(),
        folder_alias: "d5".to_owned(),
        navigation_pane_clsid: "{00000000-0000-0000-0000-000000000000}".to_owned(),
        display_name: "ncrs test d5 other".to_owned(),
        account_display_name: ACCOUNT.to_owned(),
        flags: SYNC_ROOT_FLAGS_FULL,
        icon_resource: None,
        shell_extension_clsids: None,
    };
    register_sync_root(&native_root, &other).unwrap();
    assert_eq!(
        sync_root_provider(&native_root).unwrap(),
        (format!("{PROVIDER}-other"), "2.0".to_owned())
    );
    // the placeholder survives the switch: still dehydrated, same identity and pin
    assert!(is_sparse_file(&a));
    let info = find_placeholder_info(&a).unwrap();
    assert_eq!(info.file_identity, b"00000001ocid");
    assert_eq!(info.pin_state, PinState::AlwaysLocal);
    // the other provider's registry key goes with it
    let _ = delete_sync_root_registry_key(&native_root, &other.provider_name, ACCOUNT);
    // back to the first provider (TestRoot unregisters it on drop)
    let first = SyncRootRegistration {
        provider_name: PROVIDER.to_owned(),
        provider_version: "1.0".to_owned(),
        display_name: "ncrs test d5".to_owned(),
        ..other
    };
    register_sync_root(&native_root, &first).unwrap();
    assert_eq!(
        sync_root_provider(&native_root).unwrap(),
        (PROVIDER.to_owned(), "1.0".to_owned())
    );
}

#[test]
fn rust_only_registration_keys() {
    let root = TestRoot::new("reg");
    let sid = retrieve_windows_sid().unwrap();
    let id = sync_root_id(PROVIDER, &sid, ACCOUNT, "reg");
    let key = hklm()
        .open(format!(r"{SYNC_ROOT_MANAGER_REG_KEY}\{id}"))
        .unwrap();
    assert_eq!(key.get_u32("Flags").unwrap(), 34);
    assert_eq!(
        key.get_string("DisplayNameResource").unwrap(),
        "ncrs test reg"
    );
    assert!(key.get_string("IconResource").unwrap().ends_with(",0"));
    assert!(key.get_string("CustomStateHandler").is_err());
    let user = hklm()
        .open(format!(r"{SYNC_ROOT_MANAGER_REG_KEY}\{id}\UserSyncRoots"))
        .unwrap();
    assert_eq!(
        user.get_string(&sid).unwrap(),
        format!("{}\\", native(&root.root))
    );
    assert!(is_any_sync_root(PROVIDER, ACCOUNT));
    drop(root);
    assert!(
        hklm()
            .open(format!(r"{SYNC_ROOT_MANAGER_REG_KEY}\{id}"))
            .is_err()
    );
}

/// `registerShellExtension` / `unregisterShellExtensions`, and the sync
/// root values that name the classes.
#[test]
fn rust_only_shell_extension_registration() {
    let classes = ShellExtensionClasses {
        app_id: "{00000000-0000-4000-8000-00000000AA01}".to_owned(),
        app_id_name: "ncrs test shellext".to_owned(),
        classes: vec![
            (
                "thumb".to_owned(),
                "{00000000-0000-4000-8000-00000000AA02}".to_owned(),
            ),
            (
                "state".to_owned(),
                "{00000000-0000-4000-8000-00000000AA03}".to_owned(),
            ),
        ],
    };
    assert!(register_shell_extension(&classes, r"C:\x\nc_shellext.dll"));
    let hkcu = windows_registry::CURRENT_USER;
    let app = hkcu
        .open(format!(r"Software\Classes\AppID\{}", classes.app_id))
        .unwrap();
    assert_eq!(app.get_string("DllSurrogate").unwrap(), "");
    for (name, clsid) in &classes.classes {
        let class = hkcu
            .open(format!(r"Software\Classes\CLSID\{clsid}"))
            .unwrap();
        assert_eq!(class.get_string("AppID").unwrap(), classes.app_id);
        assert_eq!(&class.get_string("").unwrap(), name);
        let server = hkcu
            .open(format!(r"Software\Classes\CLSID\{clsid}\InprocServer32"))
            .unwrap();
        assert_eq!(server.get_string("").unwrap(), r"C:\x\nc_shellext.dll");
        assert_eq!(server.get_string("ThreadingModel").unwrap(), "Apartment");
    }
    unregister_shell_extensions(&classes);
    assert!(
        hkcu.open(format!(r"Software\Classes\AppID\{}", classes.app_id))
            .is_err()
    );
    assert!(
        hkcu.open(format!(r"Software\Classes\CLSID\{}", classes.classes[0].1))
            .is_err()
    );

    // a sync root registered with the classes names them; the values go
    // with `unregisterSyncRootShellExtensions`
    let root = TestRoot::new("shx");
    let sid = retrieve_windows_sid().unwrap();
    let id = sync_root_id(PROVIDER, &sid, ACCOUNT, "shx");
    let mut reg = SyncRootRegistration {
        provider_name: PROVIDER.to_owned(),
        provider_version: "1.0".to_owned(),
        folder_alias: "shx".to_owned(),
        navigation_pane_clsid: "{00000000-0000-0000-0000-000000000000}".to_owned(),
        display_name: "ncrs test shx".to_owned(),
        account_display_name: ACCOUNT.to_owned(),
        flags: SYNC_ROOT_FLAGS_FULL,
        icon_resource: None,
        shell_extension_clsids: None,
    };
    reg.shell_extension_clsids = Some((classes.classes[1].1.clone(), classes.classes[0].1.clone()));
    assert!(create_sync_root_registry_keys(
        &reg,
        &format!("{}\\", native(&root.root))
    ));
    let key = hklm()
        .open(format!(r"{SYNC_ROOT_MANAGER_REG_KEY}\{id}"))
        .unwrap();
    assert_eq!(
        key.get_string("CustomStateHandler").unwrap(),
        classes.classes[1].1
    );
    assert_eq!(
        key.get_string("ThumbnailProvider").unwrap(),
        classes.classes[0].1
    );
    unregister_sync_root_shell_extensions(PROVIDER, "shx", ACCOUNT);
    let key = hklm()
        .open(format!(r"{SYNC_ROOT_MANAGER_REG_KEY}\{id}"))
        .unwrap();
    assert!(key.get_string("CustomStateHandler").is_err());
    assert!(key.get_string("ThumbnailProvider").is_err());
}

#[test]
fn rust_only_placeholders_and_pin_states() {
    let root = TestRoot::new("ph");
    // Listing a sync root populated on demand needs a connected provider
    // (ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING otherwise).
    let provider = Arc::new(Provider {
        root: root.root.clone(),
        ..Provider::default()
    });
    let _connection = connect_sync_root(&format!("{}\\", native(&root.root)), provider).unwrap();

    // create: dehydrated, in sync, the remote mtime, inherited pin
    let a = root.path("a.txt");
    create_placeholder_info(&a, MTIME, 10, b"00000001ocid").unwrap();
    let fd = find(&a);
    assert_eq!(fd.size, 10);
    assert_eq!(fd.modtime, MTIME);
    assert!(
        fd.attributes & attr::SPARSE_FILE != 0,
        "{:#x}",
        fd.attributes
    );
    assert!(fd.attributes & attr::REPARSE_POINT != 0);
    assert_eq!(
        fd.reparse_tag & !attr::IO_REPARSE_TAG_CLOUD_MASK,
        attr::IO_REPARSE_TAG_CLOUD & !attr::IO_REPARSE_TAG_CLOUD_MASK
    );
    assert!(is_sparse_file(&a));
    let info = find_placeholder_info(&a).unwrap();
    assert!(info.in_sync);
    // `CF_PIN_STATE_INHERIT` is set, Windows reads it back as unspecified.
    assert_eq!(info.pin_state, PinState::Unspecified);
    assert_eq!(info.file_identity, b"00000001ocid");
    assert!(create_placeholder_info(&root.path("bad"), 0, 1, b"x").is_err());

    // pin round trips, and the attributes Explorer sets
    set_pin_state(&a, PinState::AlwaysLocal, SetPinRecurseMode::NoRecurse).unwrap();
    assert_eq!(
        find_placeholder_info(&a).unwrap().pin_state,
        PinState::AlwaysLocal
    );
    assert!(find(&a).attributes & attr::PINNED != 0);
    set_pin_state(&a, PinState::OnlineOnly, SetPinRecurseMode::NoRecurse).unwrap();
    assert_eq!(
        find_placeholder_info(&a).unwrap().pin_state,
        PinState::OnlineOnly
    );
    assert!(find(&a).attributes & attr::UNPINNED != 0);
    set_pin_state(&a, PinState::Unspecified, SetPinRecurseMode::NoRecurse).unwrap();
    assert_eq!(
        find_placeholder_info(&a).unwrap().pin_state,
        PinState::Unspecified
    );

    // convert a plain file: the identity is the UTF-16 file id
    let b = root.path("b.txt");
    std::fs::write(&b, b"hello").unwrap();
    assert!(find_placeholder_info(&b).is_none());
    assert!(is_placeholder_in_sync(&b));
    let item = PlaceholderItem {
        modtime: MTIME,
        size: 5,
        file_id: b"00000002ocid",
        is_directory: false,
        is_virtual_directory: false,
        is_encrypted: false,
    };
    convert_to_placeholder(&b, &item, "").unwrap();
    let info = find_placeholder_info(&b).unwrap();
    assert!(info.in_sync);
    assert_eq!(info.pin_state, PinState::Unspecified);
    assert_eq!(info.file_identity, utf16_identity(b"00000002ocid"));
    assert!(!is_sparse_file(&b));

    // update keeps the pin state
    set_pin_state(&b, PinState::AlwaysLocal, SetPinRecurseMode::NoRecurse).unwrap();
    let updated = PlaceholderItem {
        modtime: MTIME + 100,
        ..item
    };
    update_placeholder_info(&b, &updated, "").unwrap();
    assert_eq!(find(&b).modtime, MTIME + 100);
    let info = find_placeholder_info(&b).unwrap();
    assert_eq!(info.pin_state, PinState::AlwaysLocal);
    assert!(info.in_sync);
    update_placeholder_mark_in_sync(&b, &updated, "").unwrap();
    assert!(update_placeholder_info(&root.path("missing"), &updated, "").is_err());

    // dehydrate a placeholder: sparse, unpinned, same size
    dehydrate_placeholder(&b, MTIME + 100, 5, b"00000002ocid").unwrap();
    assert!(is_sparse_file(&b));
    assert_eq!(find(&b).size, 5);
    assert_eq!(
        find_placeholder_info(&b).unwrap().pin_state,
        PinState::OnlineOnly
    );

    // dehydrate a plain file: converted and dehydrated
    let c = root.path("c.txt");
    std::fs::write(&c, b"plain").unwrap();
    dehydrate_placeholder(&c, MTIME, 5, b"00000003ocid").unwrap();
    assert!(is_sparse_file(&c));
    assert!(find_placeholder_info(&c).unwrap().in_sync);

    // a directory converted fully populated, unpinned: its new children
    // start unpinned
    let d = root.path("d");
    std::fs::create_dir(&d).unwrap();
    let dir_item = PlaceholderItem {
        size: 0,
        file_id: b"00000004ocid",
        is_directory: true,
        ..item
    };
    convert_to_placeholder(&d, &dir_item, "").unwrap();
    set_pin_state(&d, PinState::OnlineOnly, SetPinRecurseMode::NoRecurse).unwrap();
    create_placeholder_info(&root.path("d/x.txt"), MTIME, 3, b"00000005ocid").unwrap();
    assert_eq!(
        find_placeholder_info(&root.path("d/x.txt"))
            .unwrap()
            .pin_state,
        PinState::OnlineOnly
    );

    // a batch, the entry with an invalid mtime skipped
    let batch = |name: &str, modtime| PlaceholdersInfo {
        relative_path: name.to_owned(),
        file_id: format!("{name}-id").into_bytes(),
        modtime,
        size: 7,
    };
    create_placeholders_info(
        &d,
        &[batch("p1", MTIME), batch("p2", 0), batch("p3", MTIME)],
    )
    .unwrap();
    assert!(is_sparse_file(&root.path("d/p1")));
    assert!(attributes_of(&root.path("d/p2")).is_none());
    assert_eq!(
        find_placeholder_info(&root.path("d/p3")).unwrap().pin_state,
        PinState::OnlineOnly
    );

    // recursive pin
    set_pin_state(&d, PinState::AlwaysLocal, SetPinRecurseMode::Recurse).unwrap();
    assert_eq!(
        find_placeholder_info(&root.path("d/p1")).unwrap().pin_state,
        PinState::AlwaysLocal
    );
}

#[test]
fn rust_only_fetch_data_and_fetch_placeholders() {
    let root = TestRoot::new("fetch");
    // Not a multiple of 4096, sent in 1000-byte chunks: the aligner sends
    // 8192 then 1808 bytes, or Windows refuses the transfer.
    let content: Vec<u8> = (0..10_000u32).map(|i| b'a' + (i % 26) as u8).collect();
    let file = root.path("big.txt");
    create_placeholder_info(&file, MTIME, content.len() as i64, b"00000010ocid").unwrap();
    let mut contents = HashMap::new();
    contents.insert(file.clone(), content.clone());
    let provider = Arc::new(Provider {
        root: root.root.clone(),
        contents,
        chunk: 1000,
        ..Provider::default()
    });
    let connection =
        connect_sync_root(&format!("{}\\", native(&root.root)), provider.clone()).unwrap();

    // our own listing works (the engine's discovery), and our own read is
    // refused without waiting for us
    let own = find_directory(&root.root).unwrap();
    assert!(own.iter().any(|d| d.name.as_deref() == Ok("big.txt")));
    assert!(std::fs::read(&file).is_err());

    // another process hydrates through the callback
    assert_eq!(read_from_child(&file).unwrap(), content);
    assert!(provider.requested.lock().unwrap().contains(&file));
    assert!(!is_sparse_file(&file));

    // folders on demand: a directory populated on demand lists through
    // FETCH_PLACEHOLDERS
    let lazy = root.path("lazy");
    std::fs::create_dir(&lazy).unwrap();
    let item = PlaceholderItem {
        modtime: MTIME,
        size: 0,
        file_id: b"00000011ocid",
        is_directory: true,
        is_virtual_directory: true,
        is_encrypted: false,
    };
    convert_to_placeholder(&lazy, &item, "").unwrap();
    let out = std::process::Command::new("cmd")
        .args(["/c", "dir", "/b", &native(&lazy)])
        .output()
        .unwrap();
    let listing = String::from_utf8_lossy(&out.stdout);
    assert!(listing.contains("child.txt"), "{listing}");
    assert!(listing.contains("sub"), "{listing}");
    // The root is populated on demand too: listing or opening in it asks
    // for its placeholders first.
    assert!(provider.listed.lock().unwrap().contains(&"lazy".to_owned()));
    assert!(provider.finalized.lock().unwrap().contains(&(
        "lazy".to_owned(),
        vec![VirtualItemCreationStatus::Success; 2]
    )));
    let child = root.path("lazy/child.txt");
    assert!(is_sparse_file(&child));
    assert_eq!(find(&child).size, 5);
    assert!(find_placeholder_info(&child).unwrap().in_sync);

    connection.disconnect().unwrap();
    // without a provider, another process cannot read a dehydrated file
    assert!(read_from_child(&child).is_none());
}
