// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! What a lock file needs to know about the machine and its processes
//! (`QLockFile`: the host name and whether the owner is still running).

/// The host name of the machine (empty when it cannot be read).
pub fn hostname() -> String {
    #[cfg(unix)]
    {
        rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned()
    }
    #[cfg(windows)]
    {
        crate::windows::computer_name()
    }
}

/// Whether the process `pid` exists (it may be another user's).
pub fn process_is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Some(pid) = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        else {
            return false;
        };
        // Signal 0 only checks: "no permission" still means it exists.
        match rustix::process::test_kill_process(pid) {
            Ok(()) => true,
            Err(e) => e == rustix::io::Errno::PERM,
        }
    }
    #[cfg(windows)]
    {
        crate::windows::process_is_alive(pid)
    }
}

/// `Utility::ProcessInfosForOpenFile`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessInfosForOpenFile {
    pub process_id: u32,
    pub process_name: String,
}

/// `Utility::queryProcessInfosKeepingFileOpen`: the processes that keep
/// `file_path` open. Only Windows can tell (the Restart Manager); upstream's
/// Unix and macOS versions answer an empty list, and so do these.
pub fn query_process_infos_keeping_file_open(file_path: &str) -> Vec<ProcessInfosForOpenFile> {
    #[cfg(windows)]
    {
        crate::windows::query_process_infos_keeping_file_open(file_path)
            .into_iter()
            .map(|(process_id, process_name)| ProcessInfosForOpenFile {
                process_id,
                process_name,
            })
            .collect()
    }
    #[cfg(not(windows))]
    {
        let _ = file_path;
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_process_is_alive() {
        assert!(process_is_alive(std::process::id()));
        assert!(!hostname().is_empty());
    }

    #[test]
    fn finished_child_is_gone() {
        let mut child = std::process::Command::new(if cfg!(windows) { "cmd" } else { "true" })
            .args(if cfg!(windows) {
                vec!["/C", "exit"]
            } else {
                vec![]
            })
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(!process_is_alive(pid));
    }

    /// Upstream has no test for it; the Restart Manager lists this very
    /// process once it holds the file open. Elsewhere the list is empty.
    #[test]
    fn processes_keeping_a_file_open() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("open.pdf");
        std::fs::write(&path, b"%PDF").unwrap();
        let path = path.to_string_lossy().into_owned();
        let held = std::fs::File::open(&path).unwrap();
        let found = query_process_infos_keeping_file_open(&path);
        if cfg!(windows) {
            let me = found
                .iter()
                .find(|p| p.process_id == std::process::id())
                .unwrap_or_else(|| panic!("{found:?}"));
            assert!(me.process_name.to_lowercase().ends_with(".exe"), "{me:?}");
        } else {
            assert!(found.is_empty());
        }
        drop(held);
    }
}
