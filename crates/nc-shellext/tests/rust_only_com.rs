// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later
#![cfg(windows)]

//! rust_only: `nc_shellext.dll` as Explorer uses it. Its classes are
//! registered per user like `registerShellExtension` does (the DLL next to
//! this test, or `NC_SHELLEXT_DLL`), a fake engine answers on the pipe,
//! and both providers are created in process and in the `dllhost.exe`
//! surrogate (`CLSCTX_LOCAL_SERVER`, Explorer's way).

use std::io::{Read, Write};
use std::path::PathBuf;

use nc_shellext::protocol::{self, ShellRequest};
use windows::Storage::Provider::IStorageProviderItemPropertySource;
use windows::Win32::Graphics::Gdi::{BITMAP, DeleteObject, GetObjectW, HGDIOBJ};
use windows::Win32::System::Com::{
    CLSCTX, CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance,
    CoInitializeEx,
};
use windows::Win32::UI::Shell::{
    IInitializeWithItem, IShellItem, IThumbnailProvider, SHCreateItemFromParsingName, WTSAT_ARGB,
};
use windows::core::{GUID, HSTRING};

/// A 2×1 PNG with alpha.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0xf4, 0x22, 0x7f,
    0x8a, 0x00, 0x00, 0x00, 0x11, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
    0x9f, 0xe1, 0x3f, 0x03, 0x03, 0x00, 0x16, 0xfc, 0x04, 0xfc, 0x8a, 0x1b, 0x26, 0x38, 0x00, 0x00,
    0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

fn guid(text: &str) -> GUID {
    GUID::from_u128(u128::from_str_radix(&text.replace(['{', '}', '-'], ""), 16).unwrap())
}

fn dll() -> PathBuf {
    if let Some(p) = std::env::var_os("NC_SHELLEXT_DLL") {
        return PathBuf::from(p);
    }
    // Cargo puts the test in `deps/` or `build/<crate>/<hash>/out/`
    // depending on its version, and the cdylib in the profile directory:
    // look in each ancestor and its `deps/`.
    let exe = std::env::current_exe().unwrap();
    if let Some(found) = exe
        .ancestors()
        .skip(1)
        .flat_map(|d| {
            [
                d.join(nc_shellext::DLL_NAME),
                d.join("deps").join(nc_shellext::DLL_NAME),
            ]
        })
        .find(|p| p.is_file())
    {
        return found;
    }
    // Not built (only the rlib was needed): build it into a target
    // directory of its own, so the nested Cargo does not wait on the lock
    // the running `cargo test` holds.
    let target =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/nc-shellext-dll");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = std::process::Command::new(cargo)
        .args(["build", "-p", "nc-shellext", "--lib"])
        .env("CARGO_TARGET_DIR", &target)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .status()
        .expect("cargo build -p nc-shellext");
    assert!(status.success(), "cargo build -p nc-shellext failed");
    let built = target.join("debug").join(nc_shellext::DLL_NAME);
    assert!(built.is_file(), "{} not built", built.display());
    built
}

/// `registerShellExtension`, per user.
fn register(dll: &str) {
    let hkcu = windows_registry::CURRENT_USER;
    let app = hkcu
        .create(format!(r"Software\Classes\AppID\{}", nc_shellext::APPID))
        .unwrap();
    app.set_string("", "nc-client shell extensions").unwrap();
    app.set_string("DllSurrogate", "").unwrap();
    for clsid in [
        nc_shellext::CUSTOM_STATE_HANDLER_CLSID,
        nc_shellext::THUMBNAIL_HANDLER_CLSID,
    ] {
        let class = hkcu
            .create(format!(r"Software\Classes\CLSID\{clsid}"))
            .unwrap();
        class.set_string("AppID", nc_shellext::APPID).unwrap();
        class.set_string("", "nc-client test").unwrap();
        let server = hkcu
            .create(format!(r"Software\Classes\CLSID\{clsid}\InprocServer32"))
            .unwrap();
        server.set_string("", dll).unwrap();
        server.set_string("ThreadingModel", "Apartment").unwrap();
    }
}

fn unregister() {
    let hkcu = windows_registry::CURRENT_USER;
    let _ = hkcu.remove_tree(format!(r"Software\Classes\AppID\{}", nc_shellext::APPID));
    for clsid in [
        nc_shellext::CUSTOM_STATE_HANDLER_CLSID,
        nc_shellext::THUMBNAIL_HANDLER_CLSID,
    ] {
        let _ = hkcu.remove_tree(format!(r"Software\Classes\CLSID\{clsid}"));
    }
}

/// The fake engine: "locked" in a file name is locked, "shared" shared;
/// thumbnails of `.png` files.
fn serve() {
    use interprocess::local_socket::{GenericNamespaced, ListenerOptions, ToNsName as _};
    let sid = nc_platform::cfapi::retrieve_windows_sid().unwrap();
    let name = protocol::server_name(nc_shellext::APPLICATION, &sid)
        .to_ns_name::<GenericNamespaced>()
        .unwrap();
    let listener = ListenerOptions::new().name(name).create_sync().unwrap();
    std::thread::spawn(move || {
        use interprocess::local_socket::traits::ListenerExt as _;
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut message = Vec::new();
            let mut chunk = [0u8; 4096];
            while !protocol::is_complete(&message) {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => message.extend_from_slice(&chunk[..n]),
                }
            }
            let reply = match protocol::parse_request(&message) {
                Some(ShellRequest::CustomStates { path }) => {
                    protocol::custom_states_reply(path.contains("locked"), path.contains("shared"))
                }
                Some(ShellRequest::Thumbnail { path, width, .. })
                    if path.ends_with(".png") && width > 0 =>
                {
                    protocol::thumbnail_reply(PNG)
                }
                _ => protocol::empty_reply(),
            };
            let _ = stream.write_all(&reply);
            let _ = stream.flush();
        }
    });
}

fn states(context: CLSCTX, path: &str) -> Vec<(i32, String, String)> {
    // SAFETY: COM is initialized on this thread; the class is registered.
    let source: IStorageProviderItemPropertySource = unsafe {
        CoCreateInstance(
            &guid(nc_shellext::CUSTOM_STATE_HANDLER_CLSID),
            None,
            context,
        )
    }
    .unwrap();
    source
        .GetItemProperties(&HSTRING::from(path))
        .unwrap()
        .into_iter()
        .map(|p| {
            (
                p.Id().unwrap(),
                p.Value().unwrap().to_string(),
                p.IconResource().unwrap().to_string(),
            )
        })
        .collect()
}

fn thumbnail(context: CLSCTX, path: &std::path::Path) -> Option<(i32, i32, bool)> {
    // SAFETY: COM is initialized on this thread; the class is registered;
    // the item and the bitmap are valid for the calls that use them.
    unsafe {
        let provider: IThumbnailProvider =
            CoCreateInstance(&guid(nc_shellext::THUMBNAIL_HANDLER_CLSID), None, context).unwrap();
        let item: IShellItem =
            SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).unwrap();
        provider
            .cast::<IInitializeWithItem>()
            .unwrap()
            .Initialize(&item, 0)
            .unwrap();
        let mut bitmap = Default::default();
        let mut alpha = Default::default();
        provider.GetThumbnail(64, &mut bitmap, &mut alpha).ok()?;
        let mut info = BITMAP::default();
        GetObjectW(
            HGDIOBJ(bitmap.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut info as *mut BITMAP as *mut _),
        );
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        Some((info.bmWidth, info.bmHeight, alpha == WTSAT_ARGB))
    }
}

use windows::core::Interface as _;

#[test]
fn rust_only_shell_extensions_in_process_and_in_the_surrogate() {
    let dll = dll().canonicalize().unwrap();
    let dll = dll.to_string_lossy().trim_start_matches(r"\\?\").to_owned();
    eprintln!("dll: {dll}");
    register(&dll);
    serve();
    // SAFETY: once, on this thread.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
        .ok()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    for (context, what) in [
        (CLSCTX_INPROC_SERVER, "in process"),
        (CLSCTX_LOCAL_SERVER, "surrogate"),
    ] {
        eprintln!("{what}");
        assert_eq!(
            states(context, r"C:\Users\u\Nextcloud\locked-shared.txt"),
            [
                (0, "Value0".to_owned(), format!("{dll},0")),
                (1, "Value1".to_owned(), format!("{dll},1"))
            ],
            "{what}"
        );
        assert_eq!(states(context, r"C:\Users\u\Nextcloud\shared.txt").len(), 1);
        assert!(states(context, r"C:\Users\u\Nextcloud\plain.txt").is_empty());
        // the journal is never asked about
        assert!(states(context, r"C:\Users\u\Nextcloud\.sync_locked.db").is_empty());

        let image = dir.path().join("photo.png");
        std::fs::write(&image, b"not the server's image").unwrap();
        assert_eq!(thumbnail(context, &image), Some((2, 1, true)), "{what}");
        let other = dir.path().join("notes.txt");
        std::fs::write(&other, b"text").unwrap();
        assert_eq!(thumbnail(context, &other), None, "{what}");
    }
    unregister();
}
