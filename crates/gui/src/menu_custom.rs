//! The context menu of files and folders, made one's own. A right-click on
//! one of its entries (the rows of submenus included) opens a small menu
//! about that entry:
//!
//! - hide it – Platzwart's own entries as well as Explorer's (an entry in
//!   one of Explorer's submenus can take its whole submenu along);
//! - add a program, chosen in a file dialog, that then opens the selection;
//! - show hidden entries again, picked from a submenu.
//!
//! What is hidden and which programs were added is kept in
//! `kontextmenue.txt` in the settings folder (tests leave it alone).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::actions::Cancel;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{Icon, WindowExt as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::dialog_choices::{Choice, Choices, WithChoices as _};

/// Platzwart's own entries in the menu, each of which can be hidden.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Own {
    Cut,
    Copy,
    Paste,
    Rename,
    Delete,
    Open,
    OpenWith,
    Reveal,
    Pin,
    Console,
    Terminal,
    CopyPath,
    Archive,
    ExtractHere,
    ExtractTo,
    Decrypt,
    Rescan,
    New,
    Properties,
}

impl Own {
    pub const ALL: [Own; 19] = [
        Own::Cut,
        Own::Copy,
        Own::Paste,
        Own::Rename,
        Own::Delete,
        Own::Open,
        Own::OpenWith,
        Own::Reveal,
        Own::Pin,
        Own::Console,
        Own::Terminal,
        Own::CopyPath,
        Own::Archive,
        Own::ExtractHere,
        Own::ExtractTo,
        Own::Decrypt,
        Own::Rescan,
        Own::New,
        Own::Properties,
    ];

    /// Its name in the settings file.
    fn id(self) -> &'static str {
        match self {
            Own::Cut => "cut",
            Own::Copy => "copy",
            Own::Paste => "paste",
            Own::Rename => "rename",
            Own::Delete => "delete",
            Own::Open => "open",
            Own::OpenWith => "open-with",
            Own::Reveal => "reveal",
            Own::Pin => "pin",
            Own::Console => "console",
            Own::Terminal => "terminal",
            Own::CopyPath => "copy-path",
            Own::Archive => "archive",
            Own::ExtractHere => "extract-here",
            Own::ExtractTo => "extract-to",
            Own::Decrypt => "decrypt",
            Own::Rescan => "rescan",
            Own::New => "new",
            Own::Properties => "properties",
        }
    }

    pub fn key(self) -> String {
        format!("platzwart:{}", self.id())
    }

    /// What it says in the menu (for "Extract to …" without a name).
    pub fn label(self) -> String {
        match self {
            Own::Cut => tr!("Cut").into(),
            Own::Copy => tr!("Copy").into(),
            Own::Paste => tr!("Paste").into(),
            Own::Rename => tr!("Rename").into(),
            Own::Delete => tr!("Delete").into(),
            Own::Open => tr!("Open").into(),
            Own::OpenWith => tr!("Open with…").into(),
            Own::Reveal => crate::shell::reveal_label().into(),
            Own::Pin => tr!("Pin to Quick access").into(),
            Own::Console => tr!("Open in console").into(),
            Own::Terminal => tr!("Open in terminal window").into(),
            Own::CopyPath => tr!("Copy as path").into(),
            Own::Archive => tr!("Compress to archive…").into(),
            Own::ExtractHere => tr!("Extract here").into(),
            Own::ExtractTo => tr!("Extract to “{name}”", name = "…"),
            Own::Decrypt => tr!("Decrypt …").into(),
            Own::Rescan => tr!("Rescan").into(),
            Own::New => tr!("New").into(),
            Own::Properties => tr!("Properties").into(),
        }
    }

    fn from_key(key: &str) -> Option<Own> {
        let id = key.strip_prefix("platzwart:")?;
        Own::ALL.into_iter().find(|own| own.id() == id)
    }
}

/// The key that hides one of Explorer's entries (or submenus): its text.
fn explorer_key(label: &str) -> String {
    format!("explorer:{label}")
}

/// A program added to the menu; it opens the selection.
#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub path: PathBuf,
    /// What the menu calls it ("Open with {label}").
    pub label: String,
}

/// What is hidden and added.
#[derive(Default, Debug, PartialEq)]
struct Custom {
    /// Keys of the hidden entries, in the order they were hidden.
    hidden: Vec<String>,
    programs: Vec<Program>,
}

impl Custom {
    fn parse(text: &str) -> Self {
        let mut custom = Self::default();
        for line in text.lines() {
            let Some((what, value)) = line.split_once('=') else { continue };
            match what.trim() {
                "ausgeblendet" if !value.is_empty() && !custom.hidden.iter().any(|k| k == value) => {
                    custom.hidden.push(value.to_string());
                }
                "programm" => {
                    let Some((label, path)) = value.split_once('|') else { continue };
                    if !path.is_empty() {
                        custom.programs.push(Program { path: PathBuf::from(path), label: label.to_string() });
                    }
                }
                _ => {}
            }
        }
        custom
    }

    fn text(&self) -> String {
        let hidden = self.hidden.iter().map(|key| format!("ausgeblendet={key}\n"));
        let programs = self.programs.iter().map(|p| format!("programm={}|{}\n", p.label.replace('|', "/"), p.path.display()));
        hidden.chain(programs).collect()
    }

    fn load() -> Self {
        settings_file().and_then(|file| std::fs::read_to_string(file).ok()).map(|text| Self::parse(&text)).unwrap_or_default()
    }

    fn save(&self) {
        let Some(file) = settings_file().filter(|_| !cfg!(test)) else { return };
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(file, self.text());
    }
}

fn settings_file() -> Option<PathBuf> {
    platzwart_core::browse::config_dir().map(|d| d.join("kontextmenue.txt"))
}

thread_local! {
    /// Tests start with nothing hidden or added.
    static CUSTOM: RefCell<Custom> = RefCell::new(if cfg!(test) { Custom::default() } else { Custom::load() });
    /// The pictures of the programs added, once read.
    static PICTURES: RefCell<HashMap<PathBuf, Arc<RenderImage>>> = RefCell::new(HashMap::new());
    /// The menu about an entry, while it is open.
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
    /// The entries of the context menu as drawn last, in that order.
    static ROWS: RefCell<Vec<Row>> = const { RefCell::new(Vec::new()) };
}

fn change(f: impl FnOnce(&mut Custom)) {
    CUSTOM.with(|custom| {
        let mut custom = custom.borrow_mut();
        f(&mut custom);
        custom.save();
    });
}

pub fn is_hidden(key: &str) -> bool {
    CUSTOM.with(|custom| custom.borrow().hidden.iter().any(|k| k == key))
}

pub fn own_hidden(own: Own) -> bool {
    is_hidden(&own.key())
}

pub fn explorer_hidden(label: &str) -> bool {
    is_hidden(&explorer_key(label))
}

fn hide(key: &str) {
    if !is_hidden(key) {
        change(|custom| custom.hidden.push(key.to_string()));
    }
}

fn show(key: &str) {
    change(|custom| custom.hidden.retain(|k| k != key));
}

fn show_all() {
    change(|custom| custom.hidden.clear());
}

/// The hidden entries, as keys and the texts to show for them.
fn hidden_entries() -> Vec<(String, String)> {
    let keys = CUSTOM.with(|custom| custom.borrow().hidden.clone());
    keys.into_iter()
        .map(|key| {
            let label = match Own::from_key(&key) {
                Some(own) => own.label(),
                None => key.strip_prefix("explorer:").unwrap_or(&key).to_string(),
            };
            (key, label)
        })
        .collect()
}

pub fn programs() -> Vec<Program> {
    CUSTOM.with(|custom| custom.borrow().programs.clone())
}

pub fn program(ix: usize) -> Option<Program> {
    CUSTOM.with(|custom| custom.borrow().programs.get(ix).cloned())
}

/// Adds `path` to the menu, unless it is there already; an error text if
/// it is not a program.
fn add_program(path: &Path) -> Result<(), String> {
    if !is_program(path) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        return Err(tr!("“{name}” is not a program.", name = name));
    }
    if programs().iter().any(|p| p.path == path) {
        return Ok(());
    }
    let label = program_label(path);
    change(|custom| custom.programs.push(Program { path: path.to_path_buf(), label }));
    Ok(())
}

fn remove_program(ix: usize) {
    change(|custom| {
        if ix < custom.programs.len() {
            custom.programs.remove(ix);
        }
    });
}

/// Whether `path` can be started: on Windows a `.exe`, `.com`, `.bat` or
/// `.cmd`, on macOS an app or a file one may run, elsewhere a file one may run.
fn is_program(path: &Path) -> bool {
    let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if cfg!(windows) {
        return path.is_file() && ["exe", "com", "bat", "cmd"].contains(&extension.as_str());
    }
    if cfg!(target_os = "macos") && extension == "app" {
        return path.is_dir();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        path.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    false
}

/// What the program calls itself, if that is short ("Notepad++" of
/// "Notepad++ : a free (GNU) source code editor"), else its file name.
fn program_label(path: &Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    platzwart_shell::program_name(path)
        .map(|name| name.split(" : ").next().unwrap_or_default().trim().to_string())
        .filter(|name| !name.is_empty() && name.chars().count() <= 40)
        .unwrap_or(stem)
}

/// Reads the pictures of the programs added, in the background.
pub fn load_pictures(cx: &mut App) {
    if cfg!(test) {
        return;
    }
    for program in programs() {
        if PICTURES.with(|p| p.borrow().contains_key(&program.path)) {
            continue;
        }
        let path = program.path.clone();
        let icon = cx.background_executor().spawn(async move { platzwart_shell::icon_for_path(&path, platzwart_shell::IconSize::Small) });
        cx.spawn(async move |cx| {
            let Some(icon) = icon.await else { return };
            cx.update(|_| PICTURES.with(|p| {
                p.borrow_mut().insert(program.path, crate::icons::to_image(icon));
            }));
        })
        .detach();
    }
}

pub fn picture(path: &Path) -> Option<Arc<RenderImage>> {
    PICTURES.with(|p| p.borrow().get(path).cloned())
}

/// A menu entry as far as the menu about it is concerned.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// What hides it; `None` if it cannot be hidden on its own.
    key: Option<String>,
    /// What it says in the menu.
    label: String,
    /// The submenu it is in, which can be hidden as a whole: its key and text.
    within: Option<(String, String)>,
    /// A program added to the menu: its place among them.
    program: Option<usize>,
}

impl Entry {
    pub fn own(own: Own, label: impl Into<String>) -> Self {
        Self { key: Some(own.key()), label: label.into(), within: None, program: None }
    }

    /// One of the entries in "New ▸".
    pub fn in_new(label: impl Into<String>) -> Self {
        Self { key: None, label: label.into(), within: Some((Own::New.key(), Own::New.label())), program: None }
    }

    /// One of Explorer's, in its submenu `within` if it is in one.
    pub fn explorer(label: &str, within: Option<&str>) -> Self {
        Self {
            key: Some(explorer_key(label)),
            label: label.to_string(),
            within: within.map(|w| (explorer_key(w), w.to_string())),
            program: None,
        }
    }

    pub fn program(ix: usize, label: impl Into<String>) -> Self {
        Self { key: None, label: label.into(), within: None, program: Some(ix) }
    }
}

/// A menu item that answers a right-click with the menu about it. `icon`
/// goes into the column of symbols; so does `picture` (Windows' own).
pub fn item(entry: Entry, label: impl Into<SharedString>, icon: Option<Icon>, picture: Option<Arc<RenderImage>>) -> PopupMenuItem {
    let label = label.into();
    // With a symbol the menu has a column for it, which the row reaches over.
    let column = icon.is_some() || picture.is_some();
    let element = PopupMenuItem::element(move |_, _| {
        let entry = entry.clone();
        let selector = format!("menu-entry-{}", entry.label);
        let within = entry.within.clone();
        h_flex()
            .debug_selector(|| selector)
            .relative()
            .flex_1()
            .min_h(rems(1.625))
            // Over the column of symbols and the item's edges, so a
            // right-click anywhere on the row counts.
            .when(column, |row| row.ml(rems(-1.5)).pl(rems(1.5)))
            .when(!column, |row| row.ml(rems(-0.5)).pl(rems(0.5)))
            .mr(rems(-0.5))
            .pr(rems(0.5))
            .gap_x_1()
            .children(picture.clone().map(|picture| img(picture).size(rems(0.75)).ml(rems(-1.0)).flex_shrink_0()))
            .child(label.clone())
            // Where it is drawn, for the rows of submenus in between.
            .child(canvas(move |bounds, window, _| drawn(bounds, within, window), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                cx.stop_propagation();
                open(entry.clone(), event.position, window, cx);
            })
    });
    match icon {
        Some(icon) => element.icon(icon),
        // The column, for the picture to go into.
        None if column => element.icon(Icon::empty()),
        None => element,
    }
}

/// Wraps `element` (a symbol in the row on top) so a right-click on it
/// opens the menu about `own`.
pub fn symbol(own: Own, element: impl IntoElement) -> Div {
    div().child(element).on_mouse_down(MouseButton::Right, move |event, window, cx| {
        cx.stop_propagation();
        open(Entry::own(own, own.label()), event.position, window, cx);
    })
}

/// The menu about an entry, drawn above the context menu.
struct Open {
    position: Point<Pixels>,
    menu: Entity<PopupMenu>,
    /// What had the focus: the context menu.
    primary: Option<WeakFocusHandle>,
    /// Whether one of its entries was chosen.
    acted: Rc<Cell<bool>>,
    _dismissed: Subscription,
}

fn open(entry: Entry, position: Point<Pixels>, window: &mut Window, cx: &mut App) {
    // Right-clicked while the menu about another entry is open: that one
    // closes (and has the focus still), the context menu stays the same.
    let primary = match OPEN.with(|open| open.borrow().as_ref().map(|o| o.primary.clone())) {
        Some(primary) => primary,
        None => window.focused(cx).map(|focus| focus.downgrade()),
    };
    let acted = Rc::new(Cell::new(false));
    let menu = {
        let acted = acted.clone();
        PopupMenu::build(window, cx, move |menu, window, cx| options(menu, &entry, acted.clone(), window, cx))
    };
    let own_focus = menu.focus_handle(cx);
    let id = menu.entity_id();
    let dismissed = window.subscribe(&menu, cx, move |_, _: &DismissEvent, window, cx| {
        let open = OPEN.with(|open| {
            let mut open = open.borrow_mut();
            if open.as_ref().is_some_and(|o| o.menu.entity_id() == id) { open.take() } else { None }
        });
        let Some(open) = open else { return };
        // Closed without a choice (Esc): back to the context menu, if it is
        // still open – then the focus is still where this menu had it.
        if !open.acted.get()
            && window.focused(cx).is_none_or(|f| f == own_focus)
            && let Some(primary) = open.primary.as_ref().and_then(WeakFocusHandle::upgrade)
        {
            primary.focus(window, cx);
        }
        window.refresh();
        // Not while its own subscription runs.
        cx.defer(move |_| drop(open));
    });
    menu.focus_handle(cx).focus(window, cx);
    let previous = OPEN.with(|open| open.borrow_mut().replace(Open { position, menu, primary, acted, _dismissed: dismissed }));
    if let Some(previous) = previous {
        cx.defer(move |_| drop(previous));
    }
    window.refresh();
}

/// Whether the menu about an entry is open.
#[cfg(test)]
fn is_open() -> bool {
    OPEN.with(|open| open.borrow().is_some())
}

/// The menu about an entry, drawn above the context menu, and the
/// right-click on the row of a submenu: to be drawn by the window's root
/// view (as its last child), every time it is drawn.
pub fn overlay(window: &Window) -> AnyElement {
    let id = window.window_handle().window_id();
    // A new frame: the context menu's entries are drawn again, if it is open.
    ROWS.with(|rows| rows.borrow_mut().retain(|row| row.window != id));
    let menu = OPEN.with(|open| {
        let open = open.borrow();
        let open = open.as_ref()?;
        Some(
            deferred(anchored().position(open.position).snap_to_window_with_margin(px(8.)).child(open.menu.clone()))
                .with_priority(gpui_kit::base::POPUP_PRIORITY + 10),
        )
    });
    // Everything else under the pointer had its turn: a right-click no entry
    // took is on the row of a submenu, maybe.
    let listener = canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || event.button != MouseButton::Right {
                    return;
                }
                if let Some(entry) = submenu_at(id, event.position) {
                    cx.stop_propagation();
                    open(entry, event.position, window, cx);
                }
            });
        },
    );
    div().absolute().top_0().left_0().size_full().child(listener.size_full()).children(menu).into_any_element()
}

/// One of the entries drawn (by `item`), as far as finding the rows of
/// submenus between them goes: gpui-component draws those rows itself, and
/// nothing hears a right-click on them.
struct Row {
    window: WindowId,
    bounds: Bounds<Pixels>,
    /// The submenu the entry is in (`Entry::within`).
    within: Option<(String, String)>,
}

fn drawn(bounds: Bounds<Pixels>, within: Option<(String, String)>, window: &Window) {
    let window = window.window_handle().window_id();
    ROWS.with(|rows| rows.borrow_mut().push(Row { window, bounds, within }));
}

/// The submenu whose row is at `at`, as an entry of the menu it is in.
///
/// A submenu opens as soon as the pointer is on its row, and closes once it
/// is on another one – so a right-click that hits none of the entries drawn,
/// but lies in a menu with one of its submenus open, is on that submenu's
/// row: if there is room for a row there between the entries (not just for
/// a separator), or, above the first or below the last entry, where the
/// submenu starts next to it.
fn submenu_at(window: WindowId, at: Point<Pixels>) -> Option<Entry> {
    ROWS.with(|rows| {
        let rows = rows.borrow();
        let rows: Vec<&Row> = rows.iter().filter(|row| row.window == window).collect();
        if rows.iter().any(|row| row.bounds.contains(&at)) {
            return None;
        }
        // The menus, in the order drawn: each submenu after the menu it is in.
        struct Menu<'a> {
            within: &'a Option<(String, String)>,
            entries: Vec<Bounds<Pixels>>,
        }
        let mut menus: Vec<Menu> = Vec::new();
        for row in rows {
            match menus.last_mut() {
                Some(menu) if *menu.within == row.within && (menu.entries[0].right() - row.bounds.right()).abs() < px(1.) => {
                    menu.entries.push(row.bounds);
                }
                _ => menus.push(Menu { within: &row.within, entries: vec![row.bounds] }),
            }
        }
        // From the one drawn last, which is on top.
        (0..menus.len().saturating_sub(1)).rev().find_map(|ix| {
            let (menu, submenu) = (&menus[ix], &menus[ix + 1]);
            let (key, label) = submenu.within.clone()?;
            on_row_between(&menu.entries, submenu.entries[0], at)
                .then(|| Entry { key: Some(key), label, within: menu.within.clone(), program: None })
        })
    })
}

/// Whether `at` is on the row of a submenu among `entries` (top to bottom),
/// whose first entry is `first`.
fn on_row_between(entries: &[Bounds<Pixels>], first: Bounds<Pixels>, at: Point<Pixels>) -> bool {
    let height = entries.iter().map(|e| e.size.height).fold(Pixels::MAX, Pixels::min);
    let left = entries.iter().map(|e| e.left()).fold(Pixels::MAX, Pixels::min);
    if at.x < left || at.x >= entries[0].right() {
        return false;
    }
    if let Some(pair) = entries.windows(2).find(|pair| at.y >= pair[0].bottom() && at.y < pair[1].top()) {
        // A separator leaves less room.
        return pair[1].top() - pair[0].bottom() >= height * 0.75;
    }
    let (top, bottom) = (entries[0].top(), entries[entries.len() - 1].bottom());
    // The submenu starts at the top of its row, its first entry hardly lower.
    let starts = |row_top: Pixels| (first.top() - row_top).abs() <= height * 0.3;
    let gap = height * 0.1;
    if at.y < top {
        at.y >= top - gap - height && starts(top - gap - height)
    } else {
        at.y >= bottom && at.y < bottom + gap + height && starts(bottom + gap)
    }
}

/// A choice was made: the context menu closes too.
fn act(acted: &Cell<bool>, window: &mut Window, cx: &mut App) {
    acted.set(true);
    let primary = OPEN.with(|open| open.borrow().as_ref().and_then(|o| o.primary.clone()));
    if let Some(primary) = primary.and_then(|p| p.upgrade()) {
        primary.dispatch_action(&Cancel, window, cx);
    }
}

/// What a choice in the menu about an entry does.
type Run = Rc<dyn Fn(&mut Window, &mut App)>;

/// What the menu about `entry` offers.
fn options(menu: PopupMenu, entry: &Entry, acted: Rc<Cell<bool>>, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let mut menu = menu.min_w(px(220.));
    let choice = |label: String, icon: IconName, run: Run| {
        let acted = acted.clone();
        PopupMenuItem::new(label).icon(Icon::new(icon)).on_click(move |_, window, cx| {
            act(&acted, window, cx);
            run(window, cx);
        })
    };
    if let Some(key) = entry.key.clone() {
        let label = tr!("Hide “{name}”", name = entry.label);
        menu = menu.item(choice(label, IconName::EyeOff, Rc::new(move |_, _| hide(&key))));
    }
    if let Some((key, name)) = entry.within.clone() {
        let label = tr!("Hide “{name}” with everything in it", name = name);
        menu = menu.item(choice(label, IconName::EyeOff, Rc::new(move |_, _| hide(&key))));
    }
    if let Some(ix) = entry.program {
        let label = tr!("Remove “{name}”", name = entry.label);
        menu = menu.item(choice(label, IconName::Trash, Rc::new(move |_, _| remove_program(ix))));
    }
    menu = menu.separator().item(choice(tr!("Add a program …").into(), IconName::Plus, Rc::new(choose_program)));
    let hidden = hidden_entries();
    if hidden.is_empty() {
        return menu.item(PopupMenuItem::new(tr!("Show hidden entries")).icon(Icon::new(IconName::Eye)).disabled(true));
    }
    menu.submenu_with_icon(Some(Icon::new(IconName::Eye)), tr!("Show hidden entries"), window, cx, move |menu, _, _| {
        let entry = |label: String, run: Rc<dyn Fn()>| {
            let acted = acted.clone();
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                act(&acted, window, cx);
                run();
            })
        };
        let mut menu = hidden.iter().fold(menu, |menu, (key, label)| {
            let key = key.clone();
            menu.item(entry(label.clone(), Rc::new(move || show(&key))))
        });
        if hidden.len() > 1 {
            menu = menu.separator().item(entry(tr!("Show all").into(), Rc::new(show_all)));
        }
        menu
    })
}

/// Lets the user pick a program to add.
fn choose_program(window: &mut Window, cx: &mut App) {
    let chosen = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(tr!("Add").into()),
    });
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(paths))) = chosen.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = cx.update(|window, cx| match add_program(&path) {
                Ok(()) => load_pictures(cx),
                Err(error) => {
                    let ok = Choices::new(vec![Choice::cancel(tr!("OK"))], 0, cx);
                    window.open_alert_dialog(cx, move |alert, window, cx| {
                        alert.title(tr!("Add a program …")).description(error.clone()).choices(&ok, window, cx)
                    });
                }
            });
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use super::{
        Custom, Entry, Own, Program, add_program, explorer_hidden, explorer_key, hidden_entries, hide, is_open, item, overlay,
        own_hidden, programs, remove_program, show, show_all,
    };
    use gpui_kit::{
        App, Context, InteractiveElement as _, IntoElement, Modifiers, MouseButton, ParentElement as _, Pixels, Point,
        Render, Styled as _, TestAppContext, VisualTestContext, Window, div, px, size,
    };
    use std::path::PathBuf;

    /// Hidden entries and programs survive the settings file; what it does
    /// not know it skips.
    #[test]
    fn the_settings_file() {
        let custom = Custom {
            hidden: vec![Own::Rescan.key(), explorer_key("Mit Notepad++ bearbeiten")],
            programs: vec![Program { path: PathBuf::from("C:/Programme/Werkzeug/werkzeug.exe"), label: "Werkzeug | Pro".into() }],
        };
        let text = custom.text();
        assert!(text.contains("ausgeblendet=platzwart:rescan\n"));
        assert!(text.contains("programm=Werkzeug / Pro|C:/Programme/Werkzeug/werkzeug.exe\n"));
        let again = Custom::parse(&format!("unbekannt=1\n{text}ausgeblendet=platzwart:rescan\nprogramm=ohne Pfad|\n"));
        assert_eq!(again.hidden, custom.hidden, "nothing twice");
        assert_eq!(again.programs, [Program { path: PathBuf::from("C:/Programme/Werkzeug/werkzeug.exe"), label: "Werkzeug / Pro".into() }]);
    }

    /// Hiding and showing again; the list names what is hidden.
    #[test]
    fn hiding_and_showing() {
        hide(&Own::Rescan.key());
        hide(&explorer_key("Senden an"));
        hide(&Own::Rescan.key());
        assert!(own_hidden(Own::Rescan) && explorer_hidden("Senden an") && !own_hidden(Own::Open));
        assert_eq!(hidden_entries(), [(Own::Rescan.key(), Own::Rescan.label()), (explorer_key("Senden an"), "Senden an".to_string())]);
        show(&Own::Rescan.key());
        assert!(!own_hidden(Own::Rescan) && explorer_hidden("Senden an"));
        show_all();
        assert!(hidden_entries().is_empty());
        // Every own entry has a key of its own.
        let keys: std::collections::HashSet<_> = Own::ALL.iter().map(|o| o.key()).collect();
        assert_eq!(keys.len(), Own::ALL.len());
        assert!(Own::ALL.iter().all(|o| Own::from_key(&o.key()) == Some(*o)));
    }

    /// Programs are added once, named after themselves (or their file),
    /// and removed again; other files are refused.
    #[test]
    fn adding_programs() {
        let dir = std::env::temp_dir().join(format!("platzwart-programs-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tool = dir.join(if cfg!(windows) { "werkzeug.exe" } else { "werkzeug" });
        std::fs::write(&tool, b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let notes = dir.join("notizen.txt");
        std::fs::write(&notes, b"").unwrap();

        assert_eq!(add_program(&tool), Ok(()));
        assert_eq!(add_program(&tool), Ok(()));
        assert!(add_program(&notes).unwrap_err().contains("notizen.txt"));
        assert!(add_program(&dir.join("fehlt.exe")).is_err());
        assert_eq!(programs(), [Program { path: tool.clone(), label: "werkzeug".into() }]);
        remove_program(0);
        assert!(programs().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A right-click on an entry of a context menu opens the menu about
    /// it; Esc goes back to the context menu, "Hide" hides the entry and
    /// closes both (in a window never shown).
    #[gpui_kit::test]
    fn the_menu_about_an_entry(cx: &mut TestAppContext) {
        use gpui_kit::component::menu::ContextMenuExt as _;
        cx.update(gpui_kit::init);

        struct Root;
        impl Render for Root {
            fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .child(
                        div().id("trigger").debug_selector(|| "trigger".into()).size(px(200.)).context_menu(|menu, _, _| {
                            [Own::Open, Own::Rescan].into_iter().fold(menu, |menu, own| {
                                if own_hidden(own) { menu } else { menu.item(item(Entry::own(own, own.label()), own.label(), None, None)) }
                            })
                        }),
                    )
                    .child(overlay(window))
            }
        }
        let (_, cx) = cx.add_window_view(|_, _| Root);
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.run_until_parked();

        let right_click = |cx: &mut VisualTestContext, at: Point<Pixels>| {
            cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
            cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
            cx.run_until_parked();
        };
        let trigger = cx.debug_bounds("trigger").expect("trigger drawn");
        right_click(cx, trigger.center());
        let rescan: &'static str = format!("menu-entry-{}", Own::Rescan.label()).leak();
        let entry = cx.debug_bounds(rescan).expect("context menu open");

        right_click(cx, entry.center());
        assert!(is_open(), "the menu about the entry opens");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!is_open());
        assert!(cx.debug_bounds(rescan).is_some(), "the context menu stays");

        // From one entry's menu to the next one's: Esc still leads back to
        // the context menu, which then has the keys (Esc closes it).
        let open_entry = cx.debug_bounds(format!("menu-entry-{}", Own::Open.label()).leak()).unwrap();
        right_click(cx, entry.center());
        right_click(cx, open_entry.center());
        assert!(is_open());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!is_open() && cx.debug_bounds(rescan).is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds(rescan).is_none(), "the context menu had the keys");

        right_click(cx, trigger.center());
        let entry = cx.debug_bounds(rescan).expect("context menu open again");
        right_click(cx, entry.center());
        assert!(is_open());
        // Its first entry: "Hide “Rescan”".
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert!(own_hidden(Own::Rescan));
        assert!(!is_open());
        assert!(cx.debug_bounds(rescan).is_none(), "the context menu closed");

        right_click(cx, trigger.center());
        assert!(cx.debug_bounds(format!("menu-entry-{}", Own::Open.label()).leak()).is_some());
        assert!(cx.debug_bounds(rescan).is_none(), "hidden");
        show_all();
    }

    /// A right-click on the row of a submenu (drawn by gpui-component) opens
    /// the menu about the submenu: between entries as well as below the
    /// last one. On a separator nothing opens (in a window never shown).
    #[gpui_kit::test]
    fn the_menu_about_a_submenu(cx: &mut TestAppContext) {
        use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
        cx.update(gpui_kit::init);

        /// Explorer's way: the submenu `name`, with the one entry `entry`.
        fn submenu(menu: PopupMenu, name: &'static str, entry: &'static str, window: &mut Window, cx: &mut App) -> PopupMenu {
            if explorer_hidden(name) {
                return menu;
            }
            let submenu = PopupMenu::build(window, cx, move |menu, _, _| menu.item(item(Entry::explorer(entry, Some(name)), entry, None, None)));
            menu.item(PopupMenuItem::submenu(name, submenu))
        }
        fn own(own: Own) -> PopupMenuItem {
            item(Entry::own(own, own.label()), own.label(), None, None)
        }
        struct Root;
        impl Render for Root {
            fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .flex()
                    // "Bibliothek ▸" between "Open" and – after a separator – "Rescan".
                    .child(div().id("between").debug_selector(|| "between".into()).size(px(200.)).context_menu(|menu, window, cx| {
                        submenu(menu.item(own(Own::Open)), "Bibliothek", "Musik", window, cx).separator().item(own(Own::Rescan))
                    }))
                    // "Senden an ▸" last.
                    .child(div().id("last").debug_selector(|| "last".into()).size(px(200.)).context_menu(|menu, window, cx| {
                        submenu(menu.item(own(Own::Open)).item(own(Own::Rescan)), "Senden an", "Ziel", window, cx)
                    }))
                    .child(overlay(window))
            }
        }
        let (_, cx) = cx.add_window_view(|_, _| Root);
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.run_until_parked();

        let right_click = |cx: &mut VisualTestContext, at: Point<Pixels>| {
            cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
            cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
            cx.run_until_parked();
        };
        let point = |cx: &mut VisualTestContext, at: Point<Pixels>| {
            cx.simulate_mouse_move(at, None, Modifiers::none());
            cx.run_until_parked();
        };
        let open_entry: &'static str = format!("menu-entry-{}", Own::Open.label()).leak();
        let rescan: &'static str = format!("menu-entry-{}", Own::Rescan.label()).leak();

        let trigger = cx.debug_bounds("between").unwrap();
        right_click(cx, trigger.center());
        let (first, after) = (cx.debug_bounds(open_entry).expect("context menu open"), cx.debug_bounds(rescan).unwrap());
        let row = gpui_kit::point(first.center().x, first.bottom() + px(10.));
        point(cx, row);
        assert!(cx.debug_bounds("menu-entry-Musik").is_some(), "the submenu opens");
        // The separator right above "Rescan": the submenu closes, nothing opens.
        let separator = gpui_kit::point(first.center().x, after.top() - px(5.));
        point(cx, separator);
        right_click(cx, separator);
        assert!(!is_open() && cx.debug_bounds(open_entry).is_some());
        point(cx, row);
        right_click(cx, row);
        assert!(is_open(), "the menu about the submenu opens");
        // Its first entry: "Hide “Bibliothek”".
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert!(explorer_hidden("Bibliothek") && !explorer_hidden("Musik"));
        assert!(!is_open() && cx.debug_bounds(open_entry).is_none(), "both menus closed");

        let trigger = cx.debug_bounds("last").unwrap();
        right_click(cx, trigger.center());
        let last = cx.debug_bounds(rescan).expect("context menu open");
        let row = gpui_kit::point(last.center().x, last.bottom() + px(12.));
        point(cx, row);
        assert!(cx.debug_bounds("menu-entry-Ziel").is_some(), "the submenu opens");
        right_click(cx, row);
        assert!(is_open());
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert!(explorer_hidden("Senden an"));
        show_all();
    }
}
