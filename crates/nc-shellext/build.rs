// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Embeds the custom state icons in `nc_shellext.dll` (the `.rc` of
//! `src/libsync/vfs/cfapi/shellext/CMakeLists.txt`): `IDI_ICON1` locked and
//! `IDI_ICON2` shared, so that `ExtractIcon(dll, 0)` and `(dll, 1)` are
//! them, the state values of the protocol.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let locked = "icons/0-locked.ico";
        let shared = "icons/1-shared.ico";
        println!("cargo:rerun-if-changed={locked}");
        println!("cargo:rerun-if-changed={shared}");
        winresource::WindowsResource::new()
            .set_icon_with_id(locked, "1")
            .set_icon_with_id(shared, "2")
            .set("FileDescription", "nc-client shell extensions")
            .set("ProductName", "nc-client")
            .compile()
            .expect("compile the Windows resources");
    }
}
