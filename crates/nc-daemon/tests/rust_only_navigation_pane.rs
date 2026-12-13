// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! rust_only: the navigation pane CLSIDs of the folders
//! (`NavigationPaneHelper` and its uses in `FolderMan`): made for new and
//! loaded folders when the option is on, kept when the folder has one,
//! remade or dropped when the option changes, and saved each time. The
//! registry half is tested in `nc_platform::navigation_pane`.

use std::sync::{Arc, Mutex};

use nc_daemon::folder::Definition;
use nc_daemon::folder_man::{FolderMan, FolderManSettings, FolderSettingsStore, no_watcher};
use nc_platform::navigation_pane::parse_clsid;
use nc_testutils::{FakeFolder, FileInfo};

/// The saved folders: alias and CLSID.
type Saved = Arc<Mutex<Vec<(String, Option<String>)>>>;

/// Records the CLSIDs the folder manager saves, by alias.
#[derive(Clone, Default)]
struct RecordingStore {
    saved: Saved,
}

impl FolderSettingsStore for RecordingStore {
    fn save_folder(&mut self, _: &str, d: &Definition, _: bool, _: bool) {
        self.saved
            .lock()
            .unwrap()
            .push((d.alias.clone(), d.navigation_pane_clsid.clone()));
    }
    fn remove_folder(&mut self, _: &str, _: &str) {}
}

fn definition(alias: &str, path: &str, remote: &str, clsid: Option<&str>) -> Definition {
    Definition {
        local_path: path.to_owned(),
        target_path: remote.to_owned(),
        alias: alias.to_owned(),
        navigation_pane_clsid: clsid.map(str::to_owned),
        ..Definition::default()
    }
}

fn clsid_of(fm: &FolderMan, alias: &str) -> Option<String> {
    fm.folder(alias)
        .unwrap()
        .definition()
        .navigation_pane_clsid
        .clone()
}

#[test]
fn rust_only_navigation_pane_clsids() {
    let fake_folder = FakeFolder::new(FileInfo::default());
    let other = tempfile::tempdir().unwrap();
    let third = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let local = tokio::task::LocalSet::new();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let store = RecordingStore::default();
    let saved = || std::mem::take(&mut *store.saved.lock().unwrap());
    local.block_on(&rt, async {
        let settings = FolderManSettings {
            show_in_explorer_navigation_pane: true,
            ..Default::default()
        };
        let mut fm = FolderMan::new(&tx, settings, Box::new(store.clone()), no_watcher());
        fm.add_fake_connected_account("0", fake_folder.account().clone());
        assert!(fm.show_in_explorer_navigation_pane());

        // A new folder gets a CLSID before it is saved (the folder wizard).
        let a = fm
            .add_folder("0", definition("1", &fake_folder.local_path(), "/", None))
            .unwrap();
        let ca = clsid_of(&fm, &a).unwrap();
        assert_eq!(parse_clsid(&ca).as_deref(), Some(ca.as_str()));
        assert_eq!(saved(), vec![(a.clone(), Some(ca.clone()))]);

        // A loaded folder without one gets one too, saved at once.
        let path = other.path().to_string_lossy().into_owned();
        let b = fm
            .add_folder_from_settings("0", definition("2", &path, "/Photos", None), false)
            .unwrap();
        let cb = clsid_of(&fm, &b).unwrap();
        assert_ne!(ca, cb);
        assert_eq!(saved(), vec![(b.clone(), Some(cb.clone()))]);

        // A loaded folder keeps its own (a taken-over one keeps its entry).
        let kept = "{6d2c8a3e-1f7b-4c1e-9a55-0b2f3c4d5e6f}";
        let path = third.path().to_string_lossy().into_owned();
        let c = fm
            .add_folder_from_settings("0", definition("3", &path, "/Work", Some(kept)), false)
            .unwrap();
        assert_eq!(clsid_of(&fm, &c).as_deref(), Some(kept));
        assert!(saved().is_empty());

        // The pane's view: the CLSID, the clean path, the sidebar name.
        let folders = fm.navigation_pane_folders();
        let photos = folders
            .iter()
            .find(|f| f.clsid.as_ref() == Some(&cb))
            .unwrap();
        assert_eq!(photos.title, "Photos");
        assert_eq!(photos.clean_path, fm.folder(&b).unwrap().clean_path());
        assert!(folders.iter().any(|f| f.title == "nc-client"));

        // Off: no CLSID left, every folder saved without one.
        fm.set_show_in_explorer_navigation_pane(false);
        for alias in [&a, &b, &c] {
            assert_eq!(clsid_of(&fm, alias), None);
        }
        let mut s = saved();
        s.sort();
        assert_eq!(
            s,
            vec![(a.clone(), None), (b.clone(), None), (c.clone(), None)]
        );
        // Unchanged: nothing to do.
        fm.set_show_in_explorer_navigation_pane(false);
        assert!(saved().is_empty());

        // A folder loaded while off gets none.
        fm.remove_folder(&c);
        let c = fm
            .add_folder_from_settings("0", definition("3", &path, "/Work", None), false)
            .unwrap();
        assert_eq!(clsid_of(&fm, &c), None);
        assert!(saved().is_empty());

        // On again: new CLSIDs for all, the old entries go as unknown ones.
        fm.set_show_in_explorer_navigation_pane(true);
        let new: Vec<String> = [&a, &b, &c]
            .iter()
            .map(|alias| clsid_of(&fm, alias).unwrap())
            .collect();
        assert!(!new.contains(&ca) && !new.contains(&cb));
        assert_eq!(saved().len(), 3);
    });
}
