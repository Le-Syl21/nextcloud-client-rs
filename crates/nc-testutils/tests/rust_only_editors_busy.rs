// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! `ProcessDirectoryJob::queryEditorsKeepingFileBusy` (upstream has no
//! test for it): a PDF that PowerPDF keeps open is not uploaded but reported
//! as a soft error and retried later. Only Windows can list the processes
//! keeping a file open (the Restart Manager), so elsewhere the file uploads.

use nc_sync::item::Status;
use nc_testutils::{FakeFolder, FileInfo, FileModifier, ItemCompletedSpy};

/// A PowerPDF stand-in: a copy of PowerShell named `PowerPDF.exe` that holds
/// `path` open until killed.
#[cfg(windows)]
fn power_pdf_holding(path: &str, dir: &std::path::Path) -> std::process::Child {
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let exe = dir.join("PowerPDF.exe");
    std::fs::copy(
        format!(r"{system}\System32\WindowsPowerShell\v1.0\powershell.exe"),
        &exe,
    )
    .unwrap();
    let marker = dir.join("opened");
    let script = format!(
        "$f=[IO.File]::Open('{}','Open','Read','ReadWrite'); New-Item -ItemType File '{}' | Out-Null; Start-Sleep 120",
        path.replace('/', "\\"),
        marker.display()
    );
    let child = std::process::Command::new(&exe)
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    while !marker.exists() {
        assert!(
            start.elapsed().as_secs() < 60,
            "PowerPDF.exe never opened the file"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    child
}

#[test]
fn pdf_open_in_power_pdf_is_not_uploaded() {
    let mut fake_folder = FakeFolder::new(FileInfo::default());
    let complete_spy = ItemCompletedSpy::new(&mut fake_folder);
    fake_folder.local_modifier().insert("signed.pdf", 64, b'W');
    fake_folder.local_modifier().insert("other.txt", 64, b'W');

    #[cfg(windows)]
    let helper_dir = tempfile::tempdir().unwrap();
    #[cfg(windows)]
    let mut editor = power_pdf_holding(
        &format!("{}signed.pdf", fake_folder.local_path()),
        helper_dir.path(),
    );

    // the soft error fails the run where the editor is seen
    assert_eq!(fake_folder.sync_once(), !cfg!(windows));
    let pdf = complete_spy.find_item("signed.pdf");
    assert_eq!(complete_spy.find_item("other.txt").status, Status::Success);
    if cfg!(windows) {
        assert_eq!(pdf.status, Status::SoftError);
        assert_eq!(
            pdf.error_string,
            "Could not upload file, because it is open in \"PowerPDF.exe, PowerPDF.exe\"."
        );
        assert!(
            fake_folder
                .current_remote_state()
                .find("signed.pdf")
                .is_none()
        );
    } else {
        assert_eq!(pdf.status, Status::Success);
    }

    #[cfg(windows)]
    {
        // closed: the next sync uploads it
        editor.kill().unwrap();
        editor.wait().unwrap();
        complete_spy.clear();
        assert!(fake_folder.sync_once());
        assert_eq!(complete_spy.find_item("signed.pdf").status, Status::Success);
    }
    assert_eq!(
        fake_folder.current_local_state(),
        fake_folder.current_remote_state()
    );
}
