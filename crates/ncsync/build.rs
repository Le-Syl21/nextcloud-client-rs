// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Windows: `winfsp-x64.dll` (used by `ncsync mount`, through nc-mount) is
//! delay-loaded, so that ncsync starts without WinFsp installed. Same lines
//! as nc-mount's build.rs: link arguments do not pass from a library to the
//! programs that use it.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        let dll = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
            Ok("aarch64") => "winfsp-a64.dll",
            Ok("x86") => "winfsp-x86.dll",
            _ => "winfsp-x64.dll",
        };
        println!("cargo:rustc-link-lib=dylib=delayimp");
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
    }
}
