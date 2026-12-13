// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

/// `testnavigationpaneentrypolicy.cpp`: `testIsLegacyEntryOfFolder`.
#[test]
fn is_legacy_entry_of_folder_rows() {
    let sync = r"C:\Users\user\sync";
    let work = r"D:\Sync\work";
    let icon = r"C:\Program Files\App\app.exe";
    let v = |xs: &[&str]| xs.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let rows: Vec<(&str, String, &str, Vec<String>, bool)> = vec![
        ("synced folder", sync.into(), icon, v(&[sync]), true),
        (
            "one of several folders",
            work.into(),
            icon,
            v(&[sync, work]),
            true,
        ),
        (
            "separators, trailing separator, case",
            r"c:\users\USER\sync\".into(),
            icon,
            v(&["C:/Users/user/sync"]),
            true,
        ),
        ("other folder", work.into(), icon, v(&[sync]), false),
        (
            "folder with suffix",
            format!("{sync} (3)"),
            icon,
            v(&[sync]),
            false,
        ),
        ("no target", String::new(), icon, v(&[sync]), false),
        ("no folders", sync.into(), icon, v(&[]), false),
        ("empty folder path", ".".into(), icon, v(&[""]), false),
        (
            "quoted icon with index",
            sync.into(),
            r#""D:\Old\App\APP.EXE",0"#,
            v(&[sync]),
            true,
        ),
        (
            "shell icon",
            sync.into(),
            r"%SystemRoot%\system32\imageres.dll,-3",
            v(&[sync]),
            false,
        ),
        ("no icon", sync.into(), "", v(&[sync]), false),
        (
            "executable name in directory",
            sync.into(),
            "C:/Icons/app.exe-icons/folder.ico,0",
            v(&[sync]),
            false,
        ),
        (
            "executable name as prefix",
            sync.into(),
            r"C:\Program Files\App\app.exe.bak",
            v(&[sync]),
            false,
        ),
        (
            "forward slashes",
            sync.into(),
            "C:/Program Files/App/app.exe",
            v(&[sync]),
            true,
        ),
        (
            "other executable",
            sync.into(),
            r"C:\Program Files\App\myapp.exe",
            v(&[sync]),
            false,
        ),
    ];
    for (name, target, icon, folders, expected) in rows {
        assert_eq!(
            is_legacy_entry_of_folder(&target, icon, "app.exe", &folders),
            expected,
            "{name}"
        );
    }
}

#[test]
fn clsids_as_quuid_reads_them() {
    let id = "{6D2C8A3E-1F7B-4C1E-9A55-0B2F3C4D5E6F}";
    assert_eq!(
        parse_clsid(id).as_deref(),
        Some("{6d2c8a3e-1f7b-4c1e-9a55-0b2f3c4d5e6f}")
    );
    // QUuid accepts these, but toString() would not give them back.
    assert_eq!(parse_clsid("6d2c8a3e-1f7b-4c1e-9a55-0b2f3c4d5e6f"), None);
    assert_eq!(parse_clsid("{6d2c8a3e1f7b-4c1e-9a55-0b2f3c4d5e6f0}"), None);
    // isNull()
    assert_eq!(parse_clsid("{00000000-0000-0000-0000-000000000000}"), None);
    assert_eq!(parse_clsid("{g d2c8a3e-1f7b-4c1e-9a55-0b2f3c4d5e6}"), None);
    assert_eq!(parse_clsid("Microsoft OneDrive"), None);
}

const A: &str = "{11111111-1111-1111-1111-111111111111}";
const B: &str = "{22222222-2222-2222-2222-222222222222}";
const C: &str = "{33333333-3333-3333-3333-333333333333}";
const D: &str = "{44444444-4444-4444-4444-444444444444}";
const E: &str = "{55555555-5555-5555-5555-555555555555}";

fn entry(sub_key: &str, app_name: AppName) -> ExistingEntry {
    ExistingEntry {
        sub_key: sub_key.to_owned(),
        app_name,
        target_folder_path: String::new(),
        icon_path: String::new(),
    }
}

fn folder(clsid: Option<&str>, path: &str) -> PaneFolder {
    PaneFolder {
        clsid: clsid.map(str::to_owned),
        clean_path: path.to_owned(),
        title: "Nextcloud".to_owned(),
    }
}

#[test]
fn entries_to_remove_keeps_the_current_folders_and_others_entries() {
    let existing = vec![
        // ours, kept by a folder (upper case in the registry)
        entry(&A.to_uppercase(), AppName::Value("Nextcloud".into())),
        // ours, of a folder that is gone
        entry(B, AppName::Value("Nextcloud".into())),
        // a branded client's name is not ours…
        entry(C, AppName::Value("OtherCloud".into())),
        // …nor what we could not read
        entry(D, AppName::Unreadable),
        // a legacy entry of a current folder
        ExistingEntry {
            sub_key: E.to_owned(),
            app_name: AppName::Missing,
            target_folder_path: r"C:\Users\user\Other".to_owned(),
            icon_path: r"C:\Program Files\nc\nc-client.exe,0".to_owned(),
        },
        // not a CLSID at all
        entry("OneDrive", AppName::Value("Nextcloud".into())),
    ];
    let folders = vec![
        folder(Some(A), "C:/Users/user/Nextcloud"),
        folder(None, "C:/Users/user/Other"),
    ];
    assert_eq!(
        entries_to_remove(&existing, &folders, true, "Nextcloud", "nc-client.exe"),
        vec![B.to_owned(), E.to_owned()]
    );
    // Option off: all of ours go, the current folders' too.
    assert_eq!(
        entries_to_remove(&existing, &folders, false, "Nextcloud", "nc-client.exe"),
        vec![A.to_owned(), B.to_owned(), E.to_owned()]
    );
    // A branded client also removes the unbranded entries.
    assert_eq!(
        entries_to_remove(&existing, &folders, true, "OtherCloud", "nc-client.exe"),
        vec![B.to_owned(), C.to_owned(), E.to_owned()]
    );
    // The legacy entry is of no current folder for another executable.
    assert_eq!(
        entries_to_remove(&existing, &folders, true, "Nextcloud", "nextcloud.exe"),
        vec![B.to_owned()]
    );
}

#[test]
fn entry_values_follow_upstream_steps() {
    let w = entry_values(
        A,
        "Nextcloud",
        r"C:\Program Files\nc\nc-client.exe",
        r"C:\Users\user\Nextcloud",
        "Nextcloud",
    );
    let clsid = format!(r"Software\Classes\CLSID\{A}");
    let wow = format!(r"Software\Classes\Wow6432Node\CLSID\{A}");
    let find = |path: &str, name: &str| {
        w.iter()
            .find(|x| x.path == path && x.name == name)
            .map(|x| x.value.clone())
    };
    for base in [&clsid, &wow] {
        assert_eq!(find(base, ""), Some(RegValue::Sz("Nextcloud".into())));
        assert_eq!(
            find(&format!(r"{base}\DefaultIcon"), ""),
            Some(RegValue::Sz(r"C:\Program Files\nc\nc-client.exe".into()))
        );
        assert_eq!(
            find(base, "System.IsPinnedToNameSpaceTree"),
            Some(RegValue::Dword(1))
        );
        assert_eq!(find(base, "SortOrderIndex"), Some(RegValue::Dword(0x41)));
        assert_eq!(
            find(&format!(r"{base}\InProcServer32"), ""),
            Some(RegValue::ExpandSz(
                r"%systemroot%\system32\shell32.dll".into()
            ))
        );
        assert_eq!(
            find(&format!(r"{base}\Instance"), "CLSID"),
            Some(RegValue::Sz(
                "{0E5AAE11-A475-4c5b-AB00-C66DE400274E}".into()
            ))
        );
        let bag = format!(r"{base}\Instance\InitPropertyBag");
        assert_eq!(find(&bag, "Attributes"), Some(RegValue::Dword(0x11)));
        assert_eq!(
            find(&bag, "TargetFolderPath"),
            Some(RegValue::Sz(r"C:\Users\user\Nextcloud".into()))
        );
        let shell = format!(r"{base}\ShellFolder");
        assert_eq!(
            find(&shell, "FolderValueFlags"),
            Some(RegValue::Dword(0x28))
        );
        assert_eq!(
            find(&shell, "Attributes"),
            Some(RegValue::Dword(0xF080_004D))
        );
    }
    let ns = format!(r"{NAMESPACE_KEY}\{A}");
    assert_eq!(find(&ns, ""), Some(RegValue::Sz("Nextcloud".into())));
    assert_eq!(
        find(&ns, "ApplicationName"),
        Some(RegValue::Sz("Nextcloud".into()))
    );
    assert_eq!(find(HIDE_DESKTOP_ICONS_KEY, A), Some(RegValue::Dword(1)));
    assert_eq!(w.len(), 23);
    // ApplicationName last: an entry interrupted half-way is not ours.
    assert_eq!(w.last().unwrap().name, "ApplicationName");
}
