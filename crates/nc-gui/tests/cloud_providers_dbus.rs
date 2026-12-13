// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! rust_only: the libcloudproviders export on a private session bus, read
//! the way libcloudproviders' collector and GNOME Files read it: the
//! object manager's objects and properties, the menu (`org.gtk.Menus`),
//! the actions (`org.gtk.Actions`) and their activation, and the change
//! signals. Skipped without `dbus-daemon`.

#![cfg(all(unix, not(target_vendor = "apple")))]

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use nc_gui::cloud_providers::dbus::Exporter;
use nc_gui::cloud_providers::{AccountView, BUS_NAME, OBJECT_PATH, status};
use nc_gui::tray::Action;
use zbus::blocking::{MessageIterator, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

/// A private `dbus-daemon`, killed (by its PID) when dropped.
struct Bus(Child, String);

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn private_bus() -> Option<Bus> {
    let mut child = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let mut line = String::new();
    BufReader::new(child.stdout.take()?)
        .read_line(&mut line)
        .ok()?;
    Some(Bus(child, line.trim().to_owned()))
}

fn view(paused: bool, recent: Vec<(String, String)>) -> AccountView {
    AccountView {
        alias: "1".to_owned(),
        object: "Folder0".to_owned(),
        name: "Nextcloud".to_owned(),
        path: "/home/u/Nextcloud".to_owned(),
        status: status::IDLE,
        status_details: "Connected - Success".to_owned(),
        paused,
        url: "https://cloud.example.com".to_owned(),
        account: "0".to_owned(),
        recent,
    }
}

type Managed = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;
type Items = Vec<HashMap<String, OwnedValue>>;
type Menus = Vec<(u32, u32, Items)>;
type MenuChanges = Vec<(u32, u32, u32, u32, Items)>;
type Described = HashMap<String, (bool, zbus::zvariant::Signature, Vec<OwnedValue>)>;

fn string(v: &OwnedValue) -> String {
    <&str>::try_from(v).unwrap().to_owned()
}

#[test]
fn rust_only_cloud_providers_export() {
    let Some(bus) = private_bus() else {
        eprintln!("no dbus-daemon: skipped");
        return;
    };
    rust_i18n::set_locale("en");
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let builder = zbus::blocking::connection::Builder::address(bus.1.as_str()).unwrap();
    let mut export = Exporter::with_connection(builder, move |a| {
        tx.lock().unwrap().send(a).unwrap();
    })
    .unwrap();
    export.update(&[view(false, Vec::new())]);

    let client = zbus::blocking::connection::Builder::address(bus.1.as_str())
        .unwrap()
        .build()
        .unwrap();
    let proxy = |path: &str, iface: &str| {
        Proxy::new(&client, BUS_NAME, path.to_owned(), iface.to_owned()).unwrap()
    };

    // The collector: the object manager at the key file's object path.
    let om = proxy(OBJECT_PATH, "org.freedesktop.DBus.ObjectManager");
    let managed: Managed = om.call("GetManagedObjects", &()).unwrap();
    let provider = &managed[&OwnedObjectPath::try_from(format!("{OBJECT_PATH}/Provider")).unwrap()];
    assert_eq!(
        string(&provider["org.freedesktop.CloudProviders.Provider"]["Name"]),
        "nc-client"
    );
    let account_path = format!("{OBJECT_PATH}/Folder0");
    let account = &managed[&OwnedObjectPath::try_from(account_path.clone()).unwrap()];
    let props = &account["org.freedesktop.CloudProviders.Account"];
    assert_eq!(string(&props["Name"]), "Nextcloud");
    assert_eq!(string(&props["Path"]), "/home/u/Nextcloud");
    assert_eq!(string(&props["Icon"]), "io.github.le_syl21.nc_client");
    assert_eq!(i32::try_from(&props["Status"]).unwrap(), status::IDLE);
    assert_eq!(string(&props["StatusDetails"]), "Connected - Success");
    assert!(account.contains_key("org.gtk.Menus"));
    assert!(account.contains_key("org.gtk.Actions"));

    // The menu, as GDBusMenuModel reads it.
    let menus = proxy(&account_path, "org.gtk.Menus");
    let start: Menus = menus.call("Start", &(vec![0u32],)).unwrap();
    assert_eq!(start.len(), 7);
    let root = &start.iter().find(|(g, m, _)| (*g, *m) == (0, 0)).unwrap().2;
    assert_eq!(root.len(), 5);
    assert_eq!(
        <(u32, u32)>::try_from(root[0][":section"].clone()).unwrap(),
        (0, 1)
    );
    let first = &start.iter().find(|(_, m, _)| *m == 1).unwrap().2[0];
    assert_eq!(string(&first["label"]), "Open nc-client Desktop");
    assert_eq!(string(&first["action"]), "cloudprovider.openmaindialog");
    let recent = &start.iter().find(|(_, m, _)| *m == 3).unwrap().2[0];
    assert_eq!(string(&recent["label"]), "Recently changed");
    assert_eq!(
        <(u32, u32)>::try_from(recent[":submenu"].clone()).unwrap(),
        (0, 4)
    );
    let none: Menus = menus.call("Start", &(vec![1u32],)).unwrap();
    assert!(none.is_empty());

    // The actions, as GDBusActionGroup reads and activates them.
    let actions = proxy(&account_path, "org.gtk.Actions");
    let all: Described = actions.call("DescribeAll", &()).unwrap();
    assert_eq!(all.len(), 10);
    assert_eq!(all["showfile"].1.to_string(), "s");
    assert_eq!(all["quit"].1.to_string(), "");
    assert!(!bool::try_from(&all["pause"].2[0]).unwrap());
    let none: HashMap<String, OwnedValue> = HashMap::new();
    let no_param: Vec<Value> = Vec::new();
    let _: () = actions
        .call("Activate", &("pause", &no_param, &none))
        .unwrap();
    let _: () = actions
        .call(
            "Activate",
            &(
                "showfile",
                vec![Value::from("/home/u/Nextcloud/a.txt")],
                &none,
            ),
        )
        .unwrap();
    let _: () = actions
        .call("Activate", &("openwebsite", &no_param, &none))
        .unwrap();
    let got: Vec<Action> = (0..3)
        .map(|_| rx.recv_timeout(Duration::from_secs(5)).unwrap())
        .collect();
    assert_eq!(
        got,
        vec![
            Action::SetFolderPaused("1".to_owned(), true),
            Action::ShowFile("/home/u/Nextcloud/a.txt".to_owned()),
            Action::OpenLink("https://cloud.example.com".to_owned()),
        ]
    );

    // Changes: the properties, the paused state, the recent files menu.
    let signals = MessageIterator::for_match_rule(
        zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(BUS_NAME)
            .unwrap()
            .build(),
        &client,
        None,
    )
    .unwrap();
    let mut changed = view(
        true,
        vec![(
            "a.txt (Downloaded, 10:05)".to_owned(),
            "/home/u/Nextcloud/a.txt".to_owned(),
        )],
    );
    changed.status = status::ERROR;
    changed.status_details = "Connected - Sync paused".to_owned();
    export.update(&[changed]);
    let mut seen = Vec::new();
    for m in signals.take(4) {
        let m = m.unwrap();
        let h = m.header();
        seen.push(format!(
            "{}.{}",
            h.interface().unwrap(),
            h.member().unwrap()
        ));
        if h.interface().unwrap().as_str() == "org.gtk.Menus" {
            let (changes,): (MenuChanges,) = m.body().deserialize().unwrap();
            assert_eq!(changes[0].4.len(), 1);
            assert_eq!((changes[0].1, changes[0].2, changes[0].3), (4, 0, 1));
            assert_eq!(
                string(&changes[0].4[0]["target"]),
                "/home/u/Nextcloud/a.txt"
            );
        }
    }
    seen.sort();
    assert_eq!(
        seen,
        vec![
            // Status and StatusDetails
            "org.freedesktop.DBus.Properties.PropertiesChanged",
            "org.freedesktop.DBus.Properties.PropertiesChanged",
            "org.gtk.Actions.Changed",
            "org.gtk.Menus.Changed",
        ]
    );
    let props = proxy(&account_path, "org.freedesktop.CloudProviders.Account");
    assert_eq!(props.get_property::<i32>("Status").unwrap(), status::ERROR);
    let all: Described = actions.call("DescribeAll", &()).unwrap();
    assert!(bool::try_from(&all["pause"].2[0]).unwrap());

    // The folder goes: its object goes with it.
    export.update(&[]);
    let managed: Managed = om.call("GetManagedObjects", &()).unwrap();
    assert_eq!(managed.len(), 1, "{:?}", managed.keys().collect::<Vec<_>>());
}

/// rust_only, for a manual check with libcloudproviders itself (see
/// docs/gui-plan.md §10 "libcloudproviders"): exports one folder on the
/// session bus for `NCRS_CLOUDPROVIDERS_HOLD` seconds, pauses it half-way,
/// and prints the actions activated meanwhile.
#[test]
fn rust_only_cloud_providers_hold() {
    let Some(secs) = std::env::var("NCRS_CLOUDPROVIDERS_HOLD")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
    else {
        return;
    };
    rust_i18n::set_locale("en");
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut export = Exporter::new(move |a| {
        tx.lock().unwrap().send(a).unwrap();
    })
    .unwrap();
    let recent = vec![(
        "a.txt (Downloaded, 10:05)".to_owned(),
        "/home/u/Nextcloud/a.txt".to_owned(),
    )];
    export.update(&[view(false, recent.clone())]);
    eprintln!("exported");
    let half = Duration::from_secs(secs / 2);
    let start = std::time::Instant::now();
    let mut paused = false;
    while start.elapsed() < Duration::from_secs(secs) {
        if let Ok(a) = rx.recv_timeout(Duration::from_millis(200)) {
            eprintln!("action: {a:?}");
        }
        if !paused && start.elapsed() >= half {
            paused = true;
            let mut v = view(true, recent.clone());
            v.status = status::ERROR;
            v.status_details = "Connected - Sync paused".to_owned();
            export.update(&[v]);
            eprintln!("paused");
        }
    }
}
