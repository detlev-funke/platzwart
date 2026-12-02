//! The "Files" panel: the file table, or for "This PC" an overview of the
//! drives with their used and free space.
//!
//! Keys (Explorer): ↑ ↓ Home End (with ⇧ to extend), Ctrl+A, Enter opens,
//! Del to the recycle bin, F2 renames, ⌫ goes up, Ctrl+C/X/V clipboard.

use gpui_kit::assets::IconName;
use gpui_kit::component::table::{DataTable, TableState};
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::browse::{DriveInfo, DriveKind};
use platzwart_core::{NodeId, format};

use crate::file_list::FileList;
use crate::model::{Command, CommandHandler, DragEntries, DropHandler, DropTarget, SharedTree};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Selectable as _, Size, Sizable as _};

pub enum FilesEvent {
    /// The user clicked into this panel or toggled its pin.
    Activated,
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
            _observe: observe,
        }
    }

    pub fn set_drop_handler(&mut self, handler: DropHandler) {
        self.on_drop = Some(handler);
    }

    /// Something dropped on the list background goes into the folder shown.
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

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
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
        let page = 20;

        let current_folder = match self.table.read(cx).delegate().mode() {
            crate::file_list::ListMode::Folder(id) => *id,
            crate::file_list::ListMode::Flat(_) => 0,
        };
        let cursor = self.table.read(cx).delegate().cursor();
        let movement = match keystroke.key.as_str() {
            "down" => Some(1),
            "up" => Some(-1),
            "pagedown" => Some(page),
            "pageup" => Some(-page),
            "home" => Some(isize::MIN / 2),
            "end" => Some(isize::MAX / 2),
            _ => None,
        };
        if let Some(delta) = movement {
            self.table.update(cx, |table, cx| {
                if let Some(row) = table.delegate_mut().move_cursor(delta, shift) {
                    let visible = table.visible_range().rows().clone();
                    if !visible.contains(&row) || row + 1 >= visible.end {
                        table.scroll_to_row(row, cx);
                    }
                }
                cx.notify();
            });
            cx.stop_propagation();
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
            ("c", true) => (Command::Copy, cursor),
            ("x", true) => (Command::Cut, cursor),
            ("v", true) => (Command::Paste, Some(current_folder)),
            ("backspace", _) => (Command::Up, Some(current_folder)),
            ("enter", _) => (Command::Open, cursor),
            ("delete", _) => (Command::Trash, cursor),
            ("f2", _) => (Command::Rename, cursor),
            _ => return,
        };
        if let (command, Some(node)) = command {
            self.run(command, node, window, cx);
            cx.stop_propagation();
        }
    }

    fn render_this_pc(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let Some(tree) = self.tree.clone() else { return div().into_any_element() };
        let tree = tree.borrow();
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
            } else if drive.kind == DriveKind::Network {
                tr!("Network drive – not scanned").to_string()
            } else if let Some(node) = node.filter(|_| drive.scanned()) {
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
                .when_some(node, |this, node| {
                    this.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.run(Command::Open, node, window, cx)
                    }))
                })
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
            .into_any_element()
    }
}

impl Focusable for FilesPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.table.focus_handle(cx)
    }
}

impl Render for FilesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this_pc = self.table.read(cx).delegate().is_this_pc();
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
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.table.update(cx, |t, cx| {
                        if t.delegate_mut().background_pressed(event.modifiers, event.position) {
                            cx.notify();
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
                let paths = entries.paths.iter().map(|(p, _)| p.clone()).collect();
                this.drop_into_current(paths, window, cx)
            }))
            .map(|this| {
                if this_pc {
                    this.child(self.render_this_pc(cx))
                } else {
                    let row = crate::zoom::scaled(ROW_HEIGHT, cx);
                    this.child(DataTable::new(&self.table).with_size(Size::Size(row)))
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

/// Height of a table row (and of the header) at 100 % zoom.
const ROW_HEIGHT: f32 = 32.0;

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
        Some(if self.pinned { format!("📌 {name}") } else { name }.into())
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
