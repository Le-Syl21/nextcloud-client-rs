// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later
#![cfg(windows)]

//! rust_only: the Explorer context menu handler of `nc_shellext.dll`
//! (upstream's `NCContextMenu`) as Explorer drives it: `DllRegisterServer`
//! writes the user's keys, the handler is created in process, initialized
//! with the data object of a selected file, fills the menu from a fake
//! client on `\\.\pipe\nc-client-<USERNAME>` and sends the chosen command.

use std::io::{BufRead, BufReader, Write};
use std::sync::mpsc;

use nc_shellext::context_menu::{CONTEXT_MENU_CLSID, CONTEXT_MENU_REGKEY_NAME, default_pipe_path};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IDataObject,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Shell::{
    BHID_DataObject, CMINVOKECOMMANDINFO, IContextMenu, IShellExtInit, IShellItem,
    SHCreateItemFromParsingName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GetMenuItemCount, GetMenuItemInfoW, HMENU, MENUITEMINFOW,
    MFS_DISABLED, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU,
};
use windows::core::{GUID, HSTRING, Interface as _, PCSTR, PWSTR, s};

fn guid(text: &str) -> GUID {
    GUID::from_u128(u128::from_str_radix(&text.replace(['{', '}', '-'], ""), 16).unwrap())
}

/// The DLL next to the test (as `rust_only_com.rs` finds it) or
/// `NC_SHELLEXT_DLL`.
fn dll() -> std::path::PathBuf {
    if let Some(p) = std::env::var_os("NC_SHELLEXT_DLL") {
        return p.into();
    }
    let exe = std::env::current_exe().unwrap();
    let found = exe
        .ancestors()
        .skip(1)
        .flat_map(|d| {
            [
                d.join(nc_shellext::DLL_NAME),
                d.join("deps").join(nc_shellext::DLL_NAME),
            ]
        })
        .find(|p| p.is_file());
    if let Some(found) = found {
        return found;
    }
    // Not built (only the rlib was needed): build it into a target
    // directory of its own, as rust_only_com.rs does, so the nested Cargo
    // does not wait on the lock the running `cargo test` holds.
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

/// The fake client: the socket API lines of `NCClientInterface`.
fn serve(seen: mpsc::Sender<String>) {
    use interprocess::local_socket::traits::ListenerExt as _;
    use interprocess::local_socket::{GenericNamespaced, ListenerOptions, ToNsName as _};
    let user = std::env::var("USERNAME").unwrap();
    let pipe = default_pipe_path(&user);
    let name = pipe
        .trim_start_matches(r"\\.\pipe\")
        .to_owned()
        .to_ns_name::<GenericNamespaced>()
        .unwrap();
    let listener = ListenerOptions::new().name(name).create_sync().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let seen = seen.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream);
                let _ = reader
                    .get_mut()
                    .write_all(b"REGISTER_PATH:C:/Users/u/Nextcloud\n");
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                    let l = line.trim_end().to_owned();
                    line.clear();
                    let _ = seen.send(l.clone());
                    let answer = if l.starts_with("GET_STRINGS:") {
                        "GET_STRINGS:BEGIN\nSTRING:CONTEXT_MENU_TITLE:nc-client\nGET_STRINGS:END\n"
                    } else if l.starts_with("GET_MENU_ITEMS:") {
                        "GET_MENU_ITEMS:BEGIN\n\
                         MENU_ITEM:ACTIVITY::Activity\n\
                         MENU_ITEM:DISABLED:d:Resharing this file is not allowed\n\
                         MENU_ITEM:SHARE::Share options\n\
                         GET_MENU_ITEMS:END\n"
                    } else {
                        continue;
                    };
                    let _ = reader.get_mut().write_all(answer.as_bytes());
                }
            });
        }
    });
}

/// The text and the disabled state of `menu`'s item at `index`.
fn item(menu: HMENU, index: u32) -> (String, bool, HMENU) {
    let mut buffer = [0u16; 256];
    let mut info = MENUITEMINFOW {
        cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_STRING | MIIM_STATE | MIIM_SUBMENU,
        dwTypeData: PWSTR(buffer.as_mut_ptr()),
        cch: buffer.len() as u32,
        ..Default::default()
    };
    // SAFETY: `info` points at `buffer` for `cch` characters.
    unsafe { GetMenuItemInfoW(menu, index, true, &mut info) }.unwrap();
    (
        String::from_utf16_lossy(&buffer[..info.cch as usize]),
        info.fState.0 & MFS_DISABLED.0 != 0,
        info.hSubMenu,
    )
}

#[test]
fn rust_only_context_menu_in_explorer_s_way() {
    let dll = dll().canonicalize().unwrap();
    let dll_text = dll.to_string_lossy().trim_start_matches(r"\\?\").to_owned();
    // DllRegisterServer, as regsvr32 or the installer
    // SAFETY: loads our DLL; the export has the `DllRegisterServer` type.
    unsafe {
        let module: HMODULE = LoadLibraryW(&HSTRING::from(&dll_text)).unwrap();
        let register = GetProcAddress(module, s!("DllRegisterServer")).unwrap();
        let register: extern "system" fn() -> windows::core::HRESULT =
            std::mem::transmute(register);
        register().ok().unwrap();
    }
    let hkcu = windows_registry::CURRENT_USER;
    let server = hkcu
        .open(format!(
            r"Software\Classes\CLSID\{CONTEXT_MENU_CLSID}\InprocServer32"
        ))
        .unwrap();
    assert_eq!(server.get_string("").unwrap(), dll_text);
    assert_eq!(server.get_string("ThreadingModel").unwrap(), "Apartment");
    let handler = hkcu
        .open(format!(
            r"Software\Classes\AllFileSystemObjects\shellex\ContextMenuHandlers\{CONTEXT_MENU_REGKEY_NAME}"
        ))
        .unwrap();
    assert_eq!(handler.get_string("").unwrap(), CONTEXT_MENU_CLSID);

    let (tx, rx) = mpsc::channel();
    serve(tx);
    // SAFETY: once, on this thread.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
        .ok()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    // Explorer hands the handler the long form of the path: on a runner
    // whose %TEMP% is an 8.3 name (C:\Users\RUNNER~1) compare with that.
    let long = std::fs::canonicalize(dir.path()).unwrap();
    let long = long
        .to_str()
        .unwrap()
        .strip_prefix(r"\\?\")
        .map(std::path::PathBuf::from)
        .unwrap_or(long.clone());
    let file = long.join("report.txt");
    std::fs::write(&file, b"x").unwrap();
    let file_text = file.to_string_lossy().into_owned();
    // SAFETY: COM is initialized; the class is registered; the menu and
    // the items stay valid for the calls that use them.
    unsafe {
        let menu: IContextMenu =
            CoCreateInstance(&guid(CONTEXT_MENU_CLSID), None, CLSCTX_INPROC_SERVER).unwrap();
        let item_of_file: IShellItem =
            SHCreateItemFromParsingName(&HSTRING::from(&file_text), None).unwrap();
        let data: IDataObject = item_of_file.BindToHandler(None, &BHID_DataObject).unwrap();
        menu.cast::<IShellExtInit>()
            .unwrap()
            .Initialize(None, &data, Default::default())
            .unwrap();
        let popup = CreatePopupMenu().unwrap();
        let added = menu.QueryContextMenu(popup, 0, 100, 200, 0);
        // the offset of the largest identifier plus one: three entries
        assert_eq!(added.0, 3);
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap(),
            "GET_STRINGS:CONTEXT_MENU_TITLE"
        );
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap(),
            format!("GET_MENU_ITEMS:{file_text}")
        );
        // separator, the client's submenu, separator
        assert_eq!(GetMenuItemCount(Some(popup)), 3);
        let (title, _, submenu) = item(popup, 1);
        assert_eq!(title, "nc-client");
        assert_eq!(GetMenuItemCount(Some(submenu)), 3);
        assert_eq!(item(submenu, 0).0, "Activity");
        assert_eq!(
            item(submenu, 1),
            (
                "Resharing this file is not allowed".to_owned(),
                true,
                HMENU::default()
            )
        );
        assert_eq!(item(submenu, 2).0, "Share options");
        assert!(!item(submenu, 2).1);
        // "Share options": the third identifier
        let invoke = CMINVOKECOMMANDINFO {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
            lpVerb: PCSTR(2 as *const u8),
            ..Default::default()
        };
        menu.InvokeCommand(&invoke).unwrap();
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap(),
            format!("SHARE:{file_text}")
        );
        let _ = DestroyMenu(popup);
    }

    // DllUnregisterServer
    // SAFETY: as above.
    unsafe {
        let module = LoadLibraryW(&HSTRING::from(&dll_text)).unwrap();
        let unregister = GetProcAddress(module, s!("DllUnregisterServer")).unwrap();
        let unregister: extern "system" fn() -> windows::core::HRESULT =
            std::mem::transmute(unregister);
        unregister().ok().unwrap();
    }
    assert!(
        hkcu.open(format!(r"Software\Classes\CLSID\{CONTEXT_MENU_CLSID}"))
            .is_err()
    );
}
