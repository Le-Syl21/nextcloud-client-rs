// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! rust_only: `updateCloudStorageRegistry` against the real registry of
//! the current user, under an application name of its own so the entries
//! of an installed client are left alone. `NCRS_NAVPANE_KEEP=1` leaves the
//! entry in place to look at it in Explorer; the next run removes it.

#![cfg(windows)]

use nc_platform::navigation_pane::{
    HIDE_DESKTOP_ICONS_KEY, NAMESPACE_KEY, PaneFolder, update_cloud_storage_registry,
};
use windows_registry::CURRENT_USER;

const APP: &str = "NcrsNavPaneTest";
const CLSID: &str = "{7a1c3e55-0b2d-4f60-9c1e-5d4b3a291807}";

fn ours() -> Vec<String> {
    let Ok(ns) = CURRENT_USER.open(NAMESPACE_KEY) else {
        return Vec::new();
    };
    ns.keys()
        .unwrap()
        .filter(|k| {
            ns.open(k)
                .and_then(|k| k.get_string("ApplicationName"))
                .is_ok_and(|n| n == APP)
        })
        .map(|k| k.to_ascii_lowercase())
        .collect()
}

#[test]
fn rust_only_navigation_pane_registry() {
    let exe = std::env::current_exe().unwrap();
    let dir = std::env::temp_dir().join("ncrs-navpane");
    std::fs::create_dir_all(&dir).unwrap();
    let path = nc_platform::paths::to_slash(&dir.to_string_lossy());
    // Whatever an earlier run kept goes first: not a current folder.
    update_cloud_storage_registry(&[], true, APP, &exe);
    assert!(ours().is_empty());

    let folder = PaneFolder {
        clsid: Some(CLSID.to_owned()),
        clean_path: path.clone(),
        title: "NavPane test".to_owned(),
    };
    update_cloud_storage_registry(std::slice::from_ref(&folder), true, APP, &exe);
    assert_eq!(ours(), vec![CLSID.to_owned()]);
    let clsid = CURRENT_USER
        .open(format!(r"Software\Classes\CLSID\{CLSID}"))
        .unwrap();
    assert_eq!(clsid.get_string("").unwrap(), "NavPane test");
    assert_eq!(clsid.get_u32("SortOrderIndex").unwrap(), 0x41);
    assert_eq!(clsid.get_u32("System.IsPinnedToNameSpaceTree").unwrap(), 1);
    let bag = clsid.open(r"Instance\InitPropertyBag").unwrap();
    assert_eq!(
        bag.get_string("TargetFolderPath").unwrap(),
        dir.to_string_lossy().trim_end_matches('\\')
    );
    assert_eq!(
        clsid.open("DefaultIcon").unwrap().get_string("").unwrap(),
        exe.to_string_lossy()
    );
    assert!(
        CURRENT_USER
            .open(format!(r"Software\Classes\Wow6432Node\CLSID\{CLSID}"))
            .is_ok()
    );
    assert_eq!(
        CURRENT_USER
            .open(HIDE_DESKTOP_ICONS_KEY)
            .unwrap()
            .get_u32(CLSID)
            .unwrap(),
        1
    );
    // Written again: unchanged.
    update_cloud_storage_registry(std::slice::from_ref(&folder), true, APP, &exe);
    assert_eq!(ours(), vec![CLSID.to_owned()]);
    if std::env::var_os("NCRS_NAVPANE_KEEP").is_some() {
        return;
    }

    // The option off: the entry goes, with every key of it.
    update_cloud_storage_registry(&[folder], false, APP, &exe);
    assert!(ours().is_empty());
    assert!(
        CURRENT_USER
            .open(format!(r"Software\Classes\CLSID\{CLSID}"))
            .is_err()
    );
    assert!(
        CURRENT_USER
            .open(format!(r"Software\Classes\Wow6432Node\CLSID\{CLSID}"))
            .is_err()
    );
    assert!(
        CURRENT_USER
            .open(HIDE_DESKTOP_ICONS_KEY)
            .unwrap()
            .get_u32(CLSID)
            .is_err()
    );
}
