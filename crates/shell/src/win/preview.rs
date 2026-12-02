//! Explorer's preview pane: the preview handler registered for a file type
//! (PDF, Word, Excel, PowerPoint, Outlook messages, …) draws the file into a
//! child window of ours.
//!
//! Everything runs on a thread of its own, a single-threaded COM apartment
//! with a message loop: handlers (often out of process, in `prevhost.exe`)
//! may take a while, and their calls must not run inside the UI's own event
//! handling. The host window is created on that thread as a child of the
//! application's window.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::CreateSolidBrush;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CLSIDFromString, CoCreateInstance, IBindCtx, IStream, STGM_READ,
    STGM_SHARE_DENY_NONE,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
use windows::Win32::UI::Shell::{
    ASSOCF_INIT_DEFAULTTOSTAR, ASSOCSTR_SHELLEXTENSION, AssocQueryStringW, IInitializeWithItem, IPreviewHandler, IShellItem,
    SHCreateItemFromParsingName, SHCreateStreamOnFileEx,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, RegisterClassExW,
    SW_HIDE, SW_SHOWNA, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, ShowWindow, TranslateMessage, WNDCLASSEXW,
    WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_NOPARENTNOTIFY,
};
use windows::core::{Interface as _, PCWSTR, PWSTR, w};

use super::com;
use crate::PreviewStatus;

/// The shell extension point of preview handlers.
const PREVIEW_HANDLER: PCWSTR = w!("{8895b1c6-b41f-4c1c-a562-0d564250836f}");
const HOST_CLASS: PCWSTR = w!("PlatzwartPreviewHost");

enum Request {
    Show(PathBuf),
    Clear,
    Place { rect: RECT, visible: bool },
    Quit,
}

pub(crate) struct PreviewPane {
    requests: Sender<Request>,
    status: Arc<Mutex<PreviewStatus>>,
}

impl PreviewPane {
    pub(crate) fn new(parent: isize, background: u32) -> Self {
        let (requests, receiver) = mpsc::channel();
        let status = Arc::new(Mutex::new(PreviewStatus::Idle));
        let shared = status.clone();
        let _ = std::thread::Builder::new()
            .name("preview-pane".into())
            .spawn(move || worker(HWND(parent as *mut _), background, receiver, shared));
        Self { requests, status }
    }

    pub(crate) fn has_handler(path: &Path) -> bool {
        handler_of(path).is_some()
    }

    pub(crate) fn show(&self, path: &Path) {
        self.set_status(PreviewStatus::Loading);
        let _ = self.requests.send(Request::Show(path.to_path_buf()));
    }

    pub(crate) fn clear(&self) {
        self.set_status(PreviewStatus::Idle);
        let _ = self.requests.send(Request::Clear);
    }

    pub(crate) fn place(&self, rect: (i32, i32, i32, i32), visible: bool) {
        let (left, top, width, height) = rect;
        let rect = RECT { left, top, right: left + width.max(0), bottom: top + height.max(0) };
        let _ = self.requests.send(Request::Place { rect, visible });
    }

    pub(crate) fn status(&self) -> PreviewStatus {
        self.status.lock().map(|s| *s).unwrap_or(PreviewStatus::Failed)
    }

    fn set_status(&self, status: PreviewStatus) {
        if let Ok(mut s) = self.status.lock() {
            *s = status;
        }
    }
}

impl Drop for PreviewPane {
    fn drop(&mut self) {
        let _ = self.requests.send(Request::Quit);
    }
}

/// The class id of the preview handler registered for the file's type.
fn handler_of(path: &Path) -> Option<windows::core::GUID> {
    let ext = path.extension()?;
    let ext: Vec<u16> = OsStr::new(".").encode_wide().chain(ext.encode_wide()).chain([0]).collect();
    let mut buffer = [0u16; 64];
    let mut len = buffer.len() as u32;
    // SAFETY: NUL-terminated strings; `buffer` holds `len` UTF-16 units.
    unsafe {
        AssocQueryStringW(
            ASSOCF_INIT_DEFAULTTOSTAR,
            ASSOCSTR_SHELLEXTENSION,
            PCWSTR(ext.as_ptr()),
            PREVIEW_HANDLER,
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut len,
        )
        .ok()
        .ok()?;
        CLSIDFromString(PCWSTR(buffer.as_ptr())).ok()
    }
}

fn worker(parent: HWND, background: u32, requests: Receiver<Request>, status: Arc<Mutex<PreviewStatus>>) {
    com::ensure_initialized();
    let Some(host) = create_host(parent, background) else {
        if let Ok(mut s) = status.lock() {
            *s = PreviewStatus::Failed;
        }
        return;
    };
    let mut handler: Option<IPreviewHandler> = None;
    let mut rect = RECT::default();
    let mut visible = false;
    let set_status = |value: PreviewStatus| {
        if let Ok(mut s) = status.lock() {
            *s = value;
        }
    };
    loop {
        pump_messages();
        let first = match requests.recv_timeout(Duration::from_millis(10)) {
            Ok(request) => request,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => Request::Quit,
        };
        let mut pending = vec![first];
        pending.extend(requests.try_iter());
        // Of several files in a row only the last one is loaded.
        let last_show = pending.iter().rposition(|r| matches!(r, Request::Show(_) | Request::Clear));
        for (ix, request) in pending.into_iter().enumerate() {
            match request {
                Request::Quit => {
                    unload(&mut handler);
                    // SAFETY: created on this thread.
                    unsafe {
                        let _ = DestroyWindow(host);
                    }
                    return;
                }
                Request::Place { rect: new, visible: show } => {
                    if new != rect {
                        rect = new;
                        place(host, rect, handler.as_ref());
                    }
                    visible = show;
                    show_host(host, visible && handler.is_some());
                }
                Request::Clear if Some(ix) == last_show => {
                    unload(&mut handler);
                    show_host(host, false);
                }
                Request::Show(path) if Some(ix) == last_show => {
                    unload(&mut handler);
                    match load(&path, host, rect) {
                        Ok(loaded) => {
                            handler = Some(loaded);
                            set_status(PreviewStatus::Showing);
                        }
                        Err(_) => set_status(PreviewStatus::Failed),
                    }
                    show_host(host, visible && handler.is_some());
                }
                Request::Show(_) | Request::Clear => {}
            }
        }
    }
}

/// Creates, initializes and starts the handler for `path` inside `host`.
fn load(path: &Path, host: HWND, rect: RECT) -> windows::core::Result<IPreviewHandler> {
    let clsid = handler_of(path).ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_NOINTERFACE))?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: COM is initialized on this thread (STA); all strings are
    // NUL-terminated and outlive the calls; `host` is our window.
    unsafe {
        // Usually registered to run in the preview host process; else in ours.
        let handler: IPreviewHandler = CoCreateInstance(&clsid, None, CLSCTX_LOCAL_SERVER)
            .or_else(|_| CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER))?;
        if let Ok(init) = handler.cast::<IInitializeWithStream>() {
            let stream: IStream =
                SHCreateStreamOnFileEx(PCWSTR(wide.as_ptr()), (STGM_READ | STGM_SHARE_DENY_NONE).0, 0, false, None::<&IStream>)?;
            init.Initialize(&stream, STGM_READ.0)?;
        } else if let Ok(init) = handler.cast::<IInitializeWithItem>() {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>)?;
            init.Initialize(&item, STGM_READ.0)?;
        } else {
            let init = handler.cast::<IInitializeWithFile>()?;
            init.Initialize(PCWSTR(wide.as_ptr()), STGM_READ.0)?;
        }
        let inner = RECT { left: 0, top: 0, right: rect.right - rect.left, bottom: rect.bottom - rect.top };
        handler.SetWindow(host, &inner)?;
        handler.DoPreview()?;
        Ok(handler)
    }
}

fn unload(handler: &mut Option<IPreviewHandler>) {
    if let Some(handler) = handler.take() {
        // SAFETY: a handler set up by `load` on this thread.
        unsafe {
            let _ = handler.Unload();
        }
    }
}

fn place(host: HWND, rect: RECT, handler: Option<&IPreviewHandler>) {
    let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
    // SAFETY: `host` is our window; the handler was set up on this thread.
    unsafe {
        let _ = SetWindowPos(host, None, rect.left, rect.top, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
        if let Some(handler) = handler {
            let _ = handler.SetRect(&RECT { left: 0, top: 0, right: width, bottom: height });
        }
    }
}

fn show_host(host: HWND, visible: bool) {
    // SAFETY: `host` is our window.
    unsafe {
        let _ = ShowWindow(host, if visible { SW_SHOWNA } else { SW_HIDE });
    }
}

fn create_host(parent: HWND, background: u32) -> Option<HWND> {
    static REGISTER: Once = Once::new();
    // SAFETY: plain Win32 window creation on this thread; the class is
    // registered once per process with a procedure that only delegates.
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        REGISTER.call_once(|| {
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(host_procedure),
                hInstance: instance.into(),
                lpszClassName: HOST_CLASS,
                hbrBackground: CreateSolidBrush(COLORREF(background)),
                ..Default::default()
            };
            RegisterClassExW(&class);
        });
        CreateWindowExW(
            // No notifications to the parent: it belongs to another thread.
            WS_EX_NOPARENTNOTIFY,
            HOST_CLASS,
            None,
            WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            0,
            0,
            0,
            0,
            Some(parent),
            None,
            Some(instance.into()),
            None,
        )
        .ok()
    }
}

unsafe extern "system" fn host_procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: forwarded unchanged, as Windows calls it.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn pump_messages() {
    // SAFETY: a plain message loop step for this thread's windows.
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
