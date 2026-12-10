// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The GUI's log: standard error, and while "Enable logging to temporary
//! folder" is on (`logToTemporaryLogDir`, the log browser of upstream's
//! `LogBrowser`) also a file in a temporary folder; plus the debug archive
//! (`GeneralSettings::slotCreateDebugArchive`): the logs, the
//! configuration, the exclude lists and the folders' journals in one zip.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The open log file, while file logging is on.
static FILE: Mutex<Option<File>> = Mutex::new(None);

/// The temporary log folder (`Logger::setupTemporaryFolderLogDir`).
pub fn log_dir() -> PathBuf {
    std::env::temp_dir().join("nc-client-logdir")
}

/// Standard error, and the log file when one is open.
struct Tee;

impl Write for Tee {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = std::io::stderr().write_all(buf);
        if let Ok(mut f) = FILE.lock()
            && let Some(f) = f.as_mut()
        {
            let _ = f.write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if let Ok(mut f) = FILE.lock()
            && let Some(f) = f.as_mut()
        {
            let _ = f.flush();
        }
        std::io::stderr().flush()
    }
}

/// Installs the logger (`RUST_LOG` wins over `debug`).
pub fn init(debug: bool) {
    let level = if debug { "debug" } else { "info" };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(level))
        .target(env_logger::Target::Pipe(Box::new(Tee)))
        .init();
}

/// Turns file logging on (a new file in [`log_dir`]) or off.
pub fn set_file_logging(on: bool) -> std::io::Result<()> {
    let mut slot = FILE.lock().map_err(|_| std::io::Error::other("log lock"))?;
    if !on {
        *slot = None;
        return Ok(());
    }
    if slot.is_some() {
        return Ok(());
    }
    let dir = log_dir();
    std::fs::create_dir_all(&dir)?;
    let stamp = jiff::Timestamp::now().strftime("%Y%m%d_%H%M%S").to_string();
    let file = File::create(dir.join(format!("nc-client_{stamp}.log")))?;
    *slot = Some(file);
    Ok(())
}

/// What goes into the debug archive besides the logs.
pub struct ArchiveInput<'a> {
    pub config_file: &'a Path,
    /// The folders' journal files (with their `-wal` and `-shm`).
    pub journals: Vec<PathBuf>,
}

/// Writes the debug archive to `target`.
pub fn create_debug_archive(target: &Path, input: &ArchiveInput<'_>) -> Result<(), String> {
    let file = File::create(target).map_err(|e| format!("{}: {e}", target.display()))?;
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let mut add = |name: &str, path: &Path| -> Result<(), String> {
        let Ok(data) = std::fs::read(path) else {
            return Ok(());
        };
        zip.start_file(name, opts).map_err(|e| e.to_string())?;
        zip.write_all(&data).map_err(|e| e.to_string())
    };
    if let Ok(entries) = std::fs::read_dir(log_dir()) {
        for e in entries.flatten() {
            let name = format!("logs/{}", e.file_name().to_string_lossy());
            add(&name, &e.path())?;
        }
    }
    let cfg_name = input
        .config_file
        .file_name()
        .map_or("ncsyncd.cfg".into(), |n| n.to_string_lossy().into_owned());
    add(&cfg_name, input.config_file)?;
    if let Some(dir) = input.config_file.parent() {
        add("sync-exclude.lst", &dir.join("sync-exclude.lst"))?;
    }
    for (i, j) in input.journals.iter().enumerate() {
        for suffix in ["", "-wal", "-shm"] {
            let mut p = j.as_os_str().to_owned();
            p.push(suffix);
            let p = PathBuf::from(p);
            let base = j
                .file_name()
                .map_or("journal.db".into(), |n| n.to_string_lossy().into_owned());
            add(&format!("journals/{i}/{base}{suffix}"), &p)?;
        }
    }
    let info = format!(
        "nc-client {}\n{} {}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let mut zip = zip;
    zip.start_file("__nextcloud_client_buildinfo.txt", opts)
        .map_err(|e| e.to_string())?;
    zip.write_all(info.as_bytes()).map_err(|e| e.to_string())?;
    zip.finish().map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_has_config_journals_and_build_info() {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("ncsyncd.cfg");
        std::fs::write(&cfg, "[Accounts]\nversion=13\n").unwrap();
        let journal = d.path().join(".sync_abc.db");
        std::fs::write(&journal, b"db").unwrap();
        std::fs::write(d.path().join(".sync_abc.db-wal"), b"wal").unwrap();
        let target = d.path().join("debug.zip");
        create_debug_archive(
            &target,
            &ArchiveInput {
                config_file: &cfg,
                journals: vec![journal],
            },
        )
        .unwrap();
        let mut z = zip::ZipArchive::new(File::open(&target).unwrap()).unwrap();
        let names: Vec<String> = (0..z.len())
            .map(|i| z.by_index(i).unwrap().name().unwrap().into_owned())
            .collect();
        assert!(names.contains(&"ncsyncd.cfg".to_owned()), "{names:?}");
        assert!(
            names.contains(&"journals/0/.sync_abc.db".to_owned()),
            "{names:?}"
        );
        assert!(
            names.contains(&"journals/0/.sync_abc.db-wal".to_owned()),
            "{names:?}"
        );
        assert!(!names.iter().any(|n| n.ends_with("-shm")), "{names:?}");
        assert!(names.contains(&"__nextcloud_client_buildinfo.txt".to_owned()));
    }
}
