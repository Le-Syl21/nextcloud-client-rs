// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The Explorer navigation pane entries of the sync folders
//! (`navigationpanehelper.cpp`, `navigationpaneentrypolicy.h`): one
//! namespace extension per folder under `HKEY_CURRENT_USER`, found again by
//! its `ApplicationName` value. What to write and what to remove is decided
//! here without the registry ([`entries_to_remove`], [`entry_values`]), so
//! it is tested everywhere; [`update_cloud_storage_registry`] applies it on
//! Windows.

/// `unbrandedApplicationName`: the entries of the unbranded client are
/// ours too.
pub const UNBRANDED_APPLICATION_NAME: &str = "Nextcloud";

/// `Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace`.
pub const NAMESPACE_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace";

/// Where Explorer hides the entries from the desktop.
pub const HIDE_DESKTOP_ICONS_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\HideDesktopIcons\NewStartPanel";

/// The CLSID of a folder shortcut ("works like other file folders").
const FOLDER_SHORTCUT_CLSID: &str = "{0E5AAE11-A475-4c5b-AB00-C66DE400274E}";

/// A sync folder as the navigation pane sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneFolder {
    /// `navigationPaneClsid().toString()`, `None` for the null QUuid.
    pub clsid: Option<String>,
    /// `cleanPath()`.
    pub clean_path: String,
    /// `sidebarDisplayName()`.
    pub title: String,
}

/// The `ApplicationName` value of an existing namespace entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppName {
    /// `ERROR_FILE_NOT_FOUND`: an entry of a client from before the value.
    Missing,
    Value(String),
    /// Any other error.
    Unreadable,
}

/// A namespace entry found in the registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExistingEntry {
    /// The subkey name under [`NAMESPACE_KEY`].
    pub sub_key: String,
    pub app_name: AppName,
    /// `CLSID\<id>\Instance\InitPropertyBag\TargetFolderPath`, read only
    /// for [`AppName::Missing`].
    pub target_folder_path: String,
    /// `CLSID\<id>\DefaultIcon`, read only for [`AppName::Missing`].
    pub icon_path: String,
}

/// `QUuid(subKey)`, kept only when `toString()` gives the subkey back
/// (case aside) and it is not the null QUuid: the CLSID in lower case.
pub fn parse_clsid(sub_key: &str) -> Option<String> {
    let b = sub_key.as_bytes();
    if b.len() != 38 || b[0] != b'{' || b[37] != b'}' {
        return None;
    }
    for (i, c) in b[1..37].iter().enumerate() {
        let ok = if matches!(i, 8 | 13 | 18 | 23) {
            *c == b'-'
        } else {
            c.is_ascii_hexdigit()
        };
        if !ok {
            return None;
        }
    }
    let lower = sub_key.to_ascii_lowercase();
    (lower != "{00000000-0000-0000-0000-000000000000}").then_some(lower)
}

/// `QDir::cleanPath(QDir::fromNativeSeparators(path))`.
fn normalized_path(path: &str) -> String {
    crate::paths::clean_path(&path.replace('\\', "/"))
}

/// `"C:\App\app.exe",0` -> `app.exe`: the file of an icon location
/// (`^"?([^"]*?)"?(?:,\s*-?\d+)?$`, an empty name when it does not match).
fn icon_file_name(icon_location: &str) -> String {
    let s = icon_location.trim();
    let s = s.strip_prefix('"').unwrap_or(s);
    // The optional icon index: the lazy group leaves it out when it can.
    let s = match s.rfind(',') {
        Some(i) => {
            let index = s[i + 1..].trim_start();
            let digits = index.strip_prefix('-').unwrap_or(index);
            if !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit()) {
                &s[..i]
            } else {
                s
            }
        }
        None => s,
    };
    let s = s.strip_suffix('"').unwrap_or(s);
    if s.contains('"') {
        return String::new();
    }
    let path = s.replace('\\', "/");
    path.rsplit('/').next().unwrap_or_default().to_owned()
}

/// `NavigationPaneEntryPolicy::isLegacyEntryOfFolder`: whether an entry
/// without `ApplicationName` was created by an earlier client for one of
/// the current folders. Its icon must be the client executable, so entries
/// the user or other software created are kept.
pub fn is_legacy_entry_of_folder(
    target_folder_path: &str,
    icon_path: &str,
    executable_file_name: &str,
    folder_paths: &[String],
) -> bool {
    if target_folder_path.is_empty()
        || executable_file_name.is_empty()
        || !icon_file_name(icon_path).eq_ignore_ascii_case(executable_file_name)
    {
        return false;
    }
    let target = normalized_path(target_folder_path).to_lowercase();
    folder_paths
        .iter()
        .any(|p| normalized_path(p).to_lowercase() == target)
}

/// The first half of `updateCloudStorageRegistry`: the entries of ours
/// (by `ApplicationName`, or legacy ones of a current folder) that no
/// current folder keeps. With `show` off, all of them.
pub fn entries_to_remove(
    existing: &[ExistingEntry],
    folders: &[PaneFolder],
    show: bool,
    app_name: &str,
    executable_file_name: &str,
) -> Vec<String> {
    let folder_paths: Vec<String> = folders.iter().map(|f| f.clean_path.clone()).collect();
    let mut remove: Vec<String> = existing
        .iter()
        .filter_map(|e| {
            let clsid = parse_clsid(&e.sub_key)?;
            let ours = match &e.app_name {
                AppName::Missing => is_legacy_entry_of_folder(
                    &e.target_folder_path,
                    &e.icon_path,
                    executable_file_name,
                    &folder_paths,
                ),
                AppName::Value(name) => name == app_name || name == UNBRANDED_APPLICATION_NAME,
                AppName::Unreadable => false,
            };
            ours.then_some(clsid)
        })
        .collect();
    if show {
        for f in folders {
            if let Some(clsid) = f.clsid.as_deref().and_then(parse_clsid)
                && let Some(i) = remove.iter().position(|c| *c == clsid)
            {
                // removeOne: a valid sync root.
                remove.remove(i);
            }
        }
    }
    remove
}

/// A registry value to write under `HKEY_CURRENT_USER`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegValue {
    Sz(String),
    ExpandSz(String),
    Dword(u32),
}

/// One `registrySetKeyValue(HKEY_CURRENT_USER, path, name, ...)`; an
/// empty name is the key's default value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegWrite {
    pub path: String,
    pub name: String,
    pub value: RegValue,
}

/// The values of one folder's entry, in upstream's order (the steps of
/// "Integrate a Cloud Storage Provider" in the Windows documentation):
/// `CLSID` and `Wow6432Node\CLSID` keys, the namespace key, the desktop
/// hiding value and `ApplicationName`.
pub fn entry_values(
    clsid: &str,
    title: &str,
    icon_path: &str,
    target_folder_path: &str,
    app_name: &str,
) -> Vec<RegWrite> {
    let clsid_path = format!(r"Software\Classes\CLSID\{clsid}");
    let clsid_path_wow64 = format!(r"Software\Classes\Wow6432Node\CLSID\{clsid}");
    let namespace_path = format!(r"{NAMESPACE_KEY}\{clsid}");
    let mut out = Vec::new();
    let mut both = |sub: &str, name: &str, value: RegValue| {
        for base in [&clsid_path, &clsid_path_wow64] {
            out.push(RegWrite {
                path: format!("{base}{sub}"),
                name: name.to_owned(),
                value: value.clone(),
            });
        }
    };
    // Step 1: Add your CLSID and name your extension
    both("", "", RegValue::Sz(title.to_owned()));
    // Step 2: Set the image for your icon
    both(r"\DefaultIcon", "", RegValue::Sz(icon_path.to_owned()));
    // Step 3: Add your extension to the Navigation Pane and make it visible
    both("", "System.IsPinnedToNameSpaceTree", RegValue::Dword(0x1));
    // Step 4: Set the location for your extension in the Navigation Pane
    both("", "SortOrderIndex", RegValue::Dword(0x41));
    // Step 5: Provide the dll that hosts your extension.
    both(
        r"\InProcServer32",
        "",
        RegValue::ExpandSz(r"%systemroot%\system32\shell32.dll".to_owned()),
    );
    // Step 6: Define the instance object: the extension works like other
    // file folder structures in File Explorer.
    both(
        r"\Instance",
        "CLSID",
        RegValue::Sz(FOLDER_SHORTCUT_CLSID.to_owned()),
    );
    // Step 7: Provide the file system attributes of the target folder
    both(
        r"\Instance\InitPropertyBag",
        "Attributes",
        RegValue::Dword(0x11),
    );
    // Step 8: Set the path for the sync root
    both(
        r"\Instance\InitPropertyBag",
        "TargetFolderPath",
        RegValue::Sz(target_folder_path.to_owned()),
    );
    // Step 9: Set appropriate shell flags
    both(r"\ShellFolder", "FolderValueFlags", RegValue::Dword(0x28));
    // Step 10: Set the appropriate flags to control your shell behavior
    both(r"\ShellFolder", "Attributes", RegValue::Dword(0xF080_004D));
    // Step 11: Register your extension in the namespace root
    out.push(RegWrite {
        path: namespace_path.clone(),
        name: String::new(),
        value: RegValue::Sz(title.to_owned()),
    });
    // Step 12: Hide your extension from the Desktop
    out.push(RegWrite {
        path: HIDE_DESKTOP_ICONS_KEY.to_owned(),
        name: clsid.to_owned(),
        value: RegValue::Dword(0x1),
    });
    // For us, to later be able to iterate and find our own namespace
    // entries and associated CLSID.
    out.push(RegWrite {
        path: namespace_path,
        name: "ApplicationName".to_owned(),
        value: RegValue::Sz(app_name.to_owned()),
    });
    out
}

/// `updateCloudStorageRegistry`: removes our entries no folder keeps and,
/// with `show`, writes one per folder with a CLSID. `executable` is the
/// running client (the entries' icon). Errors are logged, as upstream
/// ignores them.
#[cfg(windows)]
pub fn update_cloud_storage_registry(
    folders: &[PaneFolder],
    show: bool,
    app_name: &str,
    executable: &std::path::Path,
) {
    use windows_registry::CURRENT_USER;
    const LOG: &str = "nextcloud.gui.folder.navigationpane";
    // ERROR_FILE_NOT_FOUND as an HRESULT.
    const NOT_FOUND: i32 = 0x8007_0002_u32 as i32;

    let executable_file_name = executable
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut existing = Vec::new();
    if let Ok(namespace) = CURRENT_USER.open(NAMESPACE_KEY)
        && let Ok(keys) = namespace.keys()
    {
        for sub_key in keys {
            if parse_clsid(&sub_key).is_none() {
                continue;
            }
            let app_name = match namespace
                .open(&sub_key)
                .and_then(|k| k.get_string("ApplicationName"))
            {
                Ok(v) => AppName::Value(v),
                Err(e) if e.code().0 == NOT_FOUND => AppName::Missing,
                Err(_) => AppName::Unreadable,
            };
            let (mut target_folder_path, mut icon_path) = (String::new(), String::new());
            if app_name == AppName::Missing {
                let clsid_path = format!(r"Software\Classes\CLSID\{sub_key}");
                target_folder_path = CURRENT_USER
                    .open(format!(r"{clsid_path}\Instance\InitPropertyBag"))
                    .and_then(|k| k.get_string("TargetFolderPath"))
                    .unwrap_or_default();
                icon_path = CURRENT_USER
                    .open(format!(r"{clsid_path}\DefaultIcon"))
                    .and_then(|k| k.get_string(""))
                    .unwrap_or_default();
            }
            log::debug!(target: LOG, "Searching for user with subKey: {sub_key} for appName: {app_name:?}");
            existing.push(ExistingEntry {
                sub_key,
                app_name,
                target_folder_path,
                icon_path,
            });
        }
    }
    let remove = entries_to_remove(&existing, folders, show, app_name, &executable_file_name);
    // Only save folder entries if the option is enabled.
    if show {
        let icon_path = crate::paths::to_native_separators(&executable.to_string_lossy());
        for f in folders {
            let Some(clsid) = &f.clsid else { continue };
            let target = crate::paths::to_native_separators(&f.clean_path);
            log::debug!(target: LOG, "Explorer Cloud storage provider: saving path {target} to CLSID {clsid}");
            for w in entry_values(clsid, &f.title, &icon_path, &target, app_name) {
                let written = CURRENT_USER.create(&w.path).and_then(|k| match &w.value {
                    RegValue::Sz(v) => k.set_string(&w.name, v),
                    RegValue::ExpandSz(v) => k.set_expand_string(&w.name, v),
                    RegValue::Dword(v) => k.set_u32(&w.name, *v),
                });
                if let Err(e) = written {
                    log::warn!(target: LOG, "Could not write {}\\{}: {e}", w.path, w.name);
                }
            }
        }
    }
    // Then remove anything that isn't in our folder list anymore.
    for clsid in remove {
        log::info!(target: LOG, "Explorer Cloud storage provider: now unused, removing own CLSID {clsid}");
        let _ = CURRENT_USER.remove_tree(format!(r"Software\Classes\CLSID\{clsid}"));
        let _ = CURRENT_USER.remove_tree(format!(r"Software\Classes\Wow6432Node\CLSID\{clsid}"));
        let _ = CURRENT_USER.remove_tree(format!(r"{NAMESPACE_KEY}\{clsid}"));
        // `create` opens the key for writing (`open` only reads).
        if let Ok(k) = CURRENT_USER.create(HIDE_DESKTOP_ICONS_KEY) {
            let _ = k.remove_value(&clsid);
        }
    }
}

#[cfg(test)]
mod tests;
