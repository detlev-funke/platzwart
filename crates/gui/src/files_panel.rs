//! The Files panel: the file table, or for "This PC" an overview of the
//! drives with their used and free space.
//!
//! Keys (Explorer): ↑ ↓ Home End (with ⇧ to extend), Ctrl+A, Enter opens,
//! Del to the recycle bin (Shift+Del: for good), F2 renames, ⌫ goes up, Ctrl+C/X/V clipboard.
//! Letters jump to the first entry starting with them (see `type_ahead`),
//! the space bar shows the file over the whole window.
//!
//! As tiles (see `tiles`), the entries are pictures in a grid: ← → ↑ ↓ move
//! through it, Ctrl + mouse wheel changes their size.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::actions::{SelectDown, SelectFirst, SelectLast, SelectPageDown, SelectPageUp, SelectUp};
use gpui_kit::component::table::TableState;
use gpui_kit::component::input::Input;
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::browse::{DriveInfo, DriveKind};
use platzwart_core::{NodeId, format};

use crate::file_list::{FileList, Move};
use crate::tiles::{self, SharedThumbs, ThumbCache};
use crate::type_ahead::{self, TypeAhead};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use crate::model::{Command, CommandHandler, DragEntries, DropHandler, DropTarget, SharedTree};
use crate::remote_panel::DragRemote;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Selectable as _, Sizable as _};

pub enum FilesEvent {
    /// The user clicked into this panel or toggled its pin.
    Activated,
    /// [Space]: the file in the preview, over the whole window.
    Fullscreen,
    /// Files were marked (or unmarked) on a list – or, with a message, not.
    Marked(Option<String>),
}

impl EventEmitter<FilesEvent> for FilesPanel {}

pub struct FilesPanel {
    table: Entity<TableState<FileList>>,
    tree: Option<SharedTree>,
    drives: Vec<DriveInfo>,
    on_command: Option<CommandHandler>,
    on_drop: Option<DropHandler>,
    /// A pinned panel keeps its folder; navigation opens another panel.
    pub pinned: bool,
    thumbs: Option<SharedThumbs>,
    tile_scroll: UniformListScrollHandle,
    /// Where the tiles were drawn last (for how many fit in a row).
    tiles_area: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Tiles per row, as drawn last.
    tile_columns: usize,
    /// The tile right-clicked (`None`: the empty area).
    menu_node: Rc<Cell<Option<NodeId>>>,
    /// The letters typed to jump to an entry.
    typing: TypeAhead,
    _observe: Subscription,
}

impl FilesPanel {
    pub fn new(table: Entity<TableState<FileList>>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&table, |_, _, cx| cx.notify());
        Self {
            table,
            tree: None,
            drives: Vec::new(),
            on_command: None,
            on_drop: None,
            pinned: false,
            thumbs: None,
            tile_scroll: UniformListScrollHandle::new(),
            tiles_area: Rc::new(Cell::new(None)),
            tile_columns: 1,
            menu_node: Rc::new(Cell::new(None)),
            typing: TypeAhead::default(),
            _observe: observe,
        }
    }

    pub fn set_thumbs(&mut self, thumbs: SharedThumbs) {
        self.thumbs = Some(thumbs);
    }

    /// Whether the entries show as tiles (chosen per folder, not in "This PC").
    fn shows_tiles(&self, cx: &App) -> bool {
        self.table.read(cx).delegate().shows_tiles()
    }

    pub fn set_drop_handler(&mut self, handler: DropHandler) {
        self.on_drop = Some(handler);
    }

    /// Something dropped on the list background goes into the folder shown.
    /// The folder the list shows, on disk (none on "This PC").
    fn shown_folder_path(&self, cx: &App) -> Option<std::path::PathBuf> {
        let list = self.table.read(cx).delegate();
        match list.mode() {
            crate::file_list::ListMode::Folder(id) if *id != 0 => list.path_of(*id),
            _ => None,
        }
    }

    fn drop_into_current(&self, paths: Vec<std::path::PathBuf>, window: &mut Window, cx: &mut App) {
        let folder = match self.table.read(cx).delegate().mode() {
            crate::file_list::ListMode::Folder(id) if *id != 0 => *id,
            _ => return,
        };
        if let Some(handler) = self.on_drop.clone() {
            window.defer(cx, move |window, cx| handler(DropTarget::Folder(folder), paths, window, cx));
        }
    }

    pub fn set_command_handler(&mut self, handler: CommandHandler) {
        self.on_command = Some(handler);
    }

    pub fn set_tree(&mut self, tree: SharedTree, drives: Vec<DriveInfo>, cx: &mut Context<Self>) {
        self.tree = Some(tree);
        self.drives = drives;
        cx.notify();
    }

    fn run(&self, command: Command, node: NodeId, window: &mut Window, cx: &mut App) {
        if let Some(handler) = self.on_command.clone() {
            window.defer(cx, move |window, cx| handler(command, node, window, cx));
        }
    }

    /// The entry a key's command is given, the app taking the selection
    /// from it (see `Platzwart::targets`): the cursor if it is selected,
    /// else the first selected; with nothing selected, the cursor.
    fn command_target(&self, cx: &App) -> Option<NodeId> {
        let list = self.table.read(cx).delegate();
        let selection = list.selection();
        list.cursor().filter(|c| selection.is_empty() || selection.contains(c)).or_else(|| selection.first().copied())
    }

    /// The selected files (or the one at the cursor) on list `list`, or
    /// off it if all are on it.
    fn mark(&mut self, list: &'static str, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let paths: Vec<std::path::PathBuf> = {
            let table = self.table.read(cx);
            let list = table.delegate();
            let mut nodes = list.selection();
            if nodes.is_empty() {
                nodes.extend(list.cursor());
            }
            let tree = tree.borrow();
            nodes.into_iter().filter(|&n| !tree.node(n).is_dir()).map(|n| tree.path(n)).collect()
        };
        if paths.is_empty() {
            return;
        }
        // Written on a thread; said when done.
        let panel = cx.weak_entity();
        crate::marks::toggle_soon(paths, list, cx, move |result, cx| {
            let error = result.err().map(|err| tr!("Could not write the list: {error}", error = err));
            panel
                .update(cx, |panel, cx| {
                    panel.table.update(cx, |_, cx| cx.notify());
                    cx.emit(FilesEvent::Marked(error));
                    cx.notify();
                })
                .ok();
        });
    }

    /// The next (`delta` 1) or previous (-1) file, past folders – the
    /// preview in full screen goes through the list so. Stays at the ends.
    pub fn step_to_file(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let count = self.table.read(cx).delegate().len();
        let start = self.table.read(cx).delegate().cursor();
        for _ in 0..count.max(1) {
            let before = self.table.read(cx).delegate().cursor();
            self.move_selection(delta, Move::Select, cx);
            let now = self.table.read(cx).delegate().cursor();
            if now.is_some_and(|n| !tree.borrow().node(n).is_dir()) {
                return;
            }
            if now == before {
                break;
            }
        }
        // No file that way: back to where it was.
        if let Some(start) = start {
            self.table.update(cx, |t, cx| {
                t.delegate_mut().select_only(start);
                cx.notify();
            });
        }
    }

    /// One of the table's moves (see the actions bound in `render`) – not
    /// while a name is edited, where they belong to its text field.
    fn on_move_action(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.table.read(cx).delegate().is_editing() {
            return;
        }
        self.typing.clear();
        self.move_selection(delta, Move::Select, cx);
        cx.stop_propagation();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        // While a column's value filter is open, the keys are its own.
        if self.table.read(cx).delegate().value_filter_open() {
            return;
        }
        // While a name is edited in place, the keys belong to its text field;
        // Escape stops editing.
        if self.table.read(cx).delegate().is_editing() {
            if keystroke.key == "escape" {
                self.table.update(cx, |t, cx| crate::file_list::cancel_edit(t, window, cx));
                cx.stop_propagation();
            }
            return;
        }
        let ctrl = keystroke.modifiers.control || keystroke.modifiers.platform;
        let shift = keystroke.modifiers.shift;
        let tiled = self.shows_tiles(cx);
        let columns = self.tile_columns.max(1) as isize;
        let page = if tiled { columns * 3 } else { PAGE_ROWS };

        let current_folder = match self.table.read(cx).delegate().mode() {
            crate::file_list::ListMode::Folder(id) => *id,
            crate::file_list::ListMode::Flat(_) => 0,
        };
        let cursor = self.table.read(cx).delegate().cursor();
        let movement = match keystroke.key.as_str() {
            "down" if tiled => Some(columns),
            "up" if tiled => Some(-columns),
            "right" if tiled => Some(1),
            "left" if tiled => Some(-1),
            "down" => Some(1),
            "up" => Some(-1),
            "pagedown" => Some(page),
            "pageup" => Some(-page),
            "home" => Some(isize::MIN / 2),
            "end" => Some(isize::MAX / 2),
            _ => None,
        };
        if let Some(delta) = movement {
            // Shift extends the selection, Ctrl moves only the cursor.
            let how = if shift {
                Move::Extend
            } else if ctrl {
                Move::Cursor
            } else {
                Move::Select
            };
            self.typing.clear();
            self.move_selection(delta, how, cx);
            cx.stop_propagation();
            return;
        }
        // Ctrl+Space: the entry at the cursor joins the selection or leaves it.
        if keystroke.key == "space" && ctrl {
            self.table.update(cx, |t, cx| {
                if t.delegate_mut().toggle_cursor() {
                    cx.notify();
                }
            });
            cx.stop_propagation();
            return;
        }

        // [^], [1] … [9]: the selected files (or the one at the cursor) on that list, or off it.
        if let Some(list) = crate::marks::list_of_key(&keystroke.key).filter(|_| !ctrl && !keystroke.modifiers.alt) {
            self.mark(list, cx);
            cx.stop_propagation();
            return;
        }
        // Letters (and a space within a word): to the first entry starting so.
        let now = std::time::Instant::now();
        if let Some(text) = type_ahead::typed(keystroke, self.typing.in_progress(now)) {
            let word = self.typing.push(text, now).to_owned();
            self.jump_to(&word, cx);
            cx.stop_propagation();
            return;
        }
        // Any other key ends the word.
        self.typing.clear();
        if keystroke.key == "space" && !ctrl && !shift && !keystroke.modifiers.alt {
            cx.emit(FilesEvent::Activated);
            cx.emit(FilesEvent::Fullscreen);
            cx.stop_propagation();
            return;
        }
        // Ctrl+C / X / V, Del (Shift+Del: for good) and F2: on what is
        // selected – even with the cursor moved off it with Ctrl, as in
        // Explorer –, with nothing selected on the entry at the cursor;
        // pasting, into the folder shown.
        if let Some(command) = crate::model::command_for_key(keystroke) {
            let target = if matches!(command, Command::Paste | Command::MoveHere) { Some(current_folder) } else { self.command_target(cx) };
            if let Some(node) = target {
                self.run(command, node, window, cx);
                cx.stop_propagation();
            }
            return;
        }
        let command = match (keystroke.key.as_str(), ctrl) {
            ("a", true) => {
                self.table.update(cx, |t, cx| {
                    t.delegate_mut().select_all();
                    cx.notify();
                });
                cx.stop_propagation();
                return;
            }
            ("escape", _) => {
                self.table.update(cx, |t, cx| {
                    t.delegate_mut().clear_selection();
                    cx.notify();
                });
                return;
            }
            ("backspace", _) => (Command::Up, Some(current_folder)),
            ("enter", _) => (Command::Open, cursor),
            _ => return,
        };
        if let (command, Some(node)) = command {
            self.run(command, node, window, cx);
            cx.stop_propagation();
        }
    }

    /// The first entry whose name starts with `word` (see `type_ahead::pick`)
    /// selected and in sight; none such: as it was.
    fn jump_to(&mut self, word: &str, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let tiled = self.shows_tiles(cx);
        let target = {
            let list = self.table.read(cx).delegate();
            // In the order shown: the tiles show every entry, the table not
            // those of folded groups.
            let shown = if tiled { list.entries().to_vec() } else { list.shown() };
            let current = list.cursor().and_then(|c| shown.iter().position(|&n| n == c));
            let tree = tree.borrow();
            type_ahead::pick(word, shown.iter().map(|&n| tree.display_name(n)), current).map(|ix| shown[ix])
        };
        let Some(node) = target else { return };
        let columns = self.tile_columns.max(1);
        let tile_scroll = self.tile_scroll.clone();
        self.table.update(cx, |table, cx| {
            table.delegate_mut().select_only(node);
            if tiled {
                let at = table.delegate().entries().iter().position(|&e| e == node).unwrap_or(0);
                tile_scroll.scroll_to_item(at / columns, ScrollStrategy::Center);
            } else if let Some(row) = table.delegate().row_of(node) {
                let visible = table.visible_range().rows().clone();
                if !visible.contains(&row) || row + 1 >= visible.end {
                    table.scroll_to_row(row, cx);
                }
            }
            cx.notify();
        });
    }

    /// ↑ ↓ (and page, Home, End): the cursor moves by `delta` entries, and
    /// with it the selection as `how` says; the list scrolls along.
    fn move_selection(&mut self, delta: isize, how: Move, cx: &mut Context<Self>) {
        let tiled = self.shows_tiles(cx);
        let columns = self.tile_columns.max(1);
        let tile_scroll = self.tile_scroll.clone();
        self.table.update(cx, |table, cx| {
            if let Some(row) = table.delegate_mut().move_cursor(delta, how) {
                if tiled {
                    let list = table.delegate();
                    let at = list.cursor().and_then(|c| list.entries().iter().position(|&e| e == c)).unwrap_or(0);
                    tile_scroll.scroll_to_item(at / columns, ScrollStrategy::Nearest);
                } else {
                    let visible = table.visible_range().rows().clone();
                    if !visible.contains(&row) || row + 1 >= visible.end {
                        table.scroll_to_row(row, cx);
                    }
                }
            }
            cx.notify();
        });
    }

    fn render_this_pc(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let Some(tree) = self.tree.clone() else { return div().into_any_element() };
        let tree = tree.borrow();
        let list = self.table.read(cx).delegate();
        let tiles = self.drives.iter().enumerate().map(|(ix, drive)| {
            // The node if this drive is scanned, or the folder a subst drive stands for.
            let node = tree
                .find_path(drive.subst_of.as_deref().unwrap_or(&drive.root))
                .or_else(|| drive.same_volume_as.as_deref().and_then(|p| tree.find_path(p)));
            let used_share = match (drive.total, drive.free) {
                (Some(total), Some(free)) if total > 0 => (total - free) as f32 / total as f32,
                _ => 0.0,
            };
            let bar_color = if used_share > 0.9 { theme.danger } else { theme.primary };
            let space = match (drive.total, drive.free) {
                (Some(total), Some(free)) => {
                    tr!("{free} free of {total}", free = format::bytes(free), total = format::bytes(total))
                }
                _ => String::new(),
            };
            let note = if let Some(target) = &drive.subst_of {
                tr!("Points to {path}", path = target.display())
            } else if let Some(same) = &drive.same_volume_as {
                tr!("Same drive as {drive}", drive = same.display())
            } else if drive.kind == DriveKind::Network && node.is_none_or(|n| tree.node(n).on_demand) {
                tr!("Network drive – read when opened").to_string()
            } else if let Some(node) = node.filter(|&n| drive.scanned() || drive.kind == DriveKind::Network && !tree.node(n).on_demand) {
                let scanned = tree.node(node);
                trn!(
                    scanned.files,
                    "Scanned: {size} in {n} file",
                    "Scanned: {size} in {n} files",
                    size = format::bytes(scanned.size)
                )
            } else {
                tr!("Not scanned").to_string()
            };
            let icon = match drive.kind {
                DriveKind::Network => IconName::Cloud,
                DriveKind::Removable => IconName::Usb,
                _ => IconName::HardDrive,
            };

            h_flex()
                .id(("drive", ix))
                .debug_selector(move || format!("drive-{ix}"))
                .w(px(300.))
                .p_2()
                .gap_3()
                .rounded_md()
                .cursor_pointer()
                .hover(|s| s.bg(theme.list_hover))
                .child(Icon::new(icon).size(px(36.)).text_color(theme.muted_foreground))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(0.))
                        .gap_1()
                        .child(div().text_sm().overflow_hidden().text_ellipsis().whitespace_nowrap().child(drive.label.clone()))
                        .child(
                            div()
                                .h(px(14.))
                                .w_full()
                                .bg(theme.muted)
                                .border_1()
                                .border_color(theme.border)
                                .child(div().h_full().w(relative(used_share)).bg(bar_color)),
                        )
                        .when(!space.is_empty(), |this| {
                            this.child(div().text_xs().text_color(theme.muted_foreground).child(space))
                        })
                        .child(div().text_xs().text_color(theme.muted_foreground).child(note)),
                )
                // Like a folder: a click selects the drive, a double-click opens it.
                .when_some(node, |this, node| {
                    this.when(list.is_selected(node), |this| this.bg(theme.list_active)).on_click(cx.listener(
                        move |this, event: &ClickEvent, window, cx| {
                            if event.click_count() >= 2 {
                                this.run(Command::Open, node, window, cx);
                                return;
                            }
                            this.table.update(cx, |t, cx| {
                                t.focus_handle(cx).focus(window, cx);
                                t.delegate_mut().click(node, event.modifiers());
                                cx.notify();
                            });
                        },
                    ))
                })
        });

        // The network: its computers and their shares, read when opened.
        let network = tree.network().map(|node| {
            h_flex()
                .id("network")
                .debug_selector(|| "network".into())
                .w(px(300.))
                .p_2()
                .gap_3()
                .rounded_md()
                .cursor_pointer()
                .hover(|s| s.bg(theme.list_hover))
                .when(list.is_selected(node), |this| this.bg(theme.list_active))
                .child(Icon::new(IconName::Network).size(px(36.)).text_color(theme.muted_foreground))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(0.))
                        .gap_1()
                        .child(div().text_sm().child(tr!("Network")))
                        .child(div().text_xs().text_color(theme.muted_foreground).child(tr!("Computers and shared folders nearby"))),
                )
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    if event.click_count() >= 2 {
                        this.run(Command::Open, node, window, cx);
                        return;
                    }
                    this.table.update(cx, |t, cx| {
                        t.focus_handle(cx).focus(window, cx);
                        t.delegate_mut().click(node, event.modifiers());
                        cx.notify();
                    });
                }))
        });

        v_flex()
            .id("this-pc")
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(theme.primary)
                    .child(tr!("Devices and drives ({n})", n = self.drives.len())),
            )
            .child(h_flex().flex_wrap().gap_3().children(tiles))
            .when_some(network, |this, network| {
                this.child(div().text_sm().text_color(theme.primary).child(tr!("Network"))).child(h_flex().flex_wrap().gap_3().child(network))
            })
            .into_any_element()
    }
}

impl Focusable for FilesPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.table.focus_handle(cx)
    }
}

impl Render for FilesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Sorted by what photos tell: as more are read, the order follows.
        if self.table.read(cx).delegate().sorts_by_photos() {
            crate::photos::watch(cx);
            if self.table.read(cx).delegate().photos_arrived() {
                self.table.update(cx, |t, cx| {
                    t.delegate_mut().rebuild();
                    cx.notify();
                });
            }
        }
        let this_pc = self.table.read(cx).delegate().is_this_pc();
        let tiled = self.shows_tiles(cx);
        // The rubber band while marking, drawn over everything at the pointer.
        let band = self.table.read(cx).delegate().band().map(|bounds| {
            let accent = cx.theme().primary;
            deferred(
                anchored().position(bounds.origin).child(
                    div()
                        .w(bounds.size.width)
                        .h(bounds.size.height)
                        .bg(accent.opacity(0.12))
                        .border_1()
                        .border_color(accent.opacity(0.6)),
                ),
            )
            .with_priority(2)
        });
        let content = div()
            .id("files-panel")
            .relative()
            .flex_1()
            .min_h(px(0.))
            .w_full()
            // The same text size as the folder tree.
            .text_sm()
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.on_key(event, window, cx)))
            // The table binds ↑ ↓ Page Home End to actions of its own, which
            // come before the keys themselves: they move our selection.
            .capture_action(cx.listener(|this, _: &SelectUp, _, cx| this.on_move_action(-1, cx)))
            .capture_action(cx.listener(|this, _: &SelectDown, _, cx| this.on_move_action(1, cx)))
            .capture_action(cx.listener(|this, _: &SelectPageUp, _, cx| this.on_move_action(-PAGE_ROWS, cx)))
            .capture_action(cx.listener(|this, _: &SelectPageDown, _, cx| this.on_move_action(PAGE_ROWS, cx)))
            .capture_action(cx.listener(|this, _: &SelectFirst, _, cx| this.on_move_action(isize::MIN / 2, cx)))
            .capture_action(cx.listener(|this, _: &SelectLast, _, cx| this.on_move_action(isize::MAX / 2, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    let tiled = this.shows_tiles(cx);
                    this.table.update(cx, |t, cx| {
                        // Between the tiles: the selection goes (with Ctrl it stays).
                        if tiled {
                            if !(event.modifiers.control || event.modifiers.platform) {
                                t.delegate_mut().clear_selection();
                            }
                            t.focus_handle(cx).focus(window, cx);
                            cx.notify();
                        } else {
                            // Below the rows too: the keys go to this list.
                            t.focus_handle(cx).focus(window, cx);
                            if t.delegate_mut().background_pressed(event.modifiers, event.position) {
                                cx.notify();
                            }
                        }
                    });
                }),
            )
            // The rubber band follows the pointer, also over the empty area.
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.table.update(cx, |t, cx| {
                    if t.delegate_mut().move_band(event.position, event.pressed_button) {
                        cx.notify();
                    }
                });
            }))
            // A band selection started below the rows ends where the button goes up.
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    this.table.update(cx, |t, cx| {
                        t.delegate_mut().end_marquee();
                        cx.notify();
                    });
                }),
            )
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.drop_into_current(paths.paths().to_vec(), window, cx)
            }))
            .on_drop(cx.listener(|this, entries: &DragEntries, window, cx| {
                let paths = entries.paths().iter().map(|(p, _)| p.clone()).collect();
                this.drop_into_current(paths, window, cx)
            }))
            // From a remote host: downloaded into the folder shown.
            .on_drop(cx.listener(|this, drag: &DragRemote, _, cx| {
                if let Some(folder) = this.shown_folder_path(cx) {
                    drag.download_to(folder, cx);
                }
            }))
            .map(|this| {
                if this_pc {
                    this.child(self.render_this_pc(cx))
                } else if tiled {
                    this.child(self.render_tiles(window, cx))
                } else {
                    let row = crate::tables::row_height(cx);
                    let table = self.table.clone();
                    // Titles have menus of their own; for rows and below
                    // them the table has none and leaves it to this one
                    // (a row's noted by the table, see `FileList::context_menu`).
                    this.child(
                        crate::tables::table(&self.table, cx)
                            .id("table-area")
                            .size_full()
                            .context_menu(move |menu, window, cx| match table.update(cx, |t, _| t.delegate_mut().take_menu_row()) {
                                Some(node) => crate::file_list::row_menu(table.clone(), node, menu, window, cx),
                                None => table.update(cx, |t, cx| t.delegate_mut().background_menu(menu, window, cx)),
                            }),
                    )
                    .child(self.render_columns_button(row, cx))
                }
            });

        v_flex()
            .size_full()
            // Any click makes this the panel the app works with.
            .capture_any_mouse_down(cx.listener(|_, _: &MouseDownEvent, _, cx| cx.emit(FilesEvent::Activated)))
            .child(content)
            .children(band)
    }
}

/// After a wheel notch (`lines` > 0: up) the list scrolled to `scrolled`
/// pixels: the row it lands on, the next row edge that way (`None`: none).
fn snapped_row(scrolled: f32, row: f32, lines: f32) -> Option<usize> {
    if lines == 0. || row <= 0. {
        return None;
    }
    let at = scrolled.max(0.) / row;
    // Already at an edge (within a pixel): there.
    let edge = if (at - at.round()).abs() * row < 1. { at.round() } else if lines < 0. { at.ceil() } else { at.floor() };
    Some(edge as usize)
}

/// Rows Page Up and Page Down move in the table.
const PAGE_ROWS: isize = 20;

impl FilesPanel {
    /// At the right end of the column titles: show and hide columns.
    fn render_columns_button(&self, header_height: Pixels, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let table = self.table.clone();
        h_flex()
            .absolute()
            .top_0()
            .right_0()
            .h(header_height)
            .px_1()
            .bg(theme.table_head)
            .border_l_1()
            .border_b_1()
            .border_color(theme.table_row_border)
            .child(
                Button::new("columns")
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(IconName::Columns3))
                    .tooltip(tr!("Show or hide columns"))
                    .dropdown_menu(move |menu, _, cx| {
                        let choices = table.read(cx).delegate().column_choices();
                        choices.into_iter().fold(menu, |menu, (id, title, shown)| {
                            let table = table.clone();
                            menu.item(PopupMenuItem::new(title).checked(shown).disabled(id == "Name").on_click(
                                move |_, _, cx| {
                                    table.update(cx, |t, cx| {
                                        t.delegate_mut().toggle_column(id);
                                        t.refresh(cx);
                                        cx.notify();
                                    });
                                },
                            ))
                        })
                    }),
            )
            .into_any_element()
    }
}

/// Room around a tile's picture, and between tiles.
const TILE_PAD: f32 = 10.0;
const TILE_GAP: f32 = 6.0;
/// Below the picture: two lines of name.
const TILE_LABEL: f32 = 34.0;

impl FilesPanel {
    /// The entries as tiles in rows, as many per row as fit.
    fn render_tiles(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let width = self.tiles_area.get().map_or(px(800.), |b| b.size.width);
        // The tile's share of the width, up to one tile across.
        let min_edge = f32::from(crate::zoom::scaled(tiles::MIN_EDGE, cx));
        let size = px(tiles::view().edge(f32::from(width), TILE_PAD, TILE_GAP, min_edge));
        let tile_width = size + px(2. * TILE_PAD);
        let columns = (f32::from(width - px(2. * TILE_PAD) + px(TILE_GAP)) / f32::from(tile_width + px(TILE_GAP))).floor().max(1.) as usize;
        self.tile_columns = columns;
        let count = self.table.read(cx).delegate().len();
        let rows = count.div_ceil(columns);
        let pixels = f32::from(size) * window.scale_factor();
        let list = uniform_list(
            "tiles",
            rows,
            cx.processor(move |this, range: Range<usize>, _, cx| this.render_tile_rows(range, columns, size, pixels, cx)),
        )
        .track_scroll(&self.tile_scroll)
        .size_full();
        let area = self.tiles_area.clone();
        let (menu_node, table) = (self.menu_node.clone(), self.table.clone());
        let focus = self.table.focus_handle(cx);
        div()
            .id("tiles-area")
            .track_focus(&focus)
            .relative()
            .size_full()
            .pt(px(TILE_PAD))
            // A right click on the empty area is for the folder shown.
            .capture_any_mouse_down({
                let menu_node = menu_node.clone();
                move |_, _, _| menu_node.set(None)
            })
            // Ctrl + wheel: larger or smaller tiles; a notch of the wheel: one
            // row on (at full width one picture) – the list has scrolled
            // already, now it lands on the row's edge. A touchpad scrolls freely.
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                if event.modifiers.control || event.modifiers.platform {
                    let delta = f32::from(event.delta.pixel_delta(px(20.)).y);
                    if delta != 0.0 {
                        tiles::set_view(tiles::view().scaled(delta.signum()));
                        cx.stop_propagation();
                        cx.notify();
                    }
                    return;
                }
                let ScrollDelta::Lines(lines) = event.delta else { return };
                let state = this.tile_scroll.0.borrow();
                let Some(row) = state.last_item_size.map(|s| f32::from(s.item.height)).filter(|h| *h > 0.) else { return };
                let scrolled = -f32::from(state.base_handle.offset().y);
                drop(state);
                if let Some(target) = snapped_row(scrolled, row, lines.y) {
                    this.tile_scroll.scroll_to_item(target, ScrollStrategy::Top);
                    cx.notify();
                }
            }))
            .child(list)
            // Another width fits another number of tiles: drawn again at once.
            .child(
                canvas(
                    move |bounds, window, _| {
                        let width_changed = area.get().is_none_or(|old| old.size.width != bounds.size.width);
                        area.set(Some(bounds));
                        if width_changed {
                            window.refresh();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .vertical_scrollbar(&self.tile_scroll)
            .context_menu(move |menu, window, cx| match menu_node.get() {
                Some(node) => crate::file_list::row_menu(table.clone(), node, menu, window, cx),
                // Between the tiles: for the folder shown.
                None => table.update(cx, |t, cx| t.delegate_mut().background_menu(menu, window, cx)),
            })
            .into_any_element()
    }

    fn render_tile_rows(&mut self, range: Range<usize>, columns: usize, size: Pixels, pixels: f32, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(tree) = self.tree.clone() else { return Vec::new() };
        let entries: Vec<(usize, NodeId, bool)> = {
            let table = self.table.read(cx);
            let list = table.delegate();
            let all = list.entries();
            let from = (range.start * columns).min(all.len());
            let to = (range.end * columns).min(all.len());
            all[from..to].iter().enumerate().map(|(ix, &n)| (from + ix, n, list.is_selected(n))).collect()
        };
        let class = tiles::size_class(pixels);
        let height = size + px(2. * TILE_PAD + TILE_LABEL);
        entries
            .chunks(columns)
            .enumerate()
            .map(|(row, chunk)| {
                let tiles: Vec<AnyElement> =
                    chunk.iter().map(|&(ix, node, selected)| self.render_tile(&tree, ix, node, selected, size, class, cx)).collect();
                h_flex()
                    .id(("tile-row", range.start + row))
                    .h(height + px(TILE_GAP))
                    .px(px(TILE_PAD))
                    .gap(px(TILE_GAP))
                    .items_start()
                    .children(tiles)
                    .into_any_element()
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_tile(
        &self,
        tree: &SharedTree,
        ix: usize,
        node: NodeId,
        selected: bool,
        size: Pixels,
        class: u32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let (path, name, is_dir, modified, repository, compressed, fallback, drag) = {
            let tree = tree.borrow();
            let n = tree.node(node);
            (
                tree.path(node),
                crate::model::display_name(&tree, node).to_string(),
                n.is_dir(),
                n.modified,
                n.repository,
                n.compressed,
                crate::model::icon_for(&tree, node, false),
                DragEntries::from_nodes(&tree, vec![node]),
            )
        };
        let picture = self.thumbs.as_ref().and_then(|thumbs| ThumbCache::get(thumbs, &path, class, modified, cx));
        let picture: AnyElement = match picture {
            Some(image) => img(image).max_w(size).max_h(size).object_fit(ObjectFit::Contain).into_any_element(),
            None => Icon::new(fallback)
                .size(size * 0.45)
                .text_color(if is_dir { theme.primary } else { theme.muted_foreground })
                .into_any_element(),
        };
        let (table, menu_node) = (self.table.clone(), self.menu_node.clone());
        let accent = theme.accent;
        // The cursor moved with Ctrl, on a tile not selected: a frame.
        let framed = self.table.read(cx).delegate().framed() == Some(node);
        // Being named in place (F2, or just made): a text field for the name.
        let editing = self.table.read(cx).delegate().editing_input(node);
        // The lists it is marked for, at the picture's top left.
        let marks = if is_dir { None } else { crate::marks::badges(&crate::marks::lists_shown(&path, cx), cx) };
        v_flex()
            .id(("tile", node as usize))
            .debug_selector(|| format!("tile-{ix}"))
            .w(size + px(2. * TILE_PAD))
            .h(size + px(2. * TILE_PAD + TILE_LABEL))
            .p(px(TILE_PAD))
            .gap_1()
            .items_center()
            .rounded_md()
            .border_1()
            .border_color(if framed { theme.primary } else { transparent_black() })
            .when(selected, |this| this.bg(theme.list_active))
            .when(!selected, |this| this.hover(|s| s.bg(theme.list_hover)))
            .child(
                div()
                    .size(size)
                    .relative()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(picture)
                    .children(marks.map(|marks| div().absolute().top_0().left_0().child(marks))),
            )
            .child(match editing {
                // Clicks in the field stay there (no selecting, no dragging).
                Some(input) => div()
                    .w_full()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(Input::new(&input).small())
                    .into_any_element(),
                None => div()
                    .w_full()
                    .text_xs()
                    .text_center()
                    .line_clamp(2)
                    .when(compressed, |this| this.text_color(crate::model::compressed_color(cx)))
                    .when(repository, |this| this.text_color(crate::model::repository_color(cx)))
                    .child(name)
                    .into_any_element(),
            })
            .on_mouse_down(MouseButton::Left, {
                let table = table.clone();
                move |event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    table.update(cx, |t, cx| {
                        t.focus_handle(cx).focus(window, cx);
                        let list = t.delegate_mut();
                        if event.click_count >= 2 {
                            list.select_only(node);
                            list.run(Command::Open, node, window, cx);
                        } else if !(list.is_selected(node) && event.modifiers == Modifiers::none()) {
                            // A plain click on a selected tile keeps the selection, so it can be dragged.
                            list.click(node, event.modifiers);
                        }
                        cx.notify();
                    });
                }
            })
            .on_mouse_up(MouseButton::Left, {
                let table = table.clone();
                move |event: &MouseUpEvent, _, cx| {
                    table.update(cx, |t, cx| {
                        let list = t.delegate_mut();
                        if event.modifiers == Modifiers::none() && list.selection().len() > 1 && list.is_selected(node) {
                            list.select_only(node);
                            cx.notify();
                        }
                    });
                }
            })
            .on_mouse_down(MouseButton::Right, {
                let table = table.clone();
                move |_: &MouseDownEvent, _, cx| {
                    menu_node.set(Some(node));
                    table.update(cx, |t, cx| {
                        if !t.delegate().is_selected(node) {
                            t.delegate_mut().select_only(node);
                            cx.notify();
                        }
                    });
                }
            })
            .on_drag(drag, |entries, grabbed, _, cx| cx.new(|_| crate::model::DragPreview::at_pointer(entries.label(), grabbed)))
            .external_drag_payload(|entries: &DragEntries, _, _| entries.payload())
            // Dragged with the right button: a menu asks at the drop.
            .capture_any_mouse_down(crate::right_drag::press)
            .when(is_dir, |this| {
                let (table, table2, table3) = (table.clone(), table.clone(), table.clone());
                this.drag_over::<DragEntries>(move |style, _, _, _| style.bg(accent))
                    .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(accent))
                    .drag_over::<DragRemote>(move |style, _, _, _| style.bg(accent))
                    .on_drop(move |drag: &DragRemote, _, cx| {
                        cx.stop_propagation();
                        if let Some(folder) = table3.read(cx).delegate().path_of(node) {
                            drag.download_to(folder, cx);
                        }
                    })
                    .on_drop(move |entries: &DragEntries, window, cx| {
                        cx.stop_propagation();
                        if entries.nodes.contains(&node) {
                            return;
                        }
                        let paths = entries.paths().iter().map(|(p, _)| p.clone()).collect();
                        table.update(cx, |t, cx| t.delegate().dropped(node, paths, window, cx));
                    })
                    .on_drop(move |paths: &ExternalPaths, window, cx| {
                        cx.stop_propagation();
                        table2.update(cx, |t, cx| t.delegate().dropped(node, paths.paths().to_vec(), window, cx));
                    })
            })
            .into_any_element()
    }
}

impl gpui_kit::EventEmitter<gpui_kit::component::dock::PanelEvent> for FilesPanel {}

impl gpui_kit::component::dock::BasePanel for FilesPanel {
    fn panel_name(&self) -> &'static str {
        "files"
    }
}

impl gpui_kit::component::dock::Panel for FilesPanel {
    /// The folder shown, so several file panels can be told apart.
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        let list = self.table.read(cx).delegate();
        let name = match (list.mode(), &self.tree) {
            (crate::file_list::ListMode::Folder(id), Some(tree)) => {
                crate::model::display_name(&tree.borrow(), *id).to_string()
            }
            (crate::file_list::ListMode::Flat(_), _) => tr!("Search results").to_string(),
            _ => tr!("Files").to_string(),
        };
        // Whether it is pinned, the pin button beside it shows.
        Some(name.into())
    }

    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.tab_name(cx).unwrap_or_default()
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    /// The pin, in the tab row.
    fn toolbar_buttons(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<Vec<Button>> {
        let pin = Button::new("pin")
            .icon(Icon::new(if self.pinned { IconName::PinOff } else { IconName::Pin }))
            .selected(self.pinned)
            .tooltip(if self.pinned {
                tr!("Pinned – clicks in the tree open a new Files panel")
            } else {
                tr!("Pin: this panel keeps its folder")
            })
            .on_click(cx.listener(|this, _, window, cx| {
                this.pinned = !this.pinned;
                cx.emit(FilesEvent::Activated);
                cx.notify();
                // The tab row belongs to the dock, which draws it anew.
                window.refresh();
            }));
        Some(vec![pin])
    }
}

#[cfg(test)]
mod tests {
    use super::FilesPanel;
    use crate::file_list::{FileList, ListMode};
    use crate::model::Command;
    use crate::tiles;
    use gpui_kit::component::table::TableState;
    use gpui_kit::{AppContext as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext, point, px, size};
    use platzwart_core::browse::{DriveInfo, DriveKind};
    use platzwart_core::scan::Entry;
    use platzwart_core::{FsTree, Listing, NodeId, NodeKind};
    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;

    /// As tiles, the entries of a folder are drawn in rows as wide as the
    /// panel (in a window that is never shown); a click selects one tile,
    /// Ctrl+click adds another.
    #[gpui_kit::test]
    fn tiles_fill_rows_and_select(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root), "System")]);
        let file = |n: usize| Entry {
            name: format!("bild{n:02}.png"),
            kind: NodeKind::File,
            size: 1000,
            allocated: 0,
            compressed: false,
            modified: 0,
            created: 0,
            subdir: None,
        };
        tree.apply(Listing { token: 0, entries: (0..10).map(file).collect(), errors: 0, relist: false });
        let folder = tree.find_path(Path::new(root)).unwrap();
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        tiles::set_view(tiles::View { share: 20. });

        let (panel, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx));
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_tree(tree.clone());
                list.set_mode(ListMode::Folder(folder));
                list.choose_tiles(true);
                list.rebuild();
                t.refresh(cx);
            });
            let mut panel = FilesPanel::new(table, cx);
            panel.set_thumbs(tiles::ThumbCache::shared());
            panel.set_tree(tree.clone(), Vec::new(), cx);
            panel
        });
        cx.simulate_resize(size(px(700.), px(600.)));
        cx.run_until_parked();
        // The first frame measures the new width; the next lays out by it.
        panel.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        // Each tile a fifth of the width: five a row.
        let columns = panel.read_with(cx, |p, _| p.tile_columns);
        assert_eq!(columns, 5);

        let first = cx.debug_bounds("tile-0").expect("first tile drawn");
        let sixth = cx.debug_bounds("tile-5").expect("sixth tile drawn");
        assert!(sixth.origin.y > first.origin.y && (sixth.origin.x - first.origin.x).abs() < px(1.));

        cx.simulate_mouse_down(first.center(), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(first.center(), MouseButton::Left, Modifiers::none());
        let third = cx.debug_bounds("tile-2").unwrap();
        cx.simulate_mouse_down(third.center(), MouseButton::Left, Modifiers::control());
        cx.simulate_mouse_up(third.center(), MouseButton::Left, Modifiers::control());
        let selected = panel.read_with(cx, |p, cx| p.table.read(cx).delegate().selection().len());
        assert_eq!(selected, 2);
        let _ = point(px(0.), px(0.));
        tiles::set_view(tiles::View::default());
    }

    /// While a column's value filter is open, the keys are its own: a
    /// letter goes into its search field, not to the list's jump to a
    /// name. Escape closes it and the keys are the list's again.
    #[gpui_kit::test]
    fn the_value_filter_has_the_keys(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root), "System")]);
        let file = |name: &str| Entry { name: name.to_string(), kind: NodeKind::File, size: 10, allocated: 0, compressed: false, modified: 0, created: 0, subdir: None };
        tree.apply(Listing { token: 0, entries: ["apfel.txt", "birne.txt"].into_iter().map(file).collect(), errors: 0, relist: false });
        let folder = tree.find_path(Path::new(root)).unwrap();
        let birne = tree.find_path(&Path::new(root).join("birne.txt")).unwrap();
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        let (panel, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx));
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_tree(tree.clone());
                list.set_mode(ListMode::Folder(folder));
                list.rebuild();
                t.refresh(cx);
            });
            let mut panel = FilesPanel::new(table, cx);
            panel.set_tree(tree.clone(), Vec::new(), cx);
            panel
        });
        cx.simulate_resize(size(px(800.), px(500.)));
        cx.run_until_parked();
        let table = panel.read_with(cx, |p, _| p.table.clone());
        let head = cx.debug_bounds("th-0").expect("the name column's head");
        cx.simulate_mouse_down(head.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(head.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        assert!(table.read_with(cx, |t, _| t.delegate().value_filter_open()));
        cx.simulate_input("b");
        assert_eq!(table.read_with(cx, |t, _| t.delegate().cursor()), None, "the list did not jump");
        let shown = table.read_with(cx, |t, cx| t.delegate().value_filter_values(cx));
        assert_eq!(shown, ["B"], "searched in the filter");

        cx.simulate_keystrokes("escape");
        assert!(!table.read_with(cx, |t, _| t.delegate().value_filter_open()));
        cx.simulate_keystrokes("b");
        assert_eq!(table.read_with(cx, |t, _| t.delegate().cursor()), Some(birne), "the list's keys again");
    }

    /// In "This PC" a drive opens as a folder does: a click selects it, a
    /// double-click opens it (made-up drives, drawn in a window never shown).
    #[gpui_kit::test]
    fn drives_open_with_a_double_click(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let roots = if cfg!(windows) { ["C:\\", "D:\\"] } else { ["/", "/Volumes/Daten"] };
        let tree = FsTree::new([(Path::new(roots[0]), "System"), (Path::new(roots[1]), "Daten")]);
        let second = tree.find_path(Path::new(roots[1])).unwrap();
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        let drive = |root: &str| DriveInfo {
            root: root.into(),
            label: root.to_string(),
            kind: DriveKind::Fixed,
            total: Some(1_000_000),
            free: Some(400_000),
            subst_of: None,
            same_volume_as: None,
        };
        let opened: Rc<RefCell<Vec<(Command, NodeId)>>> = Rc::default();
        let (panel, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx));
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_tree(tree.clone());
                list.set_mode(ListMode::Folder(0));
                list.rebuild();
                t.refresh(cx);
            });
            let mut panel = FilesPanel::new(table, cx);
            panel.set_tree(tree.clone(), roots.map(drive).to_vec(), cx);
            let opened = opened.clone();
            panel.set_command_handler(Rc::new(move |command, node, _, _| opened.borrow_mut().push((command, node))));
            panel
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.run_until_parked();
        let at = cx.debug_bounds("drive-1").expect("the second drive drawn").center();
        let selected = |cx: &mut gpui_kit::VisualTestContext| panel.read_with(cx, |p, cx| p.table.read(cx).delegate().is_selected(second));

        cx.simulate_click(at, Modifiers::none());
        cx.run_until_parked();
        assert!(opened.borrow().is_empty(), "a click does not open the drive");
        assert!(selected(cx), "a click selects it");

        for click_count in [1, 2] {
            cx.simulate_event(MouseDownEvent { button: MouseButton::Left, position: at, click_count, ..Default::default() });
            cx.simulate_event(MouseUpEvent { button: MouseButton::Left, position: at, click_count, ..Default::default() });
        }
        cx.run_until_parked();
        assert_eq!(*opened.borrow(), [(Command::Open, second)], "a double-click opens it");
    }

    /// In the table, a click on a row selects it and gives the list the
    /// keys: ↓ and ↑ then move the selection, Shift+↓ extends it (drawn in
    /// a window never shown).
    #[gpui_kit::test]
    fn arrows_move_the_selection(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root), "System")]);
        let file = |name: &str| Entry { name: name.to_string(), kind: NodeKind::File, size: 1000, allocated: 0, compressed: false, modified: 0, created: 0, subdir: None };
        tree.apply(Listing { token: 0, entries: ["a.txt", "b.txt", "c.txt", "d.txt"].into_iter().map(file).collect(), errors: 0, relist: false });
        let folder = tree.find_path(Path::new(root)).unwrap();
        let names = ["a.txt", "b.txt", "c.txt", "d.txt"].map(|n| tree.find_path(&Path::new(root).join(n)).unwrap());
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        let (panel, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx).row_selectable(false));
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_tree(tree.clone());
                list.set_mode(ListMode::Folder(folder));
                list.rebuild();
                t.refresh(cx);
            });
            let mut panel = FilesPanel::new(table, cx);
            panel.set_tree(tree.clone(), Vec::new(), cx);
            panel
        });
        cx.simulate_resize(size(px(900.), px(500.)));
        cx.run_until_parked();
        let selected = |cx: &mut gpui_kit::VisualTestContext| panel.read_with(cx, |p, cx| p.table.read(cx).delegate().selection());

        let row = cx.debug_bounds("row-0").expect("rows drawn");
        cx.simulate_mouse_down(row.center(), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(row.center(), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(selected(cx), [names[0]]);
        cx.simulate_keystrokes("down");
        assert_eq!(selected(cx), [names[1]], "↓ selects the next file");
        cx.simulate_keystrokes("down down up");
        assert_eq!(selected(cx), [names[2]]);
        cx.simulate_keystrokes("shift-down");
        assert_eq!(selected(cx), [names[2], names[3]], "Shift+↓ adds the next one");

        // Ctrl+arrows move only the cursor (framed); Ctrl+Space picks.
        cx.simulate_keystrokes("home");
        assert_eq!(selected(cx), [names[0]]);
        cx.simulate_keystrokes("ctrl-down ctrl-down");
        assert_eq!(selected(cx), [names[0]], "the selection stays");
        assert_eq!(panel.read_with(cx, |p, cx| p.table.read(cx).delegate().framed()), Some(names[2]));
        cx.simulate_keystrokes("ctrl-space");
        assert_eq!(selected(cx), [names[0], names[2]], "Ctrl+Space adds the framed one");
        cx.simulate_keystrokes("ctrl-up ctrl-space");
        assert_eq!(selected(cx), [names[0], names[1], names[2]]);
        cx.simulate_keystrokes("ctrl-space");
        assert_eq!(selected(cx), [names[0], names[2]], "again: it leaves");
        cx.simulate_keystrokes("down");
        assert_eq!(selected(cx), [names[2]], "a plain arrow selects again");

        // Pinned, the tab keeps the plain folder name: the pin button tells it.
        let name = |cx: &mut gpui_kit::VisualTestContext| {
            panel.read_with(cx, gpui_kit::component::dock::Panel::tab_name)
        };
        let before = name(cx);
        panel.update(cx, |p, _| p.pinned = true);
        assert_eq!(name(cx), before);
        assert!(!before.unwrap().contains('📌'));
    }

    /// Del, Shift+Del, Ctrl+X, Ctrl+C and F2 are for what is selected,
    /// even with the cursor moved off it with Ctrl; with nothing selected,
    /// for the entry at the cursor.
    #[gpui_kit::test]
    fn keys_act_on_the_selection(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root), "System")]);
        let file = |name: &str| Entry { name: name.to_string(), kind: NodeKind::File, size: 1000, allocated: 0, compressed: false, modified: 0, created: 0, subdir: None };
        tree.apply(Listing { token: 0, entries: ["a.txt", "b.txt", "c.txt", "d.txt"].into_iter().map(file).collect(), errors: 0, relist: false });
        let folder = tree.find_path(Path::new(root)).unwrap();
        let names = ["a.txt", "b.txt", "c.txt", "d.txt"].map(|n| tree.find_path(&Path::new(root).join(n)).unwrap());
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        let ran: Rc<RefCell<Vec<(Command, NodeId)>>> = Rc::default();
        let (panel, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx).row_selectable(false));
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_tree(tree.clone());
                list.set_mode(ListMode::Folder(folder));
                list.rebuild();
                t.refresh(cx);
            });
            let mut panel = FilesPanel::new(table, cx);
            panel.set_tree(tree.clone(), Vec::new(), cx);
            let ran = ran.clone();
            panel.set_command_handler(Rc::new(move |command, node, _, _| ran.borrow_mut().push((command, node))));
            panel
        });
        cx.simulate_resize(size(px(900.), px(500.)));
        cx.run_until_parked();
        let row = cx.debug_bounds("row-1").expect("rows drawn");
        cx.simulate_mouse_down(row.center(), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(row.center(), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        // b and c selected, the cursor framed on d.
        cx.simulate_keystrokes("shift-down ctrl-down");
        assert_eq!(panel.read_with(cx, |p, cx| p.table.read(cx).delegate().framed()), Some(names[3]));
        cx.simulate_keystrokes("delete shift-delete ctrl-x ctrl-c f2");
        cx.run_until_parked();
        let commands = [Command::Trash, Command::Delete, Command::Cut, Command::Copy, Command::Rename];
        assert_eq!(*ran.borrow(), commands.map(|c| (c, names[1])), "on the selection, not on d");

        // The cursor on what is selected: from there.
        ran.borrow_mut().clear();
        cx.simulate_keystrokes("ctrl-up delete");
        cx.run_until_parked();
        assert_eq!(*ran.borrow(), [(Command::Trash, names[2])]);

        // Nothing selected: the entry at the cursor.
        ran.borrow_mut().clear();
        cx.simulate_keystrokes("ctrl-space ctrl-up ctrl-space delete");
        cx.run_until_parked();
        assert!(panel.read_with(cx, |p, cx| p.table.read(cx).delegate().selection()).is_empty());
        assert_eq!(*ran.borrow(), [(Command::Trash, names[1])]);
    }

    /// The menu of an entry opens at once, also while Explorer's entries
    /// for it are still being read – saying so –, and they come into the
    /// open menu once read (in a window never shown; the entries made up,
    /// no menu of the system read).
    #[gpui_kit::test]
    fn explorer_entries_come_into_the_open_menu(cx: &mut TestAppContext) {
        use crate::menu_custom::Own;
        use gpui_kit::test::TestQueryExt as _;
        if !crate::explorer_menu::SUPPORTED {
            return;
        }
        cx.update(gpui_kit::init);
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root), "System")]);
        let file = |name: &str| Entry { name: name.to_string(), kind: NodeKind::File, size: 10, allocated: 0, compressed: false, modified: 0, created: 0, subdir: None };
        tree.apply(Listing { token: 0, entries: ["quitte.txt"].into_iter().map(file).collect(), errors: 0, relist: false });
        let folder = tree.find_path(Path::new(root)).unwrap();
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        let (_panel, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx));
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_tree(tree.clone());
                list.set_handlers(Rc::new(|_, _, _, _| {}), Rc::new(|_, _, _, _| {}));
                list.set_mode(ListMode::Folder(folder));
                t.refresh(cx);
            });
            let mut panel = FilesPanel::new(table, cx);
            panel.set_tree(tree.clone(), Vec::new(), cx);
            panel
        });
        cx.simulate_resize(size(px(900.), px(500.)));
        cx.run_until_parked();
        let shown = |cx: &mut gpui_kit::VisualTestContext, label: &str| cx.update(|window, _| window.try_find_by_label(label).is_some());
        let row = cx.update(|window, _| window.try_find_by_label("quitte.txt")).expect("the row drawn").bounds();
        cx.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(row.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(shown(cx, crate::explorer_menu::loading_label()), "open at once, saying so");
        assert!(cx.debug_bounds(format!("menu-entry-{}", Own::Open.label()).leak()).is_some(), "with its own entries");
        let made_up = platzwart_shell::MenuEntry::Item { id: 7, label: "Mit Probe öffnen".into(), icon: None, enabled: true };
        cx.update(|_, cx| crate::explorer_menu::pretend_read(vec![Path::new(root).join("quitte.txt")], Some(vec![made_up]), cx));
        cx.executor().advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(cx.debug_bounds("menu-entry-Mit Probe öffnen").is_some(), "Explorer's entry came");
        assert!(!shown(cx, crate::explorer_menu::loading_label()));
        assert!(cx.debug_bounds(format!("menu-entry-{}", Own::Open.label()).leak()).is_some(), "its own entries still there");
    }

    /// A right click on the empty area – below the rows, between the
    /// tiles – opens the menu of the folder shown: "New" and the like, its
    /// commands for that folder; one on an entry still that of the entry;
    /// for search hits there is none (in a window never shown).
    #[gpui_kit::test]
    fn the_empty_area_has_the_folders_menu(cx: &mut TestAppContext) {
        use crate::menu_custom::Own;
        use gpui_kit::test::TestQueryExt as _;
        cx.update(gpui_kit::init);
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root), "System")]);
        let file = |name: &str| Entry { name: name.to_string(), kind: NodeKind::File, size: 10, allocated: 0, compressed: false, modified: 0, created: 0, subdir: None };
        tree.apply(Listing { token: 0, entries: ["apfel.txt", "birne.txt"].into_iter().map(file).collect(), errors: 0, relist: false });
        let folder = tree.find_path(Path::new(root)).unwrap();
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        let ran: Rc<RefCell<Vec<(Command, NodeId)>>> = Rc::default();
        let (panel, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx));
            let record = ran.clone();
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_tree(tree.clone());
                list.set_handlers(Rc::new(move |command, node, _, _| record.borrow_mut().push((command, node))), Rc::new(|_, _, _, _| {}));
                list.set_mode(ListMode::Folder(folder));
                list.rebuild();
                t.refresh(cx);
            });
            let mut panel = FilesPanel::new(table, cx);
            panel.set_tree(tree.clone(), Vec::new(), cx);
            panel
        });
        cx.simulate_resize(size(px(900.), px(500.)));
        cx.run_until_parked();
        let right_click = |cx: &mut gpui_kit::VisualTestContext, at| {
            cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
            cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
            cx.run_until_parked();
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        };
        let entry = |cx: &mut gpui_kit::VisualTestContext, own: Own| cx.debug_bounds(format!("menu-entry-{}", own.label()).leak());
        let close = |cx: &mut gpui_kit::VisualTestContext| {
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        };
        let below = point(px(450.), px(450.));

        // Below the rows.
        right_click(cx, below);
        assert!(cx.update(|window, _| window.try_find_by_label(tr!("New")).is_some()), "“New” in the menu");
        assert!(entry(cx, Own::Console).is_some() && entry(cx, Own::Paste).is_some());
        assert!(entry(cx, Own::Open).is_none() && entry(cx, Own::Rename).is_none(), "nothing about an entry");
        let rescan = entry(cx, Own::Rescan).expect("“Rescan” in the menu");
        cx.simulate_click(rescan.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(*ran.borrow(), [(Command::Rescan, folder)], "for the folder shown");

        // On a row: the entry's menu.
        let row = cx.update(|window, _| window.try_find_by_label("apfel.txt")).expect("the row drawn").bounds();
        right_click(cx, row.center());
        assert!(entry(cx, Own::Open).is_some() && entry(cx, Own::Console).is_some(), "the entry's menu");
        close(cx);

        // Between the tiles: the same as below the rows.
        let table = panel.read_with(cx, |p, _| p.table.clone());
        cx.update(|_, cx| table.update(cx, |t, _| t.delegate_mut().choose_tiles(true)));
        panel.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        right_click(cx, below);
        assert!(entry(cx, Own::Rescan).is_some() && entry(cx, Own::Open).is_none(), "the folder's menu between the tiles");
        close(cx);
        cx.update(|_, cx| table.update(cx, |t, _| t.delegate_mut().choose_tiles(false)));

        // Search hits: no folder shown, no menu.
        cx.update(|_, cx| {
            table.update(cx, |t, cx| {
                let apfel = t.delegate().entries()[0];
                t.delegate_mut().set_mode(ListMode::flat(vec![apfel]));
                t.delegate_mut().rebuild();
                t.refresh(cx);
            })
        });
        panel.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        right_click(cx, below);
        assert!(entry(cx, Own::Console).is_none() && entry(cx, Own::Rescan).is_none());
    }

    /// The menu on an archive offers extracting all the archives among the
    /// selection: one into its folder ("fotos\"), several each into its
    /// own ("*\", as 7-Zip says it) – also on another entry of it – and
    /// testing them; without an archive about, none of these entries.
    #[gpui_kit::test]
    fn the_menu_extracts_every_archive_selected(cx: &mut TestAppContext) {
        use crate::menu_custom::Own;
        use gpui_kit::test::TestQueryExt as _;
        cx.update(gpui_kit::init);
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root), "System")]);
        let file = |name: &str| Entry { name: name.to_string(), kind: NodeKind::File, size: 10, allocated: 0, compressed: false, modified: 0, created: 0, subdir: None };
        tree.apply(Listing { token: 0, entries: ["fotos.zip", "musik.7z", "notiz.txt"].into_iter().map(file).collect(), errors: 0, relist: false });
        let folder = tree.find_path(Path::new(root)).unwrap();
        let node = |name: &str| tree.find_path(&Path::new(root).join(name)).unwrap();
        let (fotos, musik, notiz) = (node("fotos.zip"), node("musik.7z"), node("notiz.txt"));
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        let ran: Rc<RefCell<Vec<(Command, NodeId)>>> = Rc::default();
        let (panel, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx));
            let record = ran.clone();
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_tree(tree.clone());
                list.set_handlers(Rc::new(move |command, node, _, _| record.borrow_mut().push((command, node))), Rc::new(|_, _, _, _| {}));
                list.set_mode(ListMode::Folder(folder));
                list.rebuild();
                t.refresh(cx);
            });
            let mut panel = FilesPanel::new(table, cx);
            panel.set_tree(tree.clone(), Vec::new(), cx);
            panel
        });
        cx.simulate_resize(size(px(900.), px(500.)));
        cx.run_until_parked();
        let table = panel.read_with(cx, |p, _| p.table.clone());
        // Right-clicks `on` with `selected` selected; the menu's "Extract to"
        // entry (`None`: no "Extract here" either).
        let menu = |cx: &mut gpui_kit::VisualTestContext, selected: &[NodeId], on: &str| {
            cx.update(|_, cx| table.update(cx, |t, _| t.delegate_mut().select_shown(selected)));
            panel.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            let row = cx.update(|window, _| window.try_find_by_label(on)).expect("the row drawn").bounds().center();
            cx.simulate_mouse_down(row, MouseButton::Right, Modifiers::none());
            cx.simulate_mouse_up(row, MouseButton::Right, Modifiers::none());
            cx.run_until_parked();
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let here = cx.debug_bounds(format!("menu-entry-{}", Own::ExtractHere.label()).leak()).is_some();
            let to = ["*", "fotos", "musik"].into_iter().find(|folder| {
                let label = tr!("Extract to “{name}”", name = format!("{folder}{}", std::path::MAIN_SEPARATOR));
                cx.debug_bounds(format!("menu-entry-{label}").leak()).is_some()
            });
            assert_eq!(here, to.is_some(), "“Extract here” beside “Extract to”");
            let test = cx.debug_bounds(format!("menu-entry-{}", Own::Test.label()).leak()).is_some();
            assert_eq!(test, to.is_some(), "“Test archive” with them");
            (to, cx.debug_bounds(format!("menu-entry-{}", Own::Open.label()).leak()).is_some())
        };
        let close = |cx: &mut gpui_kit::VisualTestContext| {
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        };
        assert_eq!(menu(cx, &[fotos, musik], "fotos.zip"), (Some("*"), true), "two archives: each into its own");
        close(cx);
        assert_eq!(menu(cx, &[fotos, musik, notiz], "notiz.txt"), (Some("*"), true), "also on another entry of the selection");
        close(cx);
        assert_eq!(menu(cx, &[fotos, notiz], "notiz.txt"), (Some("fotos"), true), "one archive among them: its folder");
        close(cx);
        assert_eq!(menu(cx, &[musik], "musik.7z"), (Some("musik"), true));
        close(cx);
        assert_eq!(menu(cx, &[notiz], "notiz.txt"), (None, true), "no archive about: no extracting");
        close(cx);

        // The command goes to the entry clicked; the app extracts the selection.
        menu(cx, &[fotos, musik], "musik.7z");
        let label = tr!("Extract to “{name}”", name = format!("*{}", std::path::MAIN_SEPARATOR));
        let entry = cx.debug_bounds(format!("menu-entry-{label}").leak()).unwrap();
        cx.simulate_click(entry.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(*ran.borrow(), [(Command::Extract { into_folder: true }, musik)]);
        menu(cx, &[fotos, musik], "fotos.zip");
        let entry = cx.debug_bounds(format!("menu-entry-{}", Own::Test.label()).leak()).unwrap();
        cx.simulate_click(entry.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(ran.borrow().last(), Some(&(Command::TestArchives, fotos)));
    }

    /// In the panel too (with its frame selection and dragging around the
    /// table), a column title sorts on click and the border between two
    /// titles drags a column wider (in a window never shown).
    #[gpui_kit::test]
    fn the_head_sorts_and_resizes_in_the_panel(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root), "System")]);
        let file = |(name, size): (&str, u64)| Entry { name: name.to_string(), kind: NodeKind::File, size, allocated: 0, compressed: false, modified: 0, created: 0, subdir: None };
        tree.apply(Listing { token: 0, entries: [("a.txt", 30), ("b.txt", 10), ("c.txt", 20)].into_iter().map(file).collect(), errors: 0, relist: false });
        let folder = tree.find_path(Path::new(root)).unwrap();
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        let (panel, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx).row_selectable(false));
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_tree(tree.clone());
                list.set_mode(ListMode::Folder(folder));
                list.rebuild();
                t.refresh(cx);
            });
            let mut panel = FilesPanel::new(table, cx);
            panel.set_tree(tree.clone(), Vec::new(), cx);
            panel
        });
        cx.simulate_resize(size(px(900.), px(500.)));
        cx.run_until_parked();
        let names = |cx: &mut gpui_kit::VisualTestContext| {
            panel.read_with(cx, |p, cx| {
                let tree = tree.borrow();
                p.table.read(cx).delegate().entries().iter().map(|&n| tree.name(n).to_string()).collect::<Vec<_>>()
            })
        };
        // Column 3 is the size, sorted largest first.
        let size_head = cx.debug_bounds("th-3").expect("the size column's head");
        cx.simulate_click(size_head.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(names(cx), ["a.txt", "c.txt", "b.txt"], "sorted by size");

        let name_head = cx.debug_bounds("th-0").unwrap();
        let next_head = cx.debug_bounds("th-1").unwrap();
        let border = point((name_head.right() + next_head.left()) / 2., name_head.center().y);
        cx.simulate_mouse_down(border, MouseButton::Left, Modifiers::none());
        for step in 1..=10 {
            cx.simulate_mouse_move(border + point(px(10. * step as f32), px(0.)), Some(MouseButton::Left), Modifiers::none());
        }
        cx.simulate_mouse_up(border + point(px(100.), px(0.)), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let wider = cx.debug_bounds("th-0").unwrap().size.width;
        assert!((wider - name_head.size.width - px(100.)).abs() < px(2.), "dragged 100 px wider: {:?} → {wider:?}", name_head.size.width);
        assert_eq!(names(cx), ["a.txt", "c.txt", "b.txt"], "dragging the border does not sort");
        assert!(panel.read_with(cx, |p, cx| p.table.read(cx).delegate().selection().is_empty()), "nor select");
    }
}

#[cfg(test)]
mod wheel_tests {
    use super::snapped_row;

    /// A notch of the wheel lands on the next row edge that way – where
    /// the list scrolled to only part of a row, or onto an edge.
    #[test]
    fn notches_land_on_rows() {
        assert_eq!(snapped_row(60., 300., -1.), Some(1), "down: the next row");
        assert_eq!(snapped_row(240., 300., 1.), Some(0), "up: the row before");
        assert_eq!(snapped_row(900., 300., -1.), Some(3), "on an edge: there");
        assert_eq!(snapped_row(659.5, 300., -1.), Some(3));
        assert_eq!(snapped_row(0., 300., 1.), Some(0), "at the top: stays");
        assert_eq!(snapped_row(100., 300., 0.), None);
    }
}

#[cfg(test)]
mod fullscreen_key_tests {
    use super::{FilesEvent, FilesPanel};
    use crate::file_list::{FileList, ListMode};
    use gpui_kit::component::table::TableState;
    use gpui_kit::{AppContext as _, Modifiers, MouseButton, TestAppContext, px, size};
    use platzwart_core::scan::Entry;
    use platzwart_core::{FsTree, Listing, NodeKind};
    use std::cell::Cell;
    use std::path::Path;
    use std::rc::Rc;

    /// [Space] asks for the full screen; going through the list for it,
    /// folders are passed, and with no file left that way it stays (drawn
    /// in a window never shown).
    #[gpui_kit::test]
    fn space_and_steps_through_files(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root), "System")]);
        let entry = |name: &str, dir: Option<u32>| Entry {
            name: name.to_string(),
            kind: if dir.is_some() { NodeKind::Dir } else { NodeKind::File },
            size: 10,
            allocated: 0,
            compressed: false,
            modified: 0,
            created: 0,
            subdir: dir,
        };
        tree.apply(Listing { token: 0, entries: vec![entry("a_ordner", Some(1)), entry("b.jpg", None), entry("c_ordner", Some(2)), entry("d.jpg", None)], errors: 0, relist: false });
        let folder = tree.find_path(Path::new(root)).unwrap();
        let at = |name: &str| tree.find_path(&Path::new(root).join(name)).unwrap();
        let (b, d) = (at("b.jpg"), at("d.jpg"));
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        let asked = Rc::new(Cell::new(false));
        let (panel, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx).row_selectable(false));
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_tree(tree.clone());
                list.set_mode(ListMode::Folder(folder));
                list.rebuild();
                t.refresh(cx);
            });
            let mut panel = FilesPanel::new(table, cx);
            panel.set_tree(tree.clone(), Vec::new(), cx);
            panel
        });
        let flag = asked.clone();
        cx.update(|_, cx| {
            cx.subscribe(&panel, move |_, event: &FilesEvent, _| {
                if matches!(event, FilesEvent::Fullscreen) {
                    flag.set(true);
                }
            })
            .detach();
        });
        cx.simulate_resize(size(px(900.), px(500.)));
        cx.run_until_parked();
        let cursor = |cx: &mut gpui_kit::VisualTestContext| panel.read_with(cx, |p, cx| p.table.read(cx).delegate().cursor());
        // Folders first: a_ordner, c_ordner, b.jpg, d.jpg – a click on b.jpg.
        let row = cx.debug_bounds("row-2").expect("rows drawn");
        cx.simulate_mouse_down(row.center(), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(row.center(), MouseButton::Left, Modifiers::none());
        assert_eq!(cursor(cx), Some(b));
        cx.simulate_keystrokes("space");
        assert!(asked.get(), "[Space] asks for the full screen");

        panel.update(cx, |p, cx| p.step_to_file(1, cx));
        assert_eq!(cursor(cx), Some(d));
        panel.update(cx, |p, cx| p.step_to_file(1, cx));
        assert_eq!(cursor(cx), Some(d), "the last file: it stays");
        panel.update(cx, |p, cx| p.step_to_file(-1, cx));
        assert_eq!(cursor(cx), Some(b));
        panel.update(cx, |p, cx| p.step_to_file(-1, cx));
        assert_eq!(cursor(cx), Some(b), "only folders before it: it stays");
    }

    /// Letters jump to the first entry starting with them, typed quickly
    /// one word; the same letter again goes on to the next. [F] is a
    /// letter as any other, a space only within a word (drawn in a window
    /// never shown; "a pause" clears the word).
    #[gpui_kit::test]
    fn letters_jump_to_the_name(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root), "System")]);
        let entry = |name: &str, dir: Option<u32>| Entry {
            name: name.to_string(),
            kind: if dir.is_some() { NodeKind::Dir } else { NodeKind::File },
            size: 10,
            allocated: 0,
            compressed: false,
            modified: 0,
            created: 0,
            subdir: dir,
        };
        let entries = vec![
            entry("Bilder", Some(1)),
            entry("Dokumente", Some(2)),
            entry("downloads", Some(3)),
            entry("bericht.txt", None),
            entry("musik.mp3", None),
            entry("mein text.txt", None),
        ];
        tree.apply(Listing { token: 0, entries, errors: 0, relist: false });
        let folder = tree.find_path(Path::new(root)).unwrap();
        let at = |name: &str| tree.find_path(&Path::new(root).join(name)).unwrap();
        let [bilder, dokumente, downloads, bericht, musik, mein] =
            ["Bilder", "Dokumente", "downloads", "bericht.txt", "musik.mp3", "mein text.txt"].map(at);
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        let asked = Rc::new(Cell::new(0));
        let (panel, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx).row_selectable(false));
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_tree(tree.clone());
                list.set_mode(ListMode::Folder(folder));
                list.rebuild();
                t.refresh(cx);
            });
            let mut panel = FilesPanel::new(table, cx);
            panel.set_tree(tree.clone(), Vec::new(), cx);
            panel
        });
        let count = asked.clone();
        cx.update(|_, cx| {
            cx.subscribe(&panel, move |_, event: &FilesEvent, _| {
                if matches!(event, FilesEvent::Fullscreen) {
                    count.set(count.get() + 1);
                }
            })
            .detach();
        });
        cx.simulate_resize(size(px(900.), px(500.)));
        cx.run_until_parked();
        let cursor = |cx: &mut gpui_kit::VisualTestContext| panel.read_with(cx, |p, cx| p.table.read(cx).delegate().cursor());
        let selected = |cx: &mut gpui_kit::VisualTestContext| panel.read_with(cx, |p, cx| p.table.read(cx).delegate().selection());
        let pause = |cx: &mut gpui_kit::VisualTestContext| panel.update(cx, |p, _| p.typing.clear());
        // The keys go to the list after a click into it.
        let row = cx.debug_bounds("row-0").expect("rows drawn");
        cx.simulate_mouse_down(row.center(), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(row.center(), MouseButton::Left, Modifiers::none());
        assert_eq!(cursor(cx), Some(bilder));

        cx.simulate_keystrokes("d");
        assert_eq!(selected(cx), [dokumente], "the first with D, big or small");
        cx.simulate_keystrokes("o w");
        assert_eq!(selected(cx), [downloads], "“dow”: one word");
        pause(cx);
        cx.simulate_keystrokes("b");
        assert_eq!(cursor(cx), Some(bilder), "a new word: the first with B");
        pause(cx);
        cx.simulate_keystrokes("b");
        assert_eq!(cursor(cx), Some(bericht), "B again: the next with it");
        cx.simulate_keystrokes("b");
        assert_eq!(cursor(cx), Some(bilder), "“bb”: round to the first");
        pause(cx);
        cx.simulate_keystrokes("f");
        assert_eq!(cursor(cx), Some(bilder), "no name with F: it stays");
        assert_eq!(asked.get(), 0, "[F] is a letter now");
        pause(cx);
        cx.simulate_keystrokes("m e i n space t");
        assert_eq!(cursor(cx), Some(mein), "a space within a word");
        assert_eq!(asked.get(), 0);
        pause(cx);
        cx.simulate_keystrokes("m u");
        assert_eq!(cursor(cx), Some(musik));
        cx.simulate_keystrokes("down");
        cx.simulate_keystrokes("space");
        assert_eq!(asked.get(), 1, "an arrow ends the word: [Space] is full screen again");
    }
}

#[cfg(test)]
mod mark_tests {
    use super::{FilesEvent, FilesPanel};
    use crate::file_list::{FileList, ListMode};
    use gpui_kit::component::table::TableState;
    use gpui_kit::{AppContext as _, Modifiers, MouseButton, TestAppContext, px, size};
    use std::cell::Cell;
    use std::rc::Rc;

    /// [1] puts the file at the cursor on list 1 (written next to it) and
    /// says so; [1] again takes it off (drawn in a window never shown).
    #[gpui_kit::test]
    fn keys_mark_files(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-mark-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bild.jpg"), "x").unwrap();
        let tree = platzwart_core::scan(&dir).unwrap();
        let folder = tree.node(tree.root()).first_child;
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        cx.update(gpui_kit::init);
        let (panel, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx).row_selectable(false));
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_tree(tree.clone());
                list.set_mode(ListMode::Folder(folder));
                list.rebuild();
                t.refresh(cx);
            });
            let mut panel = FilesPanel::new(table, cx);
            panel.set_tree(tree.clone(), Vec::new(), cx);
            panel
        });
        let marked = Rc::new(Cell::new(0));
        let count = marked.clone();
        cx.update(|_, cx| {
            cx.subscribe(&panel, move |_, event: &FilesEvent, _| {
                if matches!(event, FilesEvent::Marked(None)) {
                    count.set(count.get() + 1);
                }
            })
            .detach();
        });
        cx.simulate_resize(size(px(800.), px(400.)));
        cx.run_until_parked();
        let row = cx.debug_bounds("row-0").expect("rows drawn");
        cx.simulate_mouse_down(row.center(), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(row.center(), MouseButton::Left, Modifiers::none());
        // Written on a thread (the key pressed without waiting for it).
        cx.update(|window, cx| window.dispatch_keystroke(gpui_kit::Keystroke::parse("1").unwrap(), cx));
        let picture = dir.join("bild.jpg");
        assert!(!dir.join("1.filelist").exists() && marked.get() == 0);
        cx.run_until_parked();
        assert_eq!(crate::marks::lists_of(&picture), ["1"]);
        assert_eq!(std::fs::read_to_string(dir.join("1.filelist")).unwrap(), "bild.jpg\n");
        assert_eq!(marked.get(), 1);
        cx.simulate_keystrokes("1");
        cx.run_until_parked();
        assert!(crate::marks::lists_of(&picture).is_empty() && !dir.join("1.filelist").exists());
        assert_eq!(marked.get(), 2);
        std::fs::remove_dir_all(&dir).ok();
    }
}
