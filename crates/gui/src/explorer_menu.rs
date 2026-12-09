//! Explorer's context menu entries (also those of installed programs, like
//! "Edit with Notepad++"), shown right in Platzwart's context menus.
//!
//! Reading Explorer's menu loads shell extensions and takes from a few
//! hundred milliseconds up to seconds the first time, so it happens on a
//! thread of its own: prepared as soon as the selection changes, so that it
//! is usually ready when the context menu opens. If not, the menu opens at
//! once all the same, saying the entries are loading, and is built anew
//! when they come. The menu handlers live on that thread, and the entries
//! run there too.
//!
//! What the user hid (see `menu_custom`) is left out.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::{App, Context, Global, Window};
use platzwart_shell::{MenuEntry, ShellMenu};

use crate::icons;
use crate::menu_custom::{self, Entry};

/// Whether the platform has such a menu.
pub const SUPPORTED: bool = cfg!(windows);

/// How often an open menu looks whether its entries came, and how long.
const LOOK_EVERY: Duration = Duration::from_millis(30);
const LOOK_FOR: Duration = Duration::from_secs(20);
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
    ready: Arc<Mutex<Ready>>,
}

impl Global for Menus {}

fn menus(cx: &mut App) -> &Menus {
    if !cx.has_global::<Menus>() {
        let (requests, receiver) = mpsc::channel();
        let ready = Arc::new(Mutex::new(Ready::default()));
        let shared = ready.clone();
        // Tests read no menus of the system (see `pretend_read`).
        if !cfg!(test) {
            let _ = std::thread::Builder::new().name("explorer-menu".into()).spawn(move || worker(receiver, shared));
        }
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
    let known = menus.ready.lock().is_ok_and(|r| r.menus.iter().any(|(p, _)| *p == paths));
    if !known {
        let _ = menus.requests.send(Request::Prepare(paths));
    }
}

/// The entries for `paths`, if read (inside: `None` if they could not be).
fn read(ready: &Mutex<Ready>, paths: &[PathBuf]) -> Option<Option<Arc<Vec<MenuEntry>>>> {
    let ready = ready.lock().ok()?;
    ready.menus.iter().find(|(p, _)| p == paths).map(|(_, entries)| entries.clone())
}

/// Explorer's entries for `paths` as menu items (separators included), to
/// be shown right in the context menu being built in `cx`; empty where
/// there is no such menu. Not read yet: a line saying they are loading –
/// the menu opens at once – and the menu is built anew by `again` once they
/// are read.
pub fn items(
    paths: Vec<PathBuf>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    again: impl FnOnce(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> Vec<PopupMenuItem> {
    if !SUPPORTED || paths.is_empty() {
        return Vec::new();
    }
    prepare(paths.clone(), cx);
    let ready = menus(cx).ready.clone();
    match read(&ready, &paths) {
        Some(Some(entries)) => {
            let owner = window_handle(window);
            to_items(&entries, &Rc::new(paths), owner, None, window, cx)
        }
        Some(None) => Vec::new(),
        None => {
            let menu = cx.weak_entity();
            let started = Instant::now();
            cx.spawn_in(window, async move |_, cx| {
                while read(&ready, &paths).is_none() {
                    // Closed, or nothing for too long: no more looking.
                    if menu.upgrade().is_none() || started.elapsed() > LOOK_FOR {
                        return;
                    }
                    cx.background_executor().timer(LOOK_EVERY).await;
                }
                menu.update_in(cx, |menu, window, cx| menu.rebuild(window, cx, again)).ok();
            })
            .detach();
            vec![PopupMenuItem::new(tr!("Explorer menu is still loading …")).disabled(true)]
        }
    }
}

/// Tests: the entries for `paths` as if read (`None`: could not be).
#[cfg(test)]
pub fn pretend_read(paths: Vec<PathBuf>, entries: Option<Vec<MenuEntry>>, cx: &mut App) {
    let ready = menus(cx).ready.clone();
    ready.lock().unwrap().menus.push((paths, entries.map(Arc::new)));
}

/// The entries as menu items, without those the user hid; `within`: the
/// submenu they are in.
fn to_items(
    entries: &[MenuEntry],
    paths: &Rc<Vec<PathBuf>>,
    owner: isize,
    within: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) -> Vec<PopupMenuItem> {
    entries
        .iter()
        .filter_map(|entry| match entry {
            MenuEntry::Separator => Some(PopupMenuItem::separator()),
            MenuEntry::Item { label, .. } | MenuEntry::Submenu { label, .. } if menu_custom::explorer_hidden(label) => None,
            MenuEntry::Item { id, label, icon, enabled } => {
                let (paths, id) = (paths.clone(), *id);
                // Windows' own picture, put into the column of the symbols.
                let picture = icon.clone().map(icons::to_image);
                let item = menu_custom::item(Entry::explorer(label, within), label.clone(), None, picture);
                Some(item.disabled(!enabled).on_click(move |_, _, cx| {
                    let _ = menus(cx).requests.send(Request::Run { paths: paths.to_vec(), id, window: owner });
                }))
            }
            MenuEntry::Submenu { label, entries, .. } => {
                let (entries, paths, name) = (entries.clone(), paths.clone(), label.clone());
                let menu = PopupMenu::build(window, cx, move |menu, window, cx| {
                    to_items(&entries, &paths, owner, Some(&name), window, cx).into_iter().fold(menu, |menu, item| {
                        if matches!(item, PopupMenuItem::Separator) { menu.separator() } else { menu.item(item) }
                    })
                });
                Some(PopupMenuItem::submenu(label.clone(), menu))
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
fn worker(requests: Receiver<Request>, ready: Arc<Mutex<Ready>>) {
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
                    if let Ok(mut r) = ready.lock() {
                        r.menus.retain(|(p, _)| *p != paths);
                        r.menus.push((paths, entries));
                        if r.menus.len() > KEEP {
                            r.menus.remove(0);
                        }
                    }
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
