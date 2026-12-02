//! Explorer's context menu entries (also those of installed programs, like
//! "Edit with Notepad++"), shown right in Platzwart's context menus.
//!
//! Reading Explorer's menu loads shell extensions and takes from a few
//! hundred milliseconds up to seconds the first time, so it happens on a
//! thread of its own: prepared as soon as the selection changes, so that it
//! is usually ready when the context menu opens. The menu handlers live on
//! that thread, and the entries run there too.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use gpui_kit::component::h_flex;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::{App, Global, ParentElement as _, SharedString, Styled as _, Window, img, rems};
use platzwart_shell::{MenuEntry, ShellMenu};

use crate::icons;

/// Whether the platform has such a menu.
pub const SUPPORTED: bool = cfg!(windows);

/// How long an opening context menu waits for entries not ready yet.
const WAIT: Duration = Duration::from_millis(1200);
/// Menus kept, for the last few selections.
const KEEP: usize = 4;

enum Request {
    Prepare(Vec<PathBuf>),
    Run { paths: Vec<PathBuf>, id: u32, window: isize },
}

/// The entries read for some paths (`None`: they could not be read).
type Entries = (Vec<PathBuf>, Option<Arc<Vec<MenuEntry>>>);

#[derive(Default)]
struct Ready {
    /// The menus prepared last.
    menus: Vec<Entries>,
}

struct Menus {
    requests: Sender<Request>,
    ready: Arc<(Mutex<Ready>, Condvar)>,
}

impl Global for Menus {}

fn menus(cx: &mut App) -> &Menus {
    if !cx.has_global::<Menus>() {
        let (requests, receiver) = mpsc::channel();
        let ready = Arc::new((Mutex::new(Ready::default()), Condvar::new()));
        let shared = ready.clone();
        let _ = std::thread::Builder::new().name("explorer-menu".into()).spawn(move || worker(receiver, shared));
        cx.set_global(Menus { requests, ready });
    }
    cx.global::<Menus>()
}

/// Starts reading the menu for `paths` (the selection), if not done already.
pub fn prepare(paths: Vec<PathBuf>, cx: &mut App) {
    if !SUPPORTED || paths.is_empty() {
        return;
    }
    let menus = menus(cx);
    let known = menus.ready.0.lock().is_ok_and(|r| r.menus.iter().any(|(p, _)| *p == paths));
    if !known {
        let _ = menus.requests.send(Request::Prepare(paths));
    }
}

/// The entries for `paths`: right away if prepared, else after waiting a
/// moment; `None` if they could not be read (in time).
fn entries(paths: &[PathBuf], cx: &mut App) -> Option<Arc<Vec<MenuEntry>>> {
    prepare(paths.to_vec(), cx);
    let (lock, ready) = &*menus(cx).ready;
    let guard = lock.lock().ok()?;
    let (guard, _) = ready
        .wait_timeout_while(guard, WAIT, |r| !r.menus.iter().any(|(p, _)| p == paths))
        .ok()?;
    guard.menus.iter().find(|(p, _)| p == paths).and_then(|(_, entries)| entries.clone())
}

/// Explorer's entries for `paths` as menu items (separators included), to
/// be shown right in a context menu; empty where there is no such menu.
pub fn items(paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) -> Vec<PopupMenuItem> {
    if !SUPPORTED || paths.is_empty() {
        return Vec::new();
    }
    let Some(entries) = entries(&paths, cx) else {
        return vec![PopupMenuItem::new(tr!("Explorer menu is still loading …")).disabled(true)];
    };
    let owner = window_handle(window);
    let paths = Rc::new(paths);
    to_items(&entries, &paths, owner, window, cx)
}

fn to_items(entries: &[MenuEntry], paths: &Rc<Vec<PathBuf>>, owner: isize, window: &mut Window, cx: &mut App) -> Vec<PopupMenuItem> {
    entries
        .iter()
        .map(|entry| match entry {
            MenuEntry::Separator => PopupMenuItem::separator(),
            MenuEntry::Item { id, label, icon, enabled } => {
                let (paths, id) = (paths.clone(), *id);
                let item = match icon {
                    // Windows' own picture, put into the column of the symbols.
                    Some(icon) => {
                        let (image, label) = (icons::to_image(icon.clone()), SharedString::from(label.clone()));
                        PopupMenuItem::element(move |_, _| {
                            h_flex()
                                .gap_x_1()
                                .child(img(image.clone()).size(rems(0.75)).ml(rems(-1.0)).flex_shrink_0())
                                .child(label.clone())
                        })
                    }
                    None => PopupMenuItem::new(label.clone()),
                };
                item.disabled(!enabled).on_click(move |_, _, cx| {
                    let _ = menus(cx).requests.send(Request::Run { paths: paths.to_vec(), id, window: owner });
                })
            }
            MenuEntry::Submenu { label, entries, .. } => {
                let (entries, paths) = (entries.clone(), paths.clone());
                let menu = PopupMenu::build(window, cx, move |menu, window, cx| {
                    to_items(&entries, &paths, owner, window, cx).into_iter().fold(menu, |menu, item| {
                        if matches!(item, PopupMenuItem::Separator) { menu.separator() } else { menu.item(item) }
                    })
                });
                PopupMenuItem::submenu(label.clone(), menu)
            }
        })
        .collect()
}

/// The native handle of `window` (an `HWND` on Windows), for dialogs the
/// entries open; 0 if there is none.
pub fn window_handle(window: &Window) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    // The trait's method, not gpui's own `window_handle`.
    match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
        _ => 0,
    }
}

/// The thread that owns the menus: reads them, runs entries, and handles the
/// window messages shell extensions may rely on meanwhile.
fn worker(requests: Receiver<Request>, ready: Arc<(Mutex<Ready>, Condvar)>) {
    let mut menus: Vec<(Vec<PathBuf>, ShellMenu)> = Vec::new();
    loop {
        pump_messages();
        let request = match requests.recv_timeout(Duration::from_millis(20)) {
            Ok(request) => request,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        // Of several selections in a row only the last ones count (the
        // selection and the folder shown).
        let mut pending = vec![request];
        pending.extend(requests.try_iter());
        let wanted: Vec<usize> =
            pending.iter().enumerate().filter(|(_, r)| matches!(r, Request::Prepare(_))).map(|(ix, _)| ix).rev().take(2).collect();
        for (ix, request) in pending.into_iter().enumerate() {
            match request {
                Request::Prepare(paths) if wanted.contains(&ix) => {
                    if menus.iter().any(|(p, _)| *p == paths) {
                        continue;
                    }
                    let menu = ShellMenu::new(&paths, 0).ok();
                    let entries = menu.as_ref().map(|m| Arc::new(m.entries().to_vec()));
                    if let Some(menu) = menu {
                        menus.push((paths.clone(), menu));
                        if menus.len() > KEEP {
                            menus.remove(0);
                        }
                    }
                    let (lock, changed) = &*ready;
                    if let Ok(mut r) = lock.lock() {
                        r.menus.retain(|(p, _)| *p != paths);
                        r.menus.push((paths, entries));
                        if r.menus.len() > KEEP {
                            r.menus.remove(0);
                        }
                    }
                    changed.notify_all();
                }
                Request::Prepare(_) => {}
                Request::Run { paths, id, window } => {
                    if let Some((_, menu)) = menus.iter().find(|(p, _)| *p == paths) {
                        let _ = menu.invoke(id, window);
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
fn pump_messages() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};
    // SAFETY: a plain message loop step for this thread's windows.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(not(windows))]
fn pump_messages() {}
