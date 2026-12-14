// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Sync conflicts and file name problems on the local side
//! (`ConflictSolver`, `ConflictDialog`, `ResolveConflictsDialog`,
//! `InvalidFilenameDialog`, `CaseClashFilenameDialog`).
//!
//! A conflict leaves the server's version under the file's name and the
//! local version as a conflict copy next to it ("name (conflicted copy
//! 2026-12-09 101500).txt"). Solving it is a local file operation, then the
//! next sync uploads the result:
//!
//! * keep the local version: the conflict copy replaces the file;
//! * keep the server version: the conflict copy is deleted;
//! * keep both: the conflict copy gets a plain name ("name_1.txt").

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use nc_journal::utility::{conflict_file_base_name_from_pattern, is_conflict_file};

/// One conflict: paths relative to the sync folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    /// The server's version (the original name).
    pub base: String,
    /// The local version (the conflict copy).
    pub copy: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    KeepLocal,
    KeepServer,
    KeepBoth,
}

/// What a card of the dialog shows about one version.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Version {
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub exists: bool,
}

pub fn version(path: &Path) -> Version {
    match std::fs::metadata(path) {
        Ok(m) => Version {
            size: m.len(),
            modified: m.modified().ok(),
            exists: true,
        },
        Err(_) => Version::default(),
    }
}

/// The conflicts under `root` (a sync folder), found by name; hidden
/// folders and the journal are skipped. At most `limit` are returned.
pub fn find(root: &Path, limit: usize) -> Vec<Conflict> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(root.join(&rel)) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with(".sync_") || name.starts_with("._sync_") {
                continue;
            }
            let child = rel.join(&name);
            let child_str = child.to_string_lossy().replace('\\', "/");
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(child),
                Ok(_) if is_conflict_file(&name) => {
                    let base = conflict_file_base_name_from_pattern(child_str.as_bytes());
                    if !base.is_empty() {
                        out.push(Conflict {
                            base: String::from_utf8_lossy(&base).into_owned(),
                            copy: child_str,
                        });
                        if out.len() >= limit {
                            return out;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out.sort_by(|a, b| a.base.cmp(&b.base));
    out
}

/// The conflict copies of one file (`base`, relative to `root`).
pub fn copies_of(root: &Path, base: &str) -> Vec<Conflict> {
    let rel = Path::new(base);
    let dir = rel.parent().unwrap_or(Path::new(""));
    let Ok(entries) = std::fs::read_dir(root.join(dir)) else {
        return Vec::new();
    };
    let mut out: Vec<Conflict> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let copy = dir.join(&name).to_string_lossy().replace('\\', "/");
            let b = conflict_file_base_name_from_pattern(copy.as_bytes());
            (is_conflict_file(&name) && b == base.as_bytes()).then(|| Conflict {
                base: base.to_owned(),
                copy,
            })
        })
        .collect();
    out.sort_by(|a, b| a.copy.cmp(&b.copy));
    out
}

/// `ConflictSolver::renameLocalVersion`'s target: "name_1.ext", the first
/// free number.
pub fn keep_both_name(root: &Path, base: &str) -> String {
    let p = Path::new(base);
    let dir = p.parent().unwrap_or(Path::new(""));
    let stem = p
        .file_stem()
        .map_or(String::new(), |s| s.to_string_lossy().into_owned());
    let ext = p
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let mut i = 1;
    loop {
        let candidate = dir
            .join(format!("{stem}_{i}{ext}"))
            .to_string_lossy()
            .replace('\\', "/");
        if !root.join(&candidate).exists() {
            return candidate;
        }
        i += 1;
    }
}

/// Solves one conflict in the sync folder `root`.
pub fn solve(root: &Path, c: &Conflict, choice: Choice) -> std::io::Result<()> {
    let copy = root.join(&c.copy);
    let base = root.join(&c.base);
    match choice {
        Choice::KeepLocal => std::fs::rename(&copy, &base),
        Choice::KeepServer => {
            if std::fs::metadata(&copy)?.is_dir() {
                std::fs::remove_dir_all(&copy)
            } else {
                std::fs::remove_file(&copy)
            }
        }
        Choice::KeepBoth => std::fs::rename(&copy, root.join(keep_both_name(root, &c.base))),
    }
}

/// Characters no file name may contain on any of our systems: the
/// Windows ones, the strictest, which `InvalidFilenameDialog` checks a new
/// name against in both modes (the server's capabilities are only listed).
pub const FORBIDDEN: &[char] = &['\\', '/', ':', '?', '*', '"', '>', '<', '|'];

/// Why a new file name is refused, if it is.
pub fn invalid_name(name: &str) -> Option<String> {
    if name.trim().is_empty() {
        return Some(rust_i18n::t!("rename_empty").into_owned());
    }
    if let Some(c) = name
        .chars()
        .find(|c| FORBIDDEN.contains(c) || c.is_control())
    {
        return Some(rust_i18n::t!("rename_forbidden_char", char = c.to_string()).into_owned());
    }
    // `onFilenameLineEditTextChanged`: a final period is refused; spaces
    // around the name only warn, the new name is trimmed
    if name.trim().ends_with('.') {
        return Some(rust_i18n::t!("rename_trailing").into_owned());
    }
    None
}

/// `CaseClashFilenameDialog::caseClashConflictFile`: the file under the
/// directory of `path` (searched recursively, as upstream's `QDirIterator`
/// with `Subdirectories`) whose name equals the name of `path` but for
/// letter case; a directory is only matched by a directory.
pub fn case_clash_conflict_file(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    let looking_for_directory = path.is_dir();
    let mut stack = vec![path.parent()?.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
            if is_dir {
                stack.push(p.clone());
                if !looking_for_directory {
                    continue;
                }
            }
            let current = e.file_name().to_string_lossy().into_owned();
            if current.to_lowercase() == name.to_lowercase() && current != name {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("sub")).unwrap();
        std::fs::write(d.path().join("sub/a.txt"), "server").unwrap();
        std::fs::write(
            d.path()
                .join("sub/a (conflicted copy 2026-12-09 101500).txt"),
            "local",
        )
        .unwrap();
        std::fs::write(d.path().join("b.txt"), "x").unwrap();
        d
    }

    #[test]
    fn finds_and_solves() {
        let d = tree();
        let found = find(d.path(), 100);
        assert_eq!(
            found,
            vec![Conflict {
                base: "sub/a.txt".into(),
                copy: "sub/a (conflicted copy 2026-12-09 101500).txt".into()
            }]
        );
        assert_eq!(copies_of(d.path(), "sub/a.txt"), found);
        assert_eq!(keep_both_name(d.path(), "sub/a.txt"), "sub/a_1.txt");

        solve(d.path(), &found[0], Choice::KeepLocal).unwrap();
        assert_eq!(
            std::fs::read_to_string(d.path().join("sub/a.txt")).unwrap(),
            "local"
        );
        assert!(find(d.path(), 100).is_empty());
    }

    #[test]
    fn keep_both_and_server() {
        let d = tree();
        let c = find(d.path(), 100).remove(0);
        solve(d.path(), &c, Choice::KeepBoth).unwrap();
        assert_eq!(
            std::fs::read_to_string(d.path().join("sub/a_1.txt")).unwrap(),
            "local"
        );
        let d = tree();
        let c = find(d.path(), 100).remove(0);
        solve(d.path(), &c, Choice::KeepServer).unwrap();
        assert_eq!(
            std::fs::read_to_string(d.path().join("sub/a.txt")).unwrap(),
            "server"
        );
        assert!(!d.path().join(&c.copy).exists());
    }

    #[test]
    fn renames() {
        crate::i18n::apply(Some("en"));
        assert!(invalid_name("a:b").is_some());
        assert!(invalid_name("a. ").is_some());
    }

    #[test]
    fn finds_the_case_clash_conflict_file() {
        let d = tree();
        std::fs::write(d.path().join("sub/Doc.txt"), "x").unwrap();
        assert_eq!(
            case_clash_conflict_file(&d.path().join("sub/doc.txt")),
            Some(d.path().join("sub/Doc.txt"))
        );
        assert_eq!(
            case_clash_conflict_file(&d.path().join("sub/Doc.txt")),
            None
        );
    }
}
