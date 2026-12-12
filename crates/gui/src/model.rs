//! State shared by the views, drag payloads, and display helpers.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLockReadGuard, RwLockWriteGuard};
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;
use platzwart_core::{FsTree, LensId, NodeId, NodeKind, SharedFsTree, TreeView};

/// The live scan result, as one window sees it: the tree of the index all
/// windows share (see [`crate::index`]) and the window's lens on it (what
/// its exclusions leave out). Changed on the UI thread only – scanners feed
/// it through `Scanner::drain_into` a few times per second –, read there
/// and by threads doing the long work (see [`TreeHandle`]).
#[derive(Clone)]
pub struct SharedTree {
    tree: SharedFsTree,
    lens: LensId,
}

impl SharedTree {
    pub fn of(tree: SharedFsTree, lens: LensId) -> Self {
        Self { tree, lens }
    }

    /// A tree of its own, for tests.
    #[cfg(test)]
    pub fn new(tree: FsTree, lens: LensId) -> Self {
        Self::of(SharedFsTree::new(tree), lens)
    }

    /// The index as this window sees it.
    pub fn borrow(&self) -> TreeView<'_> {
        self.tree.view(self.lens)
    }

    /// The whole index, whatever this window leaves out: to keep it up to
    /// date.
    pub fn whole(&self) -> RwLockReadGuard<'_, FsTree> {
        self.tree.read()
    }

    /// The index itself, to change it – once threads reading it are done
    /// (see [`TreeHandle`]).
    pub fn borrow_mut(&self) -> RwLockWriteGuard<'_, FsTree> {
        self.tree.write()
    }

    /// Gives this window what a thread worked out for its exclusions – it
    /// goes through the whole tree (see [`FsTree::count_without`],
    /// [`TreeHandle::whole`]); `false`: the tree changed meanwhile, to be
    /// worked out again.
    pub fn take_counted(&self, counted: platzwart_core::Counted) -> bool {
        self.tree.write().take_counted(self.lens, counted)
    }

    /// Tells this index and lens apart from others, for caches.
    pub fn key(&self) -> (usize, LensId) {
        (self.tree.key(), self.lens)
    }

    /// For a thread: reads the tree as this window sees it.
    pub fn handle(&self) -> TreeHandle {
        TreeHandle { tree: self.tree.clone(), lens: self.lens }
    }
}

/// The tree as a window sees it, for a thread doing long work on it. It
/// reads with one [`view`](Self::view) for all of that work and keeps it
/// no longer than needed: while it reads, the tree takes in nothing new.
#[derive(Clone)]
pub struct TreeHandle {
    tree: SharedFsTree,
    lens: LensId,
}

impl TreeHandle {
    pub fn view(&self) -> TreeView<'_> {
        self.tree.view(self.lens)
    }

    /// The whole index – whatever this window leaves out –, read once:
    /// its view for the window is [`FsTree::view`] with [`Self::lens`].
    pub fn whole(&self) -> RwLockReadGuard<'_, FsTree> {
        self.tree.read()
    }

    pub fn lens(&self) -> LensId {
        self.lens
    }
}

/// The matches of a search, for the views that show only them: the hits
/// (a matching folder whole, with everything inside it) and what of them
/// lies below each folder.
#[derive(Clone)]
pub struct Matches {
    pub hits: Arc<std::collections::HashSet<NodeId>>,
    pub matched: Arc<std::collections::HashMap<NodeId, platzwart_core::search::Matched>>,
}

impl Matches {
    pub fn only(&self) -> platzwart_core::treemap::Only<'_> {
        platzwart_core::treemap::Only { hits: &self.hits, matched: &self.matched }
    }

    /// Tells one search's matches from another's.
    pub fn key(&self) -> usize {
        Arc::as_ptr(&self.matched) as usize
    }

    /// Whether `id` is a match or lies in a matching folder: it counts whole.
    pub fn whole(&self, tree: &TreeView, id: NodeId) -> bool {
        tree.ancestors_and_self(id).any(|a| self.hits.contains(&a))
    }

    /// Whether folder `id` holds matches.
    pub fn holds(&self, id: NodeId) -> bool {
        self.matched.get(&id).is_some_and(|m| m.files > 0 || m.bytes > 0)
    }
}

/// What a context-menu entry or shortcut asks the app to do. Commands on a
/// selected entry apply to the whole selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Open,
    OpenWith,
    Reveal,
    CopyPath,
    Rename,
    Trash,
    /// Delete for good, past the Recycle Bin (Shift+Del).
    Delete,
    Properties,
    /// Go to the parent of the folder shown in the list.
    Up,
    Copy,
    Cut,
    /// Paste into the given folder.
    Paste,
    /// Paste into the given folder, moving: the Finder's "Move Item Here"
    /// (⌥⌘V) – what was copied elsewhere moves, not only what was cut.
    MoveHere,
    /// Pin the folder to Quick access.
    Pin,
    /// Scan the folder again.
    Rescan,
    /// Pack the selection into an archive.
    Archive,
    /// Unpack the archives among the selection: next to them, or each into
    /// a new folder named after it.
    Extract { into_folder: bool },
    /// Read the archives among the selection through, checking them;
    /// nothing is written.
    TestArchives,
    /// Create a folder or file in the given folder (in the folder a file sits in).
    New(NewKind),
    /// A shell in the console panel, in the folder (or the folder a file sits in).
    OpenConsole,
    /// A terminal window of the system there.
    OpenTerminal,
    /// Decrypt an OpenPGP file (`.gpg`, `.pgp`) next to it.
    Decrypt,
    /// Open the selection with a program the user added to the menu (its
    /// place among them).
    RunProgram(usize),
}

/// The file command a key stands for – the same in the Files panel and in
/// the folder tree: Ctrl+C / X / V, Del (Shift+Del: for good) and F2. Ctrl
/// (or ⌘) counts only without Alt (Ctrl+Alt is AltGr, which types) and
/// without Shift. ⌘⌥V (Win+Alt+V, Super+Alt+V)
/// pastes moving, as in the Finder.
pub fn command_for_key(keystroke: &Keystroke) -> Option<Command> {
    let m = keystroke.modifiers;
    let ctrl = (m.control || m.platform) && !m.alt && !m.shift;
    let plain = !(m.control || m.platform || m.alt);
    match keystroke.key.as_str() {
        "c" if ctrl => Some(Command::Copy),
        "x" if ctrl => Some(Command::Cut),
        "v" if ctrl => Some(Command::Paste),
        "v" if m.platform && m.alt && !m.control && !m.shift => Some(Command::MoveHere),
        "delete" if plain && m.shift => Some(Command::Delete),
        "delete" if plain => Some(Command::Trash),
        "f2" if plain && !m.shift => Some(Command::Rename),
        _ => None,
    }
}

/// Runs a [`Command`]; set by the app on the views that offer menus.
pub type CommandHandler = Rc<dyn Fn(Command, NodeId, &mut Window, &mut App)>;

/// Renames an entry to a name typed in place (F2 in the Files panel).
pub type RenameHandler = Rc<dyn Fn(NodeId, String, &mut Window, &mut App)>;

/// The name of an entry just made ("New"), edited in place, is done:
/// `Some` keeps it under that name, `None` (Escape) takes it away again.
pub type NewNamedHandler = Rc<dyn Fn(NodeId, Option<String>, &mut Window, &mut App)>;

/// Files or folders dragged inside the app. Dropped on a folder they are
/// copied or moved there; dropped on Quick access, folders are pinned.
/// Cheap to copy: every row of a selection drawn offers it.
#[derive(Clone)]
pub struct DragEntries {
    pub nodes: Arc<[NodeId]>,
    /// Path and whether it is a directory, for drops and outside the
    /// window: found when first asked for (see [`Self::paths`]).
    paths: Arc<OnceLock<Vec<(PathBuf, bool)>>>,
    /// Where they are found then.
    tree: Option<TreeHandle>,
}

impl DragEntries {
    pub fn from_nodes(tree: &TreeView, nodes: Vec<NodeId>) -> Self {
        let paths: Vec<_> = nodes.iter().map(|&n| (tree.path(n), tree.node(n).is_dir())).collect();
        Self { nodes: nodes.into(), paths: Arc::new(OnceLock::from(paths)), tree: None }
    }

    /// Their paths are found only once they are dragged (dropped, or out
    /// of the window): a whole list may be selected.
    pub fn found_later(tree: TreeHandle, nodes: Vec<NodeId>) -> Self {
        Self { nodes: nodes.into(), paths: Arc::default(), tree: Some(tree) }
    }

    /// Path and whether it is a directory, of each.
    pub fn paths(&self) -> &[(PathBuf, bool)] {
        self.paths.get_or_init(|| {
            let Some(tree) = &self.tree else { return Vec::new() };
            let tree = tree.view();
            self.nodes.iter().map(|&n| (tree.path(n), tree.node(n).is_dir())).collect()
        })
    }

    /// Whether their paths were found already (tests).
    #[cfg(test)]
    pub fn paths_found(&self) -> bool {
        self.paths.get().is_some()
    }

    /// What the platform gets when the drag leaves the window (gpui hands
    /// it on where it can: macOS, Wayland): the files and folders.
    pub fn payload(&self) -> Option<ExternalDragPayload> {
        (!self.nodes.is_empty()).then(|| ExternalDragPayload::Files(FileDragPaths::new(self.paths().to_vec())))
    }

    pub fn label(&self) -> String {
        match self.nodes.len() {
            1 => self.paths().first().map_or_else(String::new, |(path, _)| {
                path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
            }),
            count => trn!(count, "{n} item", "{n} items"),
        }
    }
}

/// The little box following the pointer while dragging.
pub struct DragPreview {
    label: SharedString,
    /// How far into the dragged element it was grabbed.
    grabbed: Point<Pixels>,
}

/// Where the box sits from the pointer: right of the arrow, a little lower.
const BELOW_POINTER: Point<Pixels> = Point { x: px(14.), y: px(6.) };

impl DragPreview {
    /// The box where the element was grabbed, as gpui draws a drag: the
    /// dock's panels, moved like their tabs.
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self { label: label.into(), grabbed: Point::default() }
    }

    /// The box beside the pointer, for entries grabbed `grabbed` into their
    /// row – gpui draws a drag where its element was grabbed, which for a
    /// wide row is far from the pointer.
    pub fn at_pointer(label: impl Into<SharedString>, grabbed: Point<Pixels>) -> Self {
        Self { label: label.into(), grabbed: grabbed + BELOW_POINTER }
    }
}

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .pl(self.grabbed.x.max(px(0.)))
            .pt(self.grabbed.y.max(px(0.)))
            .child(
                div()
                    .debug_selector(|| "drag-preview".into())
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .text_color(theme.popover_foreground)
                    .text_sm()
                    .whitespace_nowrap()
                    .shadow_md()
                    .child(self.label.clone()),
            )
    }
}

/// [Esc] while dragging calls the drag off, whatever has the focus: nothing
/// is dropped when the button is let go, and the key does nothing else.
/// (Past the window's edge Windows drags, and its Esc does the same.)
pub fn cancel_drags_on_escape(cx: &mut App) -> Subscription {
    cx.intercept_keystrokes(|event, window, cx| {
        if event.keystroke.key == "escape" && cx.stop_active_drag(window) {
            cx.stop_propagation();
        }
    })
}

/// Where something was dropped.
#[derive(Clone, Copy, Debug)]
pub enum DropTarget {
    Folder(NodeId),
}

/// Copies or moves dropped paths; set by the app on the drop targets.
pub type DropHandler = Rc<dyn Fn(DropTarget, Vec<PathBuf>, &mut Window, &mut App)>;

/// The name to show for an entry: the tree's display name, with the
/// virtual root ("This PC") in the UI language.
pub fn display_name<'a>(tree: &'a TreeView, id: NodeId) -> &'a str {
    if Some(id) == tree.network() {
        tr!("Network")
    } else if id != tree.root() {
        tree.display_name(id)
    } else if cfg!(windows) {
        tr!("This PC")
    } else {
        tr!("Computer")
    }
}

/// Explorer-style type description.
pub fn type_name(tree: &TreeView, id: NodeId) -> String {
    let node = tree.node(id);
    if id == tree.root() {
        return String::new();
    }
    match tree.network_depth(id) {
        Some(0) => return tr!("Network").into(),
        Some(1) => return tr!("Computer").into(),
        Some(2) => return tr!("Shared folder").into(),
        _ => {}
    }
    if node.parent == tree.root() {
        return tr!("Drive").into();
    }
    match node.kind {
        NodeKind::Dir => tr!("File folder").into(),
        NodeKind::Link => tr!("Shortcut").into(),
        NodeKind::File => {
            let Some(ext) = extension(tree.name(id)) else { return tr!("File").into() };
            let known = match ext.as_str() {
                "txt" | "log" => tr!("Text Document"),
                "pdf" => tr!("PDF Document"),
                "exe" => tr!("Application"),
                "dll" => tr!("Application extension"),
                "zip" => tr!("Compressed (zipped) Folder"),
                "lnk" => tr!("Shortcut"),
                "doc" | "docx" => tr!("Word Document"),
                "xls" | "xlsx" => tr!("Excel Worksheet"),
                "ppt" | "pptx" => tr!("PowerPoint Presentation"),
                "md" => tr!("Markdown Document"),
                "html" | "htm" => tr!("HTML Document"),
                _ => return tr!("{ext} File", ext = ext.to_uppercase()),
            };
            known.into()
        }
    }
}

/// Lower-case extension, if the name has one (`.bashrc` has none).
pub fn extension(name: &str) -> Option<String> {
    name.rsplit_once('.').filter(|(stem, ext)| !stem.is_empty() && !ext.is_empty()).map(|(_, e)| e.to_lowercase())
}

/// Folders of Git repositories are named in a calm teal, with a branch
/// mark – not in Git's orange, which looked like a warning. Lighter on
/// dark backgrounds, darker on light ones, readable on both.
pub fn repository_color(cx: &App) -> Hsla {
    if cx.theme().mode.is_dark() { rgb(0x4E_C9_B0) } else { rgb(0x0E_86_6E) }.into()
}

/// Names of what the file system compresses: blue, as in Explorer.
pub fn compressed_color(cx: &App) -> Hsla {
    if cx.theme().mode.is_dark() { rgb(0x6C_A8_FF) } else { rgb(0x00_00_FF) }.into()
}

/// The branch mark after a repository's name.
pub fn repository_mark(cx: &App) -> impl IntoElement {
    gpui_kit::component::Icon::new(IconName::GitBranch)
        .size(rems(0.75))
        .flex_shrink_0()
        .text_color(repository_color(cx))
}

/// A symbol for the entry until (or where) the system icon is not available.
pub fn icon_for(tree: &TreeView, id: NodeId, expanded: bool) -> IconName {
    let node = tree.node(id);
    if id == tree.root() {
        return IconName::Monitor;
    }
    match tree.network_depth(id) {
        Some(0) => return IconName::Network,
        Some(1) => return IconName::Server,
        Some(2) => return IconName::FolderRoot,
        _ => {}
    }
    if node.parent == tree.root() {
        return IconName::HardDrive;
    }
    match node.kind {
        NodeKind::Dir if expanded => IconName::FolderOpen,
        NodeKind::Dir => IconName::Folder,
        NodeKind::Link => IconName::ExternalLink,
        NodeKind::File => match extension(tree.name(id)).as_deref() {
            Some("jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "svg" | "ico" | "heic" | "tif" | "tiff") => {
                IconName::Image
            }
            Some("mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "wma") => IconName::Music,
            Some("mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "m4v") => IconName::Film,
            Some("zip" | "7z" | "rar" | "tar" | "gz" | "zst" | "xz" | "bz2" | "cab" | "iso") => IconName::FileArchive,
            Some("xls" | "xlsx" | "csv" | "ods") => IconName::FileSpreadsheet,
            Some(
                "rs" | "js" | "ts" | "tsx" | "jsx" | "py" | "c" | "cpp" | "h" | "hpp" | "cs" | "java" | "go"
                | "json" | "toml" | "yaml" | "yml" | "xml" | "html" | "htm" | "css" | "sh" | "ps1" | "bat"
                | "cmd" | "sql",
            ) => IconName::FileCode,
            Some("txt" | "md" | "pdf" | "doc" | "docx" | "log" | "rtf" | "odt" | "ini" | "cfg") => {
                IconName::FileText
            }
            _ => IconName::File,
        },
    }
}

/// Date and time in local time, written the UI language's way (see
/// `i18n::date_format`); empty if unknown.
pub fn format_date(unix_seconds: i64) -> String {
    if unix_seconds <= 0 {
        return String::new();
    }
    chrono::DateTime::from_timestamp(unix_seconds, 0)
        .map(|t| t.with_timezone(&chrono::Local).format(crate::i18n::date_format()).to_string())
        .unwrap_or_default()
}

/// The day alone, as in [`format_date`]; empty if unknown.
pub fn format_day(unix_seconds: i64) -> String {
    let day = crate::i18n::date_format().trim_end_matches(" %H:%M");
    match chrono::DateTime::from_timestamp(unix_seconds, 0).filter(|_| unix_seconds > 0) {
        Some(t) => t.with_timezone(&chrono::Local).format(day).to_string(),
        None => String::new(),
    }
}

/// Explorer's date groups ("Today", "Yesterday", …), newest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DateGroup {
    Future,
    Today,
    Yesterday,
    EarlierThisWeek,
    LastWeek,
    EarlierThisMonth,
    LastMonth,
    EarlierThisYear,
    LongAgo,
    Unknown,
}

impl DateGroup {
    pub fn label(self) -> &'static str {
        match self {
            DateGroup::Future => tr!("In the future"),
            DateGroup::Today => tr!("Today"),
            DateGroup::Yesterday => tr!("Yesterday"),
            DateGroup::EarlierThisWeek => tr!("Earlier this week"),
            DateGroup::LastWeek => tr!("Last week"),
            DateGroup::EarlierThisMonth => tr!("Earlier this month"),
            DateGroup::LastMonth => tr!("Last month"),
            DateGroup::EarlierThisYear => tr!("Earlier this year"),
            DateGroup::LongAgo => tr!("A long time ago"),
            DateGroup::Unknown => tr!("Unknown"),
        }
    }

    /// The group of a timestamp, relative to `today` (local calendar).
    pub fn of(unix_seconds: i64, today: chrono::NaiveDate) -> Self {
        use chrono::{Datelike as _, Days, Months};
        if unix_seconds <= 0 {
            return DateGroup::Unknown;
        }
        let Some(date) = chrono::DateTime::from_timestamp(unix_seconds, 0)
            .map(|t| t.with_timezone(&chrono::Local).date_naive())
        else {
            return DateGroup::Unknown;
        };
        let week_start = today - Days::new(u64::from(today.weekday().num_days_from_monday()));
        let month_start = today.with_day(1).unwrap_or(today);
        let year_start = today.with_ordinal(1).unwrap_or(today);
        if date > today {
            DateGroup::Future
        } else if date == today {
            DateGroup::Today
        } else if Some(date) == today.pred_opt() {
            DateGroup::Yesterday
        } else if date >= week_start {
            DateGroup::EarlierThisWeek
        } else if date >= week_start - Days::new(7) {
            DateGroup::LastWeek
        } else if date >= month_start {
            DateGroup::EarlierThisMonth
        } else if month_start.checked_sub_months(Months::new(1)).is_some_and(|m| date >= m) {
            DateGroup::LastMonth
        } else if date >= year_start {
            DateGroup::EarlierThisYear
        } else {
            DateGroup::LongAgo
        }
    }
}

/// When an entry last changed, for grouping by recency: a file's own date,
/// a folder's newest change anywhere below it.
pub fn recency(tree: &TreeView, id: NodeId) -> i64 {
    let node = tree.node(id);
    if node.is_dir() { node.newest } else { node.modified }
}

#[cfg(test)]
mod tests {
    use super::{Command, DateGroup, command_for_key, extension};
    use gpui_kit::Keystroke;

    /// The same keys mean the same in the Files panel and the folder tree;
    /// Ctrl with Alt (AltGr) or Shift is no command.
    #[test]
    fn keys_for_commands() {
        let key = |text: &'static str| command_for_key(&Keystroke::parse(text).unwrap());
        assert_eq!(key("ctrl-c"), Some(Command::Copy));
        assert_eq!(key("ctrl-x"), Some(Command::Cut));
        assert_eq!(key("ctrl-v"), Some(Command::Paste));
        assert_eq!(key("delete"), Some(Command::Trash));
        assert_eq!(key("shift-delete"), Some(Command::Delete));
        assert_eq!(key("f2"), Some(Command::Rename));
        assert_eq!(key("ctrl-shift-c"), None);
        assert_eq!(key("ctrl-alt-v"), None, "AltGr types");
        assert_eq!(key("cmd-alt-v"), Some(Command::MoveHere));
        assert_eq!(key("cmd-alt-shift-v"), None);
        assert_eq!(key("ctrl-delete"), None);
        assert_eq!(key("c"), None);
    }

    #[test]
    fn date_groups() {
        use chrono::{NaiveDate, TimeZone as _};
        // Wednesday, 2026-12-16.
        let today = NaiveDate::from_ymd_opt(2026, 12, 16).unwrap();
        let at = |y, m, d| {
            chrono::Local.with_ymd_and_hms(y, m, d, 12, 0, 0).unwrap().timestamp()
        };
        assert_eq!(DateGroup::of(at(2026, 12, 16), today), DateGroup::Today);
        assert_eq!(DateGroup::of(at(2026, 12, 15), today), DateGroup::Yesterday);
        assert_eq!(DateGroup::of(at(2026, 12, 14), today), DateGroup::EarlierThisWeek); // Monday
        assert_eq!(DateGroup::of(at(2026, 12, 9), today), DateGroup::LastWeek);
        assert_eq!(DateGroup::of(at(2026, 12, 2), today), DateGroup::EarlierThisMonth);
        assert_eq!(DateGroup::of(at(2026, 11, 20), today), DateGroup::LastMonth);
        assert_eq!(DateGroup::of(at(2026, 3, 1), today), DateGroup::EarlierThisYear);
        assert_eq!(DateGroup::of(at(2025, 12, 31), today), DateGroup::LongAgo);
        assert_eq!(DateGroup::of(at(2027, 1, 1), today), DateGroup::Future);
        assert_eq!(DateGroup::of(0, today), DateGroup::Unknown);
        // On a Monday, yesterday (Sunday) is still "Yesterday", not last week.
        let monday = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        assert_eq!(DateGroup::of(at(2026, 12, 13), monday), DateGroup::Yesterday);
    }

    #[test]
    fn extensions() {
        assert_eq!(extension("a.TXT").as_deref(), Some("txt"));
        assert_eq!(extension(".bashrc"), None);
        assert_eq!(extension("noext"), None);
    }

    /// Repositories are named in teal, not in a warning red or orange, and
    /// readable on the background in light and dark alike (contrast at
    /// least 4.5 : 1).
    #[gpui_kit::test]
    fn repositories_are_teal_and_readable(cx: &mut gpui_kit::TestAppContext) {
        use super::repository_color;
        use crate::appearance::{Design, set};
        use gpui_kit::component::ActiveTheme as _;
        use gpui_kit::{AppContext as _, Bounds, Context, Hsla, IntoElement, Render, Rgba, Window, WindowBounds, WindowOptions, div, point, px, size};

        struct Blank;
        impl Render for Blank {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
            }
        }
        fn luminance(color: Hsla) -> f32 {
            let c = Rgba::from(color);
            let lin = |v: f32| if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
            0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
        }

        cx.update(gpui_kit::init);
        let window = cx.update(|cx| {
            let bounds = Bounds { origin: point(px(0.), px(0.)), size: size(px(200.), px(100.)) };
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| Blank)).expect("test window").0
        });
        cx.update_window(window, |_, window, cx| {
            for design in [Design::Light, Design::Dark] {
                set(design, window, cx);
                let (color, background) = (repository_color(cx), cx.theme().background);
                let hue = color.h * 360.;
                assert!((150. ..=190.).contains(&hue), "{design:?}: teal, not {hue}°");
                let (a, b) = (luminance(color), luminance(background));
                let contrast = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                assert!(contrast >= 4.5, "{design:?}: contrast {contrast}");
            }
        })
        .unwrap();
    }
}

/// What "New" can create.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NewKind {
    Folder,
    Text,
    Markdown,
    Json,
    Empty,
}

impl NewKind {
    pub const ALL: [NewKind; 5] = [NewKind::Folder, NewKind::Text, NewKind::Markdown, NewKind::Json, NewKind::Empty];

    /// The entry in the "New" menu; the spaces line up the shortcuts.
    pub fn menu_label(self) -> &'static str {
        match self {
            NewKind::Folder => tr!("Folder                    Ctrl+Shift+N"),
            NewKind::Text => tr!("Text Document           Ctrl+Alt+N"),
            NewKind::Markdown => tr!("Markdown Document"),
            NewKind::Json => tr!("JSON File"),
            NewKind::Empty => tr!("Empty File"),
        }
    }

    /// The name suggested for the new entry (Explorer's, in the UI language).
    pub fn default_name(self) -> &'static str {
        match self {
            NewKind::Folder => tr!("New folder"),
            NewKind::Text => tr!("New Text Document.txt"),
            NewKind::Markdown => tr!("New document.md"),
            NewKind::Json => tr!("New file.json"),
            NewKind::Empty => tr!("New file"),
        }
    }

    pub fn content(self) -> &'static [u8] {
        match self {
            NewKind::Json => b"{}\n",
            _ => b"",
        }
    }
}

/// "New ▸" for a context menu: creates in `folder`.
pub fn new_submenu(handler: CommandHandler, folder: NodeId, window: &mut Window, cx: &mut App) -> PopupMenuItem {
    let menu = PopupMenu::build(window, cx, move |menu, _, _| {
        NewKind::ALL.iter().fold(menu, |menu, &kind| {
            let handler = handler.clone();
            let label = kind.menu_label();
            let item = crate::menu_custom::item(crate::menu_custom::Entry::in_new(label), label, None, None);
            menu.item(item.on_click(move |_, window, cx| {
                handler(Command::New(kind), folder, window, cx)
            }))
        })
    });
    PopupMenuItem::submenu(tr!("New"), menu)
}
