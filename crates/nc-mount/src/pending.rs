// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! What a working copy is for, written next to it in `work/`, so that an
//! edit a mount could not upload (server unreachable at unmount, crash,
//! power cut) is uploaded by the next mount of the same cache folder.
//!
//! `work/<copy>` holds the bytes, `work/<copy>.json` this record.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The record of one working copy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingEdit {
    /// The file on the server (relative to the DAV root, from `/`).
    pub path: String,
    /// The server version the edit started from (`If-Match`); `None` with
    /// `new` for a file created on the mount.
    pub base_etag: Option<String>,
    /// Created on the mount: must not replace a file of the same name.
    pub new: bool,
    /// Modification time (Unix seconds).
    pub mtime: i64,
    /// Something is still to upload. A record left with `false` is a
    /// copy whose content is already on the server.
    pub pending: bool,
}

/// The record of the working copy `data`.
pub fn record_path(data: &Path) -> PathBuf {
    let mut name = data.file_name().unwrap_or_default().to_os_string();
    name.push(".json");
    data.with_file_name(name)
}

/// Whether `path` is a record rather than a working copy.
pub fn is_record(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "json")
}

/// Writes the record of `data` (through a temporary file, so that a crash
/// never leaves half a record).
pub fn write(data: &Path, edit: &PendingEdit) -> std::io::Result<()> {
    let path = record_path(data);
    let mut tmp = path.clone().into_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let json = serde_json::to_vec(edit).map_err(std::io::Error::other)?;
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, &path)
}

pub fn read(data: &Path) -> Option<PendingEdit> {
    let bytes = std::fs::read(record_path(data)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Removes the record of `data` (if any).
pub fn remove(data: &Path) {
    let _ = std::fs::remove_file(record_path(data));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_round_trips_next_to_its_copy() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("12-2a-1");
        assert_eq!(record_path(&data), dir.path().join("12-2a-1.json"));
        assert!(is_record(&record_path(&data)));
        assert!(!is_record(&data));
        assert_eq!(read(&data), None);
        let edit = PendingEdit {
            path: "/a b/é.txt".to_owned(),
            base_etag: Some("abc".to_owned()),
            new: false,
            mtime: 1_700_000_000,
            pending: true,
        };
        write(&data, &edit).unwrap();
        assert_eq!(read(&data), Some(edit));
        remove(&data);
        assert_eq!(read(&data), None);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
