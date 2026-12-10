// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Embeds the icon and the version information in `nc-client.exe`: the icon
//! Explorer, the taskbar and the Start-menu shortcut show, and the name Task
//! Manager lists.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let icon = "../../contrib/windows/nc-client.ico";
        println!("cargo:rerun-if-changed={icon}");
        winresource::WindowsResource::new()
            .set_icon(icon)
            .set("FileDescription", "nc-client")
            .set("ProductName", "nc-client")
            .compile()
            .expect("compile the Windows resources");
    }
}
