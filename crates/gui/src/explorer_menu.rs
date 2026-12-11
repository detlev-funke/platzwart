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
//! On macOS it is the Finder's "Open With": a submenu with the apps that
//! open the files (read from LaunchServices, on the same thread).
//!
//! What the user hid (see `menu_custom`) is left out.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::{App, Context, Global, Window};
use platzwart_shell::{DropMenu, MenuEntry, ShellMenu};

use crate::icons;
use crate::menu_custom::{self, Entry};

/// Whether the platform has such a menu: Explorer's on Windows; on macOS
/// the Finder's "Open With" (the apps that open the files).
pub const SUPPORTED: bool = cfg!(any(windows, target_os = "macos"));

/// What the menu says while the entries are read.
pub fn loading_label() -> &'static str {
    if cfg!(target_os = "macos") { tr!("Loading apps …") } else { tr!("Explorer menu is still loading …") }
}

/// The text shown for an entry: the macOS submenus (apps, Quick Actions,
/// Services) in the app's language, else as the system gave it.
fn shown(label: &str) -> String {
    if !cfg!(target_os = "macos") {
        return label.to_string();
    }
    match label {
        platzwart_shell::OPEN_WITH => tr!("Open with").to_string(),
        platzwart_shell::QUICK_ACTIONS => tr!("Quick Actions").to_string(),
        platzwart_shell::SERVICES => tr!("Services").to_string(),
        _ => label.to_string(),
    }
}

/// How often an open menu looks whether its entries came, and how long.
const LOOK_EVERY: Duration = Duration::from_millis(30);
const LOOK_FOR: Duration = Duration::from_secs(20);
/// Menus kept, for the last few selections.
const KEEP: usize = 4;

#[derive(Clone, Debug, PartialEq)]
enum Request {
    Prepare(Vec<PathBuf>),
    Run { paths: Vec<PathBuf>, id: u32, window: isize },
    /// The entries programs add for `paths` dropped into `dest` (a drop
    /// with the right mouse button, see `app::drop_menu`).
    PrepareDrop { paths: Vec<PathBuf>, dest: PathBuf },
    RunDrop { paths: Vec<PathBuf>, dest: PathBuf, id: u32, window: isize },
}

/// A drop: what is dropped, and where.
type DropKey = (Vec<PathBuf>, PathBuf);

/// The entries read for some paths (`None`: they could not be read).
type Entries = (Vec<PathBuf>, Option<Arc<Vec<MenuEntry>>>);

#[derive(Default)]
struct Ready {
    /// The menus prepared last.
    menus: Vec<Entries>,
    /// The entries for the drops prepared last (`None`: not to be read).
    drops: Vec<(DropKey, Option<Arc<Vec<MenuEntry>>>)>,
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
            let run: Run = Rc::new(move |id| Request::Run { paths: paths.clone(), id, window: owner });
            to_items(&entries, &run, None, window, cx)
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
            vec![PopupMenuItem::new(loading_label()).disabled(true)]
        }
    }
}

/// What programs add to the menu of a drop with the right mouse button:
/// `paths` dropped into the folder `dest` – as [`items`] does it, with a
/// line saying they are loading until they are read (then the menu is
/// built anew by `again`); empty where there are none.
pub fn drop_items(
    paths: Vec<PathBuf>,
    dest: PathBuf,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    again: impl FnOnce(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> Vec<PopupMenuItem> {
    // Only Windows has drag-and-drop handlers.
    if !cfg!(windows) || paths.is_empty() {
        return Vec::new();
    }
    let key: DropKey = (paths, dest);
    let ready = menus(cx).ready.clone();
    let read = |ready: &Mutex<Ready>, key: &DropKey| -> Option<Option<Arc<Vec<MenuEntry>>>> {
        let ready = ready.lock().ok()?;
        ready.drops.iter().find(|(k, _)| k == key).map(|(_, entries)| entries.clone())
    };
    match read(&ready, &key) {
        Some(Some(entries)) => {
            let owner = window_handle(window);
            let (paths, dest) = key;
            let run: Run = Rc::new(move |id| Request::RunDrop { paths: paths.clone(), dest: dest.clone(), id, window: owner });
            to_items(&entries, &run, None, window, cx)
        }
        Some(None) => Vec::new(),
        None => {
            let _ = menus(cx).requests.send(Request::PrepareDrop { paths: key.0.clone(), dest: key.1.clone() });
            let menu = cx.weak_entity();
            let started = Instant::now();
            cx.spawn_in(window, async move |_, cx| {
                while read(&ready, &key).is_none() {
                    if menu.upgrade().is_none() || started.elapsed() > LOOK_FOR {
                        return;
                    }
                    cx.background_executor().timer(LOOK_EVERY).await;
                }
                menu.update_in(cx, |menu, window, cx| menu.rebuild(window, cx, again)).ok();
            })
            .detach();
            vec![PopupMenuItem::new(loading_label()).disabled(true)]
        }
    }
}

/// Tests: the entries programs add for `paths` dropped into `dest`, as if
/// read (`None`: could not be). Only Windows has them, so only its tests
/// ask.
#[cfg(test)]
#[cfg_attr(not(windows), allow(dead_code))]
pub fn pretend_drop_read(paths: Vec<PathBuf>, dest: PathBuf, entries: Option<Vec<MenuEntry>>, cx: &mut App) {
    let ready = menus(cx).ready.clone();
    ready.lock().unwrap().drops.push(((paths, dest), entries.map(Arc::new)));
}

#[cfg(test)]
thread_local! {
    /// What the entries chosen in tests asked the menus' thread to run.
    static RAN: std::cell::RefCell<Vec<Request>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Tests: the drop entries chosen so far – (what was dropped, where, the
/// entry's id). Windows' tests only, as above.
#[cfg(test)]
#[cfg_attr(not(windows), allow(dead_code))]
pub fn drops_run() -> Vec<(Vec<PathBuf>, PathBuf, u32)> {
    RAN.with_borrow(|ran| {
        ran.iter()
            .filter_map(|request| match request {
                Request::RunDrop { paths, dest, id, .. } => Some((paths.clone(), dest.clone(), *id)),
                _ => None,
            })
            .collect()
    })
}

/// Tests: the entries for `paths` as if read (`None`: could not be).
#[cfg(test)]
pub fn pretend_read(paths: Vec<PathBuf>, entries: Option<Vec<MenuEntry>>, cx: &mut App) {
    let ready = menus(cx).ready.clone();
    ready.lock().unwrap().menus.push((paths, entries.map(Arc::new)));
}

/// What running the entry with an id asks the menus' thread.
type Run = Rc<dyn Fn(u32) -> Request>;

/// The entries as menu items, without those the user hid; `within`: the
/// submenu they are in.
fn to_items(
    entries: &[MenuEntry],
    run: &Run,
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
                let (run, id) = (run.clone(), *id);
                // Windows' own picture, put into the column of the symbols.
                let picture = icon.clone().map(icons::to_image);
                let item = menu_custom::item(Entry::explorer(label, within), label.clone(), None, picture);
                Some(item.disabled(!enabled).on_click(move |_, _, cx| {
                    let request = run(id);
                    #[cfg(test)]
                    RAN.with_borrow_mut(|ran| ran.push(request.clone()));
                    let _ = menus(cx).requests.send(request);
                }))
            }
            MenuEntry::Submenu { label, entries, .. } => {
                let (entries, run, name) = (entries.clone(), run.clone(), label.clone());
                let menu = PopupMenu::build(window, cx, move |menu, window, cx| {
                    to_items(&entries, &run, Some(&name), window, cx).into_iter().fold(menu, |menu, item| {
                        if matches!(item, PopupMenuItem::Separator) { menu.separator() } else { menu.item(item) }
                    })
                });
                Some(PopupMenuItem::submenu(shown(label), menu))
            }
        })
        .collect()
}

/// The native handle of `window` (an `HWND` on Windows, for dialogs the
/// entries open; on macOS its `NSView`, for the preview's view); 0 if
/// there is none.
pub fn window_handle(window: &Window) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    // The trait's method, not gpui's own `window_handle`.
    match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
        Ok(RawWindowHandle::AppKit(handle)) => handle.ns_view.as_ptr() as isize,
        _ => 0,
    }
}

/// The thread that owns the menus: reads them, runs entries, and handles the
/// window messages shell extensions may rely on meanwhile.
fn worker(requests: Receiver<Request>, ready: Arc<Mutex<Ready>>) {
    let mut menus: Vec<(Vec<PathBuf>, ShellMenu)> = Vec::new();
    let mut drops: Vec<(DropKey, DropMenu)> = Vec::new();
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
                Request::PrepareDrop { paths, dest } => {
                    let key = (paths, dest);
                    if drops.iter().any(|(k, _)| *k == key) {
                        continue;
                    }
                    let menu = DropMenu::new(&key.0, &key.1).ok();
                    let entries = menu.as_ref().map(|m| Arc::new(m.entries().to_vec()));
                    if let Some(menu) = menu {
                        drops.push((key.clone(), menu));
                        if drops.len() > KEEP {
                            drops.remove(0);
                        }
                    }
                    if let Ok(mut r) = ready.lock() {
                        r.drops.retain(|(k, _)| *k != key);
                        r.drops.push((key, entries));
                        if r.drops.len() > KEEP {
                            r.drops.remove(0);
                        }
                    }
                }
                Request::RunDrop { paths, dest, id, window } => {
                    let key = (paths, dest);
                    if let Some((_, menu)) = drops.iter().find(|(k, _)| *k == key) {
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
