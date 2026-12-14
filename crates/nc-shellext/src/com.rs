// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The COM side of `nc_shellext.dll`: `dllmain.cpp`,
//! `cfapishellintegrationclassfactory.cpp`, `customstateprovider.cpp`,
//! `thumbnailprovider.cpp` and the IPC clients (v35.0.5).

use std::collections::HashMap;
use std::ffi::c_void;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicIsize, AtomicPtr, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use windows::Storage::Provider::{
    IStorageProviderItemPropertySource, IStorageProviderItemPropertySource_Impl,
    StorageProviderItemProperty,
};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_INVALIDARG, E_POINTER, HMODULE,
    S_FALSE, S_OK,
};
use windows::Win32::Graphics::Gdi::HBITMAP;
use windows::Win32::Graphics::GdiPlus::{
    GdipCreateBitmapFromStream, GdipCreateHBITMAPFromBitmap, GdipDisposeImage,
    GdipGetImagePixelFormat, GdiplusShutdown, GdiplusStartup, GdiplusStartupInput, GpBitmap,
    GpImage, Ok as GDIP_OK,
};
use windows::Win32::System::Com::{CoTaskMemFree, IClassFactory, IClassFactory_Impl};
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{CF_HDROP, ReleaseStgMedium};
use windows::Win32::System::Registry::HKEY;
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_DEFAULTONLY, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, DragQueryFileW, GCS_VERBW, HDROP,
    IContextMenu, IContextMenu_Impl, IShellExtInit, IShellExtInit_Impl,
};
use windows::Win32::UI::Shell::{
    ExtractIconW, IInitializeWithItem, IInitializeWithItem_Impl, IShellItem, IThumbnailProvider,
    IThumbnailProvider_Impl, SHCreateMemStream, SIGDN_FILESYSPATH, WTS_ALPHATYPE, WTSAT_ARGB,
    WTSAT_RGB, WTSAT_UNKNOWN,
};
use windows::Win32::UI::WindowsAndMessaging::DestroyIcon;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateMenu, HMENU, InsertMenuItemW, MENUITEMINFOW, MFS_DISABLED, MFS_ENABLED, MFT_SEPARATOR,
    MFT_STRING, MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU, MIIM_TYPE,
};
use windows::core::{BOOL, GUID, HRESULT, HSTRING, IUnknown, Interface, PCWSTR, Ref, implement};
use windows::core::{PSTR, PWSTR};
use windows_collections::IIterable;

use crate::protocol;

/// `dllReferenceCount` + `dllObjectsCount`: live objects and server locks.
static OBJECTS: AtomicIsize = AtomicIsize::new(0);
/// `instanceHandle`.
static MODULE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// "we don't want to block the Explorer for too long (default is 30K, so
/// we'd keep it at 10K)".
const SOCKET_TIMEOUT: Duration = Duration::from_secs(10);

/// Counts an object for [`DllCanUnloadNow`] while it lives.
struct Counted;

impl Counted {
    fn new() -> Self {
        OBJECTS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        OBJECTS.fetch_sub(1, Ordering::SeqCst);
    }
}

fn clsid(text: &str) -> GUID {
    GUID::from_u128(u128::from_str_radix(&text.replace(['{', '}', '-'], ""), 16).unwrap_or(0))
}

/// The DLL's own path (`GetModuleFileName(instanceHandle)`).
fn dll_path() -> String {
    let module = HMODULE(MODULE.load(Ordering::SeqCst));
    let mut buffer = vec![0u16; 32_768];
    // SAFETY: the buffer is writable for its length; a null module is this
    // process's executable, which the `.dll` check below rejects.
    let n = unsafe { GetModuleFileNameW(Some(module), &mut buffer) } as usize;
    String::from_utf16_lossy(&buffer[..n.min(buffer.len())])
}

/// One exchange with the engine's server, at most [`SOCKET_TIMEOUT`] (the
/// worker is left behind on a timeout; it ends when the pipe does).
fn ask(request: Vec<u8>) -> Vec<u8> {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("nc-shellext-ipc".to_owned())
        .spawn(move || {
            let _ = tx.send(exchange(&request));
        });
    if spawned.is_err() {
        return Vec::new();
    }
    rx.recv_timeout(SOCKET_TIMEOUT).unwrap_or_default()
}

/// The string SID of the user (`retrieveWindowsSid`): the surrogate's
/// environment may not name the user (`USERNAME` is the machine account
/// when the activation comes from a service logon), its token does.
fn user_sid() -> Option<String> {
    use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TOKEN_USER, TokenUser};
    use windows::core::PWSTR;
    // GetCurrentThreadEffectiveToken()
    let token = HANDLE(-6isize as *mut c_void);
    let mut size = 0u32;
    // SAFETY: a size query: no buffer, `size` outlives the call.
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut size) };
    // `u64` units keep the `TOKEN_USER` aligned.
    let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
    // SAFETY: `buffer` holds at least `size` bytes.
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size,
            &mut size,
        )
    }
    .ok()?;
    // SAFETY: the call above filled `buffer` with a `TOKEN_USER`, aligned.
    let user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
    let mut text = PWSTR::null();
    // SAFETY: the SID lives in `buffer`; `text` is freed below.
    unsafe { ConvertSidToStringSidW(user.User.Sid, &mut text) }.ok()?;
    // SAFETY: a NUL-terminated string from the call above.
    let sid = unsafe { text.to_string() }.ok();
    // SAFETY: allocated with LocalAlloc by ConvertSidToStringSidW, once.
    let _ = unsafe { LocalFree(Some(HLOCAL(text.0.cast()))) };
    sid
}

fn exchange(request: &[u8]) -> Vec<u8> {
    let Some(user) = user_sid() else {
        return Vec::new();
    };
    let pipe = protocol::pipe_path(crate::APPLICATION, &user);
    let deadline = Instant::now() + SOCKET_TIMEOUT;
    let mut stream = loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&pipe)
        {
            Ok(s) => break s,
            // ERROR_PIPE_BUSY: every instance is taken, the server makes
            // another as it accepts.
            Err(e) if e.raw_os_error() == Some(231) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Vec::new(),
        }
    };
    protocol::exchange(&mut stream, request).unwrap_or_default()
}

// ---- custom states ----

/// `CustomStateProvider` (`IStorageProviderItemPropertySource`): the
/// locked and shared icons of a file.
#[implement(IStorageProviderItemPropertySource)]
struct CustomStateProvider {
    _counted: Counted,
}

/// `_stateIconsAvailibility`: whether the DLL has the icon of a state.
static ICONS: Mutex<Option<HashMap<i64, bool>>> = Mutex::new(None);

fn icon_available(dll: &str, state: i64) -> bool {
    let mut icons = ICONS.lock().unwrap_or_else(|e| e.into_inner());
    let icons = icons.get_or_insert_with(HashMap::new);
    *icons.entry(state).or_insert_with(|| {
        let Ok(index) = u32::try_from(state) else {
            return false;
        };
        let wide = HSTRING::from(dll);
        // SAFETY: `wide` is a NUL-terminated path that outlives the call;
        // the icon returned is ours to destroy.
        let icon = unsafe { ExtractIconW(None, PCWSTR(wide.as_ptr()), index) };
        if icon.is_invalid() || icon.0 as usize == 1 {
            return false;
        }
        // SAFETY: `icon` was just extracted and is not used after this.
        let _ = unsafe { DestroyIcon(icon) };
        true
    })
}

impl IStorageProviderItemPropertySource_Impl for CustomStateProvider_Impl {
    fn GetItemProperties(
        &self,
        item_path: &HSTRING,
    ) -> windows::core::Result<IIterable<StorageProviderItemProperty>> {
        let mut properties: Vec<Option<StorageProviderItemProperty>> = Vec::new();
        let dll = dll_path();
        let path = item_path.to_string_lossy();
        if dll.to_ascii_lowercase().ends_with(".dll") && protocol::is_item_path_valid(&path) {
            let reply = ask(protocol::custom_states_request(&path));
            for state in protocol::parse_custom_states(&reply) {
                if state < 0 || !icon_available(&dll, state) {
                    continue;
                }
                let property = StorageProviderItemProperty::new()?;
                property.SetId(state as i32)?;
                property.SetValue(&HSTRING::from(format!("Value{state}")))?;
                property.SetIconResource(&HSTRING::from(format!("{dll},{state}")))?;
                properties.push(Some(property));
            }
        }
        Ok(IIterable::from(properties))
    }
}

// ---- thumbnails ----

/// `ThumbnailProvider` (`IInitializeWithItem`, `IThumbnailProvider`): the
/// server's preview of a file.
#[implement(IInitializeWithItem, IThumbnailProvider)]
struct ThumbnailProvider {
    path: Mutex<String>,
    _counted: Counted,
}

impl IInitializeWithItem_Impl for ThumbnailProvider_Impl {
    fn Initialize(&self, item: Ref<IShellItem>, _mode: u32) -> windows::core::Result<()> {
        let item = item.ok()?;
        // SAFETY: a valid shell item; the returned string is ours to free.
        let name = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH)? };
        // SAFETY: `name` is a NUL-terminated string from the call above.
        let path = unsafe { name.to_string() }.unwrap_or_default();
        // SAFETY: allocated by the shell with the COM allocator, freed once.
        unsafe { CoTaskMemFree(Some(name.0 as *const c_void)) };
        *self.path.lock().unwrap_or_else(|e| e.into_inner()) = path;
        Ok(())
    }
}

/// `hBitmapAndAlphaTypeFromData`: decodes an image with GDI+.
fn bitmap_of(data: &[u8]) -> Option<(HBITMAP, WTS_ALPHATYPE)> {
    if data.is_empty() {
        return None;
    }
    let mut token = 0usize;
    let input = GdiplusStartupInput {
        GdiplusVersion: 1,
        ..Default::default()
    };
    // SAFETY: valid out-pointer and input; shut down below on every path.
    if unsafe { GdiplusStartup(&mut token, &input, std::ptr::null_mut()) } != GDIP_OK {
        return None;
    }
    let result = (|| {
        // SAFETY: the stream copies `data`.
        let stream = unsafe { SHCreateMemStream(Some(data)) }?;
        let mut bitmap: *mut GpBitmap = std::ptr::null_mut();
        // SAFETY: valid stream and out-pointer.
        if unsafe { GdipCreateBitmapFromStream(&stream, &mut bitmap) } != GDIP_OK
            || bitmap.is_null()
        {
            return None;
        }
        let mut format = 0i32;
        let mut hbitmap = HBITMAP::default();
        // SAFETY: `bitmap` is the live bitmap created above, disposed once
        // after these calls; a GpBitmap is a GpImage.
        let ok = unsafe {
            GdipGetImagePixelFormat(bitmap as *mut GpImage, &mut format);
            let ok = GdipCreateHBITMAPFromBitmap(bitmap, &mut hbitmap, 0) == GDIP_OK;
            GdipDisposeImage(bitmap as *mut GpImage);
            ok
        };
        // PixelFormatAlpha
        let alpha = format & 0x0004_0000 != 0;
        ok.then_some((hbitmap, if alpha { WTSAT_ARGB } else { WTSAT_RGB }))
    })();
    // SAFETY: the token of the successful startup above.
    unsafe { GdiplusShutdown(token) };
    result
}

impl IThumbnailProvider_Impl for ThumbnailProvider_Impl {
    fn GetThumbnail(
        &self,
        cx: u32,
        bitmap: *mut HBITMAP,
        alpha: *mut WTS_ALPHATYPE,
    ) -> windows::core::Result<()> {
        if bitmap.is_null() || alpha.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: both out-pointers were checked non-null; the caller owns
        // them for the call.
        unsafe {
            *bitmap = HBITMAP::default();
            *alpha = WTSAT_UNKNOWN;
        }
        let path = self.path.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let data = protocol::parse_thumbnail(&ask(protocol::thumbnail_request(&path, cx, cx)));
        let (b, a) = bitmap_of(&data).ok_or(windows::core::Error::from(E_FAIL))?;
        // SAFETY: as above.
        unsafe {
            *bitmap = b;
            *alpha = a;
        }
        Ok(())
    }
}

// ---- context menu (NCContextMenu.cpp, NCClientInterface.cpp) ----

/// `CMIC_MASK_UNICODE`.
const CMIC_MASK_UNICODE: u32 = 0x0000_4000;
/// `PIPE_TIMEOUT`: how long `WaitNamedPipe` waits for a free instance.
const PIPE_TIMEOUT: Duration = Duration::from_secs(5);
/// No answer after 20 × 50 ms: the client is not there.
const NO_REPLY_TIMEOUT: Duration = Duration::from_millis(20 * 50);
/// An answer that started gets 200 × 50 ms.
const REPLY_TIMEOUT: Duration = Duration::from_millis(200 * 50);

/// The user of the pipe name (`getUserName()`).
fn user_name() -> String {
    std::env::var("USERNAME").unwrap_or_default()
}

/// Connects to the client's socket API pipe, waiting up to
/// [`PIPE_TIMEOUT`] for a free instance (`WaitNamedPipe` + `Connect`).
fn connect_pipe() -> Option<std::fs::File> {
    let pipe = crate::context_menu::default_pipe_path(&user_name());
    let deadline = Instant::now() + PIPE_TIMEOUT;
    loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&pipe)
        {
            Ok(f) => return Some(f),
            // ERROR_PIPE_BUSY
            Err(e) if e.raw_os_error() == Some(231) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

/// `NCClientInterface::FetchInfo`.
fn fetch_info(files: &[String]) -> crate::context_menu::ContextMenuInfo {
    use crate::context_menu::{ContextMenuInfo, Line, fetch_request, read_line};
    use std::io::{BufRead, BufReader, Write};
    let mut info = ContextMenuInfo::default();
    let Some(mut pipe) = connect_pipe() else {
        return info;
    };
    if pipe.write_all(fetch_request(files).as_bytes()).is_err() {
        return info;
    }
    // the reads block: a worker reads, this thread waits with the
    // upstream timeouts (the worker ends when the pipe closes)
    let (tx, rx) = mpsc::channel::<String>();
    let spawned = std::thread::Builder::new()
        .name("nc-shellext-menu".to_owned())
        .spawn(move || {
            for line in BufReader::new(pipe).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
    if spawned.is_err() {
        return info;
    }
    let start = Instant::now();
    let mut replied = false;
    loop {
        let limit = if replied {
            REPLY_TIMEOUT
        } else {
            NO_REPLY_TIMEOUT
        };
        let Some(left) = limit.checked_sub(start.elapsed()) else {
            break;
        };
        match rx.recv_timeout(left) {
            Ok(line) => match read_line(&mut info, &line) {
                Line::Begin => replied = true,
                Line::End => break,
                Line::Other => {}
            },
            Err(_) => break,
        }
    }
    info
}

/// `NCClientInterface::SendRequest`.
fn send_request(verb: &str, files: &[String]) {
    use std::io::Write;
    if let Some(mut pipe) = connect_pipe() {
        let _ = pipe.write_all(crate::context_menu::command_request(verb, files).as_bytes());
    }
}

/// `NCContextMenu`: the client's submenu in Explorer's classic context
/// menu.
#[implement(IShellExtInit, IContextMenu)]
struct ContextMenu {
    selected_files: Mutex<Vec<String>>,
    info: Mutex<crate::context_menu::ContextMenuInfo>,
    _counted: Counted,
}

impl IShellExtInit_Impl for ContextMenu_Impl {
    fn Initialize(
        &self,
        _folder: *const ITEMIDLIST,
        data_object: Ref<IDataObject>,
        _prog_id: HKEY,
    ) -> windows::core::Result<()> {
        let mut selected = self
            .selected_files
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        selected.clear();
        let data_object = data_object
            .ok()
            .map_err(|_| windows::core::Error::from(E_INVALIDARG))?;
        let format = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        // SAFETY: a valid FORMATETC; the medium is released below.
        if let Ok(mut medium) = unsafe { data_object.GetData(&format) } {
            // SAFETY: a CF_HDROP medium holds an HGLOBAL.
            let global = unsafe { medium.u.hGlobal };
            // SAFETY: the HGLOBAL of the medium, unlocked below.
            let drop = unsafe { GlobalLock(global) };
            if !drop.is_null() {
                let hdrop = HDROP(drop);
                // SAFETY: a count query on a locked HDROP.
                let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
                for i in 0..count {
                    // SAFETY: a length query on a locked HDROP.
                    let len = unsafe { DragQueryFileW(hdrop, i, None) } as usize;
                    let mut buffer = vec![0u16; len + 1];
                    // SAFETY: a read into a buffer of that length plus the
                    // NUL.
                    let n = unsafe { DragQueryFileW(hdrop, i, Some(&mut buffer)) } as usize;
                    if n == 0 {
                        selected.clear();
                        break;
                    }
                    selected.push(String::from_utf16_lossy(&buffer[..n]));
                }
                // SAFETY: locked above.
                let _ = unsafe { GlobalUnlock(global) };
            }
            // SAFETY: the medium GetData returned, released once.
            unsafe { ReleaseStgMedium(&mut medium) };
        }
        // any other value than S_OK hides the menu item
        if selected.is_empty() {
            Err(E_FAIL.into())
        } else {
            Ok(())
        }
    }
}

/// Inserts a separator at `index`.
fn insert_separator(menu: HMENU, index: u32) {
    let sep = MENUITEMINFOW {
        cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_TYPE,
        fType: MFT_SEPARATOR,
        ..Default::default()
    };
    // SAFETY: `sep` is a valid MENUITEMINFOW for the call.
    let _ = unsafe { InsertMenuItemW(menu, index, true, &sep) };
}

impl IContextMenu_Impl for ContextMenu_Impl {
    fn QueryContextMenu(
        &self,
        menu: HMENU,
        index_menu: u32,
        id_cmd_first: u32,
        _id_cmd_last: u32,
        flags: u32,
    ) -> HRESULT {
        // CMF_DEFAULTONLY: nothing to add
        if flags & CMF_DEFAULTONLY != 0 {
            return HRESULT(0);
        }
        let files = self
            .selected_files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut info = self.info.lock().unwrap_or_else(|e| e.into_inner());
        *info = fetch_info(&files);
        if info.menu_items.is_empty() {
            return HRESULT(0);
        }
        let mut index = index_menu;
        insert_separator(menu, index);
        index += 1;
        // SAFETY: a new menu, owned by the parent item once inserted.
        let Ok(submenu) = (unsafe { CreateMenu() }) else {
            return E_FAIL;
        };
        let mut title: Vec<u16> = info
            .context_menu_title
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let item = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_SUBMENU | MIIM_FTYPE | MIIM_STRING,
            fType: MFT_STRING,
            hSubMenu: submenu,
            dwTypeData: PWSTR(title.as_mut_ptr()),
            ..Default::default()
        };
        // SAFETY: `item` and `title` outlive the call (the menu copies the
        // string).
        if let Err(e) = unsafe { InsertMenuItemW(menu, index, true, &item) } {
            return e.code();
        }
        index += 1;
        insert_separator(menu, index);
        let mut index_submenu = 0u32;
        for entry in &info.menu_items {
            let mut text: Vec<u16> = entry.title.encode_utf16().chain(Some(0)).collect();
            let mii = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_ID | MIIM_FTYPE | MIIM_STRING | MIIM_STATE,
                fType: MFT_STRING,
                fState: if entry.disabled() {
                    MFS_DISABLED
                } else {
                    MFS_ENABLED
                },
                wID: id_cmd_first + index_submenu,
                dwTypeData: PWSTR(text.as_mut_ptr()),
                ..Default::default()
            };
            // SAFETY: as above.
            if let Err(e) = unsafe { InsertMenuItemW(submenu, index_submenu, true, &mii) } {
                return e.code();
            }
            index_submenu += 1;
        }
        // the offset of the largest command identifier plus one
        HRESULT(index_submenu as i32)
    }

    fn InvokeCommand(&self, pici: *const CMINVOKECOMMANDINFO) -> windows::core::Result<()> {
        if pici.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let info = self.info.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: COM passes a valid CMINVOKECOMMANDINFO (checked non-null).
        let base = unsafe { &*pici };
        let ex =
            (base.cbSize as usize == std::mem::size_of::<CMINVOKECOMMANDINFOEX>()).then(|| {
                // SAFETY: the size says it is the extended structure.
                unsafe { &*(pici as *const CMINVOKECOMMANDINFOEX) }
            });
        let verb_w = ex
            .filter(|e| e.fMask & CMIC_MASK_UNICODE != 0 && (e.lpVerbW.0 as usize) >> 16 != 0)
            .map(|e| e.lpVerbW);
        let command = if let Some(verb) = verb_w {
            // SAFETY: a NUL-terminated wide string (a verb, not an offset).
            let verb = unsafe { verb.to_string() }.unwrap_or_default();
            // verify that we handle the verb
            if !info.menu_items.iter().any(|i| i.command == verb) {
                return Err(E_FAIL.into());
            }
            verb
        } else if (base.lpVerb.0 as usize) >> 16 == 0 {
            // IS_INTRESOURCE: the identifier offset
            let offset = base.lpVerb.0 as usize & 0xffff;
            match info.menu_items.get(offset) {
                Some(i) => i.command.clone(),
                None => return Err(E_FAIL.into()),
            }
        } else {
            return Err(E_FAIL.into());
        };
        let files = self
            .selected_files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        send_request(&command, &files);
        Ok(())
    }

    fn GetCommandString(
        &self,
        id_cmd: usize,
        kind: u32,
        _reserved: *const u32,
        name: PSTR,
        cch_max: u32,
    ) -> windows::core::Result<()> {
        let info = self.info.lock().unwrap_or_else(|e| e.into_inner());
        match info.menu_items.get(id_cmd) {
            Some(item) if kind == GCS_VERBW && !name.is_null() && cch_max > 0 => {
                let wide: Vec<u16> = item.command.encode_utf16().collect();
                if wide.len() >= cch_max as usize {
                    return Err(STRSAFE_E_INSUFFICIENT_BUFFER.into());
                }
                // SAFETY: `name` is a wide buffer of `cch_max` characters
                // (GCS_VERBW); the copy and its NUL fit (checked above).
                unsafe {
                    let out = name.0 as *mut u16;
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), out, wide.len());
                    *out.add(wide.len()) = 0;
                }
                Ok(())
            }
            _ => Err(E_INVALIDARG.into()),
        }
    }
}

// ---- class factory and exports ----

#[derive(Clone, Copy)]
enum Kind {
    CustomState,
    Thumbnail,
    ContextMenu,
}

/// `CfApiShellIntegrationClassFactory`.
#[implement(IClassFactory)]
struct Factory {
    kind: Kind,
    _counted: Counted,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        iid: *const GUID,
        object: *mut *mut c_void,
    ) -> windows::core::Result<()> {
        if object.is_null() || iid.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: checked non-null above.
        unsafe { *object = std::ptr::null_mut() };
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let unknown: IUnknown = match self.kind {
            Kind::CustomState => CustomStateProvider {
                _counted: Counted::new(),
            }
            .into(),
            Kind::Thumbnail => ThumbnailProvider {
                path: Mutex::new(String::new()),
                _counted: Counted::new(),
            }
            .into(),
            Kind::ContextMenu => ContextMenu {
                selected_files: Mutex::new(Vec::new()),
                info: Mutex::new(Default::default()),
                _counted: Counted::new(),
            }
            .into(),
        };
        // SAFETY: `iid` and `object` are valid (checked above).
        unsafe { unknown.query(iid, object) }.ok()
    }

    fn LockServer(&self, lock: BOOL) -> windows::core::Result<()> {
        if lock.as_bool() {
            OBJECTS.fetch_add(1, Ordering::SeqCst);
        } else {
            OBJECTS.fetch_sub(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

/// `DllMain`: keeps the module handle for [`dll_path`].
#[unsafe(no_mangle)]
extern "system" fn DllMain(module: HMODULE, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        MODULE.store(module.0, Ordering::SeqCst);
    }
    BOOL(1)
}

/// `DllCanUnloadNow`.
#[unsafe(no_mangle)]
extern "system" fn DllCanUnloadNow() -> HRESULT {
    if OBJECTS.load(Ordering::SeqCst) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}

/// `DllGetClassObject`: the factory of one of our two classes.
///
/// # Safety
///
/// COM passes valid pointers (checked for null).
#[unsafe(no_mangle)]
unsafe extern "system" fn DllGetClassObject(
    class: *const GUID,
    iid: *const GUID,
    object: *mut *mut c_void,
) -> HRESULT {
    if class.is_null() || iid.is_null() || object.is_null() {
        return E_POINTER;
    }
    // SAFETY: checked non-null above.
    unsafe { *object = std::ptr::null_mut() };
    // SAFETY: checked non-null above.
    let class = unsafe { *class };
    let kind = if class == clsid(crate::CUSTOM_STATE_HANDLER_CLSID) {
        Kind::CustomState
    } else if class == clsid(crate::THUMBNAIL_HANDLER_CLSID) {
        Kind::Thumbnail
    } else if class == clsid(crate::context_menu::CONTEXT_MENU_CLSID) {
        Kind::ContextMenu
    } else {
        return CLASS_E_CLASSNOTAVAILABLE;
    };
    let factory: IClassFactory = Factory {
        kind,
        _counted: Counted::new(),
    }
    .into();
    // SAFETY: `iid` and `object` are valid (checked above).
    unsafe { factory.query(iid, object) }
}

/// `STRSAFE_E_INSUFFICIENT_BUFFER` (`strsafe.h`, not in the bindings).
const STRSAFE_E_INSUFFICIENT_BUFFER: HRESULT = HRESULT(0x8007_007A_u32 as i32);

/// A registry result as a COM one.
fn reg<T>(r: windows_registry::Result<T>) -> windows::core::Result<T> {
    r.map_err(|e| HRESULT(e.code().0).into())
}

/// `NCContextMenuRegHandler`'s keys, under the user's classes (no
/// administrator rights): the in-process server and the handler of
/// `AllFileSystemObjects`.
fn context_menu_keys(register: bool) -> windows::core::Result<()> {
    use crate::context_menu::{
        CONTEXT_MENU_CLSID, CONTEXT_MENU_DESCRIPTION, CONTEXT_MENU_FILE_TYPE,
        CONTEXT_MENU_REGKEY_NAME,
    };
    let classes = r"Software\Classes";
    let clsid_key = format!(r"{classes}\CLSID\{CONTEXT_MENU_CLSID}");
    let handler_key = format!(
        r"{classes}\{CONTEXT_MENU_FILE_TYPE}\shellex\ContextMenuHandlers\{CONTEXT_MENU_REGKEY_NAME}"
    );
    let user = windows_registry::CURRENT_USER;
    if !register {
        let _ = user.remove_tree(&clsid_key);
        let _ = user.remove_tree(&handler_key);
        return Ok(());
    }
    let dll = dll_path();
    if !dll.to_ascii_lowercase().ends_with(".dll") {
        return Err(E_FAIL.into());
    }
    let k = reg(user.create(&clsid_key))?;
    reg(k.set_string("", CONTEXT_MENU_DESCRIPTION))?;
    let server = reg(user.create(format!(r"{clsid_key}\InprocServer32")))?;
    reg(server.set_string("", &dll))?;
    reg(server.set_string("ThreadingModel", "Apartment"))?;
    reg(reg(user.create(&handler_key))?.set_string("", CONTEXT_MENU_CLSID))?;
    Ok(())
}

/// `DllRegisterServer`: registers the context menu handler for the user
/// (`regsvr32 nc_shellext.dll`, the installer).
#[unsafe(no_mangle)]
extern "system" fn DllRegisterServer() -> HRESULT {
    match context_menu_keys(true) {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    }
}

/// `DllUnregisterServer`.
#[unsafe(no_mangle)]
extern "system" fn DllUnregisterServer() -> HRESULT {
    match context_menu_keys(false) {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    }
}
