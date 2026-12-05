//! Rendering the window: toolbar, search, status bar, dialogs; and [`Render`] for it.

use super::*;

impl Platzwart {
    pub(super) fn scan_status(&self, tree: &TreeView, cx: &App) -> String {
        let index = self.index.read(cx);
        let root = tree.node(tree.root());
        let drives = trn!(index.scanned_drives(), "{n} drive", "{n} drives");
        let totals = format!(
            "{} · {} · {}",
            format::bytes(root.size),
            trn!(root.files, "{n} file", "{n} files"),
            trn!(root.dirs, "{n} folder", "{n} folders")
        );
        let mut status = match (index.scanning(), index.scanned()) {
            (Some(elapsed), _) => tr!(
                "Scanning {drives} … {totals} · {time}",
                drives = drives,
                totals = totals,
                time = format::seconds(elapsed)
            ),
            (None, Some((time, true))) => {
                // Folders the scan did not reach wait for it: F5 does nothing there.
                tr!(
                    "Scan cancelled after {time} · {totals} · F5 reads the folders not reached only after “Scan again”",
                    time = format::seconds(time),
                    totals = totals
                )
            }
            (None, Some((time, false))) => {
                tr!("{drives} scanned in {time} · {totals}", drives = drives, time = format::seconds(time), totals = totals)
            }
            (None, None) => totals,
        };
        if tree.errors() > 0 {
            status.push_str(" · ");
            status.push_str(&trn!(tree.errors(), "{n} unreadable", "{n} unreadable"));
        }
        status
    }

    /// Left part of the status bar, like the classic Explorer: item count and
    /// size, or what is selected.
    pub(super) fn selection_status(&self, tree: &TreeView, cx: &App) -> String {
        let Some(table) = self.table() else { return String::new() };
        let list = table.read(cx).delegate();
        if list.is_this_pc() {
            return trn!(self.drives.len(), "{n} drive", "{n} drives");
        }
        let size_of = |nodes: &mut dyn Iterator<Item = NodeId>| nodes.map(|n| tree.node(n).size).sum::<u64>();
        let selection = list.selection();
        let items = trn!(
            list.len(),
            "{n} item ({size})",
            "{n} items ({size})",
            size = format::bytes(size_of(&mut list.entries().iter().copied()))
        );
        if selection.is_empty() {
            items
        } else {
            trn!(
                selection.len(),
                "{items} · {n} selected ({size})",
                "{items} · {n} selected ({size})",
                items = items,
                size = format::bytes(size_of(&mut selection.iter().copied()))
            )
        }
    }

    /// The search field (`crate::search_bar`): the arrow to expand (outside
    /// the text field, so it works while the field is disabled by the
    /// expanded search), a list from the details panel, the chips (expanded:
    /// with the terms there), the text, a magnifier. The options are in the
    /// expanded search.
    pub(super) fn render_search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let bar = self.search_bar.clone();
        let (line, help, expanded, chip_list) = {
            let b = bar.read(cx);
            (b.line.clone(), b.help.clone(), b.expanded, b.chips.clone())
        };
        let focused = line.focus_handle(cx).is_focused(window);
        let muted = cx.theme().muted_foreground;
        let expand = Button::new("expand")
            .xsmall()
            .ghost()
            .icon(Icon::new(if expanded { IconName::ChevronUp } else { IconName::ChevronDown }))
            .tooltip(if expanded {
                tr!("Collapse")
            } else {
                tr!("Multiple search terms, options, exclusions and file size")
            })
            .selected(expanded || self.exclusions.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.search_bar.update(cx, |bar, cx| bar.toggle_expanded(window, cx))));
        // The built-in × empties the field (and so ends the search).
        let pasted_into = bar.downgrade();
        let field = Input::new(&line).appearance(false).cleanable(true).disabled(expanded).on_paste(move |item, window, cx| {
            item.text().is_some_and(|text| pasted_into.update(cx, |bar, cx| bar.paste(&text, window, cx)).unwrap_or(false))
        });

        // Expanded, the chips are in the search terms below.
        let chips: Vec<AnyElement> =
            if expanded { Vec::new() } else { chip_list.iter().enumerate().map(|(ix, chip)| self.render_chip(ix, chip, cx)).collect() };
        let restriction = self.render_restriction(cx);
        let types = self.render_groups_info(cx);
        let field_empty = line.read(cx).value().is_empty();
        let wide = !chips.is_empty() || restriction.is_some();

        let frame = field_frame(focused, cx)
            .relative()
            .w(zoom::scaled(if wide { 560. } else { 440. }, cx))
            .pl_1()
            .pr_2()
            .gap_1()
            // Backspace in the empty field takes the last chip back, then
            // the list from the details panel.
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key != "backspace" || !field_empty {
                    return;
                }
                let chips = this.search_bar.read(cx).chips.len();
                if chips > 0 {
                    this.search_bar.update(cx, |bar, cx| bar.remove_chip(chips - 1, cx));
                    cx.stop_propagation();
                } else if this.search.as_ref().is_some_and(|s| s.from_details) {
                    this.clear_search(cx);
                    cx.stop_propagation();
                }
            }))
            .child(expand)
            .children(restriction)
            .children(chips)
            .child(div().flex_1().min_w(px(60.)).child(field))
            .child(types)
            .child(Icon::new(IconName::Search).small().text_color(muted))
            .child(help.clone());
        // Up, Down, Enter, Tab and Escape reach the list below first.
        chip_help::keys(frame, &help).into_any_element()
    }

    /// A list from the details panel (the files of a type …) filters like a
    /// search: shown in the search field as a chip, a click on it ends it.
    pub(super) fn render_restriction(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let summary: SharedString = self.search.as_ref().filter(|s| s.from_details)?.summary.clone().into();
        let (color, muted) = (cx.theme().primary, cx.theme().muted_foreground);
        let tip = summary.clone();
        let chip = h_flex()
            .id("restriction-chip")
            .debug_selector(|| "restriction-chip".into())
            .flex_shrink_1()
            .min_w(px(60.))
            .max_w(zoom::scaled(280., cx))
            .gap_1()
            .pl_1()
            .pr_0p5()
            .rounded_md()
            .border_1()
            .border_color(color.opacity(0.45))
            .bg(color.opacity(0.12))
            .text_xs()
            .cursor_pointer()
            .tooltip(move |window, cx| {
                let text = format!("{tip}\n{}", tr!("Click to remove the filter"));
                gpui_kit::component::tooltip::Tooltip::new(text).build(window, cx)
            })
            .on_click(cx.listener(|this, _, _, cx| this.clear_search(cx)))
            .child(Icon::new(IconName::Funnel).xsmall().text_color(color))
            .child(div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(summary))
            .child(div().flex_shrink_0().px_0p5().text_color(muted).child("×"));
        Some(chip.into_any_element())
    }

    /// The info button: all search groups with their codes (typed as
    /// `@code`) and what they hold – a click adds one to the search –, and
    /// saving and managing one's own.
    pub(super) fn render_groups_info(&self, cx: &mut Context<Self>) -> AnyElement {
        let trigger = Button::new("group-info")
            .xsmall()
            .ghost()
            .icon(Icon::new(IconName::Info))
            .tooltip(tr!("File types, your own search groups and file lists – or type *.pdf, folder/, @group or &list"));
        let weak = cx.entity().downgrade();
        Popover::new("search-groups")
            .anchor(Anchor::TopRight)
            .trigger(trigger)
            .content(move |_, _, cx| {
                let Some(app) = weak.upgrade() else { return div().into_any_element() };
                let popover = cx.entity().downgrade();
                let can_save = app.read(cx).search_bar.read(cx).chips.iter().any(|c| c.on);
                let theme = cx.theme().clone();
                let muted = theme.muted_foreground;
                let mono = if cfg!(target_os = "macos") { "Menlo" } else { "Consolas" };
                let heading = |text: &'static str| div().pt_1().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(text);
                let row = |ix: usize, group: ChipKind| {
                    let (app, popover) = (app.downgrade(), popover.clone());
                    let color = chip_help::Look::of(&group).color();
                    h_flex()
                        .id(("group-info", ix))
                        .gap_2()
                        .px_1()
                        .rounded_md()
                        .text_xs()
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.list_hover))
                        .child(div().w(px(84.)).flex_shrink_0().overflow_hidden().text_ellipsis().font_family(mono).text_color(color).child(group.label()))
                        .child(div().w(px(110.)).flex_shrink_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(group.name()))
                        .child(div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(muted).child(group.holds()))
                        .on_click(move |_, window, cx| {
                            app.update(cx, |this, cx| this.search_bar.update(cx, |bar, cx| bar.add_chip(group.clone(), cx))).ok();
                            popover.update(cx, |p, cx| p.dismiss(window, cx)).ok();
                        })
                };
                let (types, own): (Vec<ChipKind>, Vec<ChipKind>) =
                    chip_help::all_groups().into_iter().partition(|g| matches!(g, ChipKind::Group(_)));
                let first_own = types.len();
                let own_rows: Vec<AnyElement> = if own.is_empty() {
                    vec![div().px_1().text_xs().text_color(muted).child(tr!("None yet – switch on chips, then “Save as group …”")).into_any_element()]
                } else {
                    own.into_iter().enumerate().map(|(ix, g)| row(first_own + ix, g).into_any_element()).collect()
                };
                let first_list = first_own + own_rows.len();
                let lists = crate::marks::known_lists();
                let list_rows: Vec<AnyElement> = if lists.is_empty() {
                    vec![div().px_1().text_xs().text_color(muted).child(tr!("None yet – mark files with [^] or [1] … [9], then &1 finds them")).into_any_element()]
                } else {
                    lists.into_iter().enumerate().map(|(ix, name)| row(first_list + ix, ChipKind::List(name)).into_any_element()).collect()
                };
                let (save_app, save_popover) = (app.downgrade(), popover.clone());
                let (manage_app, manage_popover) = (app.downgrade(), popover.clone());
                v_flex()
                    .w(zoom::scaled(460., cx))
                    .gap_0p5()
                    .child(div().px_1().text_xs().text_color(muted).child(tr!(
                        "Type a code (@code, &1) into the search field or the exclusions – or click one to add it to the search."
                    )))
                    .child(heading(tr!("File types")))
                    .children(types.into_iter().enumerate().map(|(ix, g)| row(ix, g)))
                    .child(heading(tr!("Your groups")))
                    .children(own_rows)
                    // The file lists: files marked with [^], [1] … (see `marks`).
                    .child(heading(tr!("File lists")))
                    .children(list_rows)
                    .child(
                        h_flex()
                            .mt_1()
                            .gap_1()
                            .pt_1()
                            .border_t_1()
                            .border_color(theme.border)
                            .child(
                                Button::new("groups-save")
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(IconName::Plus))
                                    .label(tr!("Save as group …"))
                                    .disabled(!can_save)
                                    .on_click(move |_, window, cx| {
                                        save_popover.update(cx, |p, cx| p.dismiss(window, cx)).ok();
                                        save_app.update(cx, |this, cx| this.search_bar.update(cx, |bar, cx| bar.ask_group_name(window, cx))).ok();
                                    }),
                            )
                            .child(
                                Button::new("groups-manage")
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(IconName::Settings))
                                    .label(tr!("Manage groups …"))
                                    .on_click(move |_, window, cx| {
                                        manage_popover.update(cx, |p, cx| p.dismiss(window, cx)).ok();
                                        manage_app.update(cx, |this, cx| this.manage_groups(window, cx)).ok();
                                    }),
                            ),
                    )
                    .into_any_element()
            })
            .into_any_element()
    }

    /// A chip in the search field: a click switches it off (and on), × removes it.
    pub(super) fn render_chip(&self, ix: usize, chip: &Chip, cx: &mut Context<Self>) -> AnyElement {
        let (color, icon) = match chip.kind {
            ChipKind::Extension(_) => (hsla(0.08, 0.85, 0.5, 1.), IconName::FileText),
            ChipKind::Folder(_) => (hsla(0.58, 0.65, 0.5, 1.), IconName::Folder),
            ChipKind::Group(_) => (hsla(0.78, 0.55, 0.55, 1.), IconName::FileType),
            ChipKind::Own(_) => (hsla(0.38, 0.55, 0.42, 1.), IconName::Star),
            ChipKind::List(_) => (chip_help::Look::List.color(), chip_help::Look::List.icon()),
        };
        let muted = cx.theme().muted_foreground;
        let (on, explain) = (chip.on, chip.kind.explain());
        h_flex()
            .id(("search-chip", ix))
            .flex_shrink_0()
            .gap_1()
            .pl_1()
            .pr_0p5()
            .rounded_md()
            .border_1()
            .text_xs()
            .cursor_pointer()
            .map(|this| {
                if on {
                    this.border_color(color.opacity(0.45)).bg(color.opacity(0.12))
                } else {
                    this.border_color(muted.opacity(0.3)).text_color(muted).line_through()
                }
            })
            .tooltip(move |window, cx| {
                let state = if on { tr!("On – click to switch off") } else { tr!("Off – click to switch on") };
                gpui_kit::component::tooltip::Tooltip::new(format!("{explain}
{state}")).build(window, cx)
            })
            .on_click(cx.listener(move |this, _, _, cx| this.search_bar.update(cx, |bar, cx| bar.toggle_chip(ix, cx))))
            .child(Icon::new(icon).xsmall().text_color(if on { color } else { muted }))
            .child(chip.kind.label())
            .child(
                div()
                    .id(("search-chip-remove", ix))
                    .px_0p5()
                    .text_color(muted)
                    .hover(|s| s.text_color(color))
                    .child("×")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.search_bar.update(cx, |bar, cx| bar.remove_chip(ix, cx));
                    })),
            )
            .into_any_element()
    }

    /// Expanded search: a card below the toolbar that pushes the panels
    /// down and stays until it is folded in again. The search terms are a
    /// field of chips like the exclusions beside them, the options below.
    pub(super) fn render_search_card(&mut self, cx: &mut Context<Self>) -> AnyElement {
        // The search field's chips are shown with the terms.
        let (chips, terms, flags) = {
            let bar = self.search_bar.read(cx);
            (bar.chips.clone(), bar.terms.clone(), bar.flags)
        };
        terms.update(cx, |t, cx| t.set_chips(&chips, cx));
        let theme = cx.theme().clone();
        let option = |id: &'static str, icon: IconName, text: &'static str, on: bool| {
            // Outlined, so they read as buttons; switched on they are filled.
            Button::new(id).xsmall().outline().icon(Icon::new(icon)).label(text).selected(on)
        };
        let options = h_flex()
            .flex_wrap()
            .gap_1()
            .child(option("regex", IconName::Regex, tr!("Regular expression"), flags.regex).on_click(cx.listener(|this, _, _, cx| this.toggle_flag(|f| &mut f.regex, cx))))
            .child(option("case", IconName::CaseSensitive, tr!("Match case"), flags.case_sensitive).on_click(cx.listener(|this, _, _, cx| this.toggle_flag(|f| &mut f.case_sensitive, cx))))
            .child(option("word", IconName::WholeWord, tr!("Whole words only"), flags.whole_word).on_click(cx.listener(|this, _, _, cx| this.toggle_flag(|f| &mut f.whole_word, cx))))
            .child(option("contents", IconName::FileText, tr!("Search file contents"), flags.contents).on_click(cx.listener(|this, _, _, cx| this.toggle_flag(|f| &mut f.contents, cx))))
;
        div()
            .px_2()
            .pb_2()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .items_stretch()
                    .gap_4()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .text_color(theme.popover_foreground)
                    .shadow_sm()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(260.))
                            .gap_3()
                            .child(terms.clone())
                            .child(options),
                    )
                    .child(div().flex_1().min_w(px(360.)).child(self.exclusion_editor.clone())),
            )
            .into_any_element()
    }

    /// The two rows on top, laid out like Windows Explorer: navigation,
    /// address and search; below them the commands.
    pub(super) fn render_toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let scan_button = if self.index.read(cx).scanning().is_some() {
            Button::new("scan")
                .ghost()
                .icon(Icon::new(IconName::CircleStop))
                .tooltip(tr!("Cancel scan"))
                .on_click(cx.listener(|this, _, _, cx| this.cancel_scan(cx)))
        } else {
            Button::new("scan")
                .ghost()
                .icon(Icon::new(IconName::RefreshCw))
                .tooltip(tr!("Scan again"))
                .on_click(cx.listener(|this, _, _, cx| this.start_scan(cx)))
        };
        let nav = |id: &'static str, icon: IconName, tooltip: &'static str, enabled: bool| {
            Button::new(id).ghost().icon(Icon::new(icon)).tooltip(tooltip).disabled(!enabled)
        };
        let has_parent = self.parent_of(self.current).is_some();
        let address = self.render_address(window, cx);
        let search = self.render_search(window, cx);
        let commands = self.render_command_bar(window, cx);
        let theme = cx.theme();

        let top = h_flex()
            .px_2()
            .pt_2()
            .pb_1()
            .gap_1()
            .child(
                nav("back", IconName::ArrowLeft, tr!("Back (Alt+←)"), !self.back.is_empty())
                    .on_click(cx.listener(|this, _, window, cx| this.go_history(false, window, cx))),
            )
            .child(
                nav("forward", IconName::ArrowRight, tr!("Forward (Alt+→)"), !self.forward.is_empty())
                    .on_click(cx.listener(|this, _, window, cx| this.go_history(true, window, cx))),
            )
            .child(
                nav("up", IconName::ArrowUp, tr!("Parent folder (Alt+↑)"), has_parent)
                    .on_click(cx.listener(|this, _, window, cx| this.go_up(window, cx))),
            )
            .child(scan_button)
            .child(div().w_2())
            .child(address)
            .child(search);

        v_flex()
            .when(!self.search_bar.read(cx).expanded, |this| this.border_b_1())
            .border_color(theme.border)
            .child(top)
            .child(commands)
            .into_any_element()
    }

    /// The command bar: "New", the clipboard and file commands on the
    /// selection, sorting, the view, more, and the details panel.
    pub(super) fn render_command_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        let selection = self.table().map(|t| t.read(cx).delegate().selection()).unwrap_or_default();
        let first = selection.first().copied();

        let current = self.current;
        let in_folder = self.tree.as_ref().is_some_and(|t| current != t.borrow().root());
        let border = cx.theme().border;
        let separator_height = zoom::scaled(20., cx);
        let separator = move || div().w(px(1.)).h(separator_height).mx_1().bg(border);

        let command = |id: &'static str, icon: IconName, tooltip: &'static str, cmd: Command, target: Option<NodeId>| {
            Button::new(id)
                .ghost()
                .icon(Icon::new(icon))
                .tooltip(tooltip)
                .disabled(target.is_none())
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(node) = target {
                        this.run_command(cmd, node, window, cx);
                    }
                }))
        };
        let cut = command("cut", IconName::Scissors, tr!("Cut (Ctrl+X)"), Command::Cut, first);
        let copy = command("copy", IconName::Copy, tr!("Copy (Ctrl+C)"), Command::Copy, first);
        let paste = command("paste", IconName::ClipboardPaste, tr!("Paste (Ctrl+V)"), Command::Paste, in_folder.then_some(current));
        let rename = command("rename", IconName::TextCursorInput, tr!("Rename (F2)"), Command::Rename, first);
        let delete = command("delete", IconName::Trash, tr!("Move to Recycle Bin (Del) – Shift+Del deletes for good"), Command::Trash, first);
        let undo_label = self.history.last_label().map(|label| tr!("Undo: {action} (Ctrl+Z)", action = label));
        let undo_button = Button::new("undo")
            .ghost()
            .icon(Icon::new(IconName::Undo2))
            .tooltip(undo_label.clone().unwrap_or_else(|| tr!("Nothing to undo").to_string()))
            .disabled(undo_label.is_none())
            .on_click(cx.listener(|this, _, window, cx| this.undo_last(window, cx)));

        let table = self.table().cloned();
        let sort = Button::new("sort")
            .ghost()
            .icon(Icon::new(IconName::ArrowDownUp))
            .label(tr!("Sort"))
            .dropdown_caret(true)
            .disabled(table.is_none())
            .dropdown_menu(move |menu, _, cx| {
                let Some(table) = table.clone() else { return menu };
                let (choices, descending) = {
                    let list = table.read(cx).delegate();
                    (list.sort_choices(), list.is_descending())
                };
                let menu = choices.into_iter().fold(menu, |menu, (title, on)| {
                    let table = table.clone();
                    menu.item(PopupMenuItem::new(title).checked(on).on_click(move |_, _, cx| {
                        table.update(cx, |t, cx| {
                            t.delegate_mut().sort_by_title(title);
                            t.delegate().remember_sort();
                            t.refresh(cx);
                            cx.notify();
                        });
                    }))
                });
                [(tr!("Ascending"), false), (tr!("Descending"), true)].into_iter().fold(menu.separator(), |menu, (label, down)| {
                    let table = table.clone();
                    menu.item(PopupMenuItem::new(label).checked(descending == down).on_click(move |_, _, cx| {
                        table.update(cx, |t, cx| {
                            t.delegate_mut().set_descending(down);
                            t.delegate().remember_sort();
                            t.refresh(cx);
                            cx.notify();
                        });
                    }))
                })
            });

        let grouped = self.table().is_some_and(|t| t.read(cx).delegate().is_grouped());
        let tiled = self.shows_tiles(cx);
        let panels = PanelKind::ALL.map(|kind| (kind, self.panel_open(kind, cx)));
        // The network has a section where it is in the tree (Windows).
        let network = self.tree.as_ref().is_some_and(|tree| tree.borrow().network().is_some());
        let sections: Vec<_> = Section::VISITS
            .into_iter()
            .filter(|&section| section != Section::Network || network)
            .map(|section| (section, self.folders.read(cx).shows(section)))
            .collect();
        let folders = self.folders.clone();
        let view = Button::new("view")
            .ghost()
            .icon(Icon::new(IconName::LayoutList))
            .label(tr!("View"))
            .dropdown_caret(true)
            .dropdown_menu({
                let weak = weak.clone();
                move |menu, window, cx| {
                    let (w1, w2) = (weak.clone(), weak.clone());
                    let percent = (zoom::factor(cx) * 100.0).round() as u32;
                    let zoom_menu = move |menu: gpui_kit::component::menu::PopupMenu, _: &mut Window, _: &mut Context<gpui_kit::component::menu::PopupMenu>| {
                        ZOOM_STEPS.iter().fold(menu, |menu, &step| {
                            let label = if step == 100 { tr!("{percent} % (normal)", percent = step) } else { format!("{step} %") };
                            menu.item(PopupMenuItem::new(label).checked(step == percent).on_click(move |_, window, cx| {
                                zoom::set(step as f32 / 100.0, window, cx)
                            }))
                        })
                    };
                    let menu = menu
                        .item(PopupMenuItem::new(tr!("Details")).icon(IconName::LayoutList).checked(!tiled).on_click(move |_, _, cx| {
                            w1.update(cx, |this, cx| this.set_tiles(false, cx)).ok();
                        }))
                        .item(PopupMenuItem::new(tr!("Large tiles")).icon(IconName::Images).checked(tiled).on_click(move |_, _, cx| {
                            w2.update(cx, |this, cx| this.set_tiles(true, cx)).ok();
                        }))
                        .separator();
                    let w = weak.clone();
                    let menu = menu
                        .item(PopupMenuItem::new(tr!("Group by date modified")).checked(grouped).on_click(move |_, _, cx| {
                            w.update(cx, |this, cx| this.toggle_grouping(cx)).ok();
                        }))
                        .item(PopupMenuItem::new(tr!("Separator lines")).checked(lines::enabled(cx)).on_click(|_, window, cx| {
                            lines::set(!lines::enabled(cx), cx);
                            window.refresh();
                        }))
                        .separator();
                    let chosen = appearance::design(cx);
                    let menu = appearance::Design::ALL.into_iter().fold(menu, |menu, design| {
                        menu.item(PopupMenuItem::new(tr!("Theme: {name}", name = design.label())).checked(chosen == design).on_click(
                            move |_, window, cx| appearance::set(design, window, cx),
                        ))
                    })
                    .submenu(tr!("Zoom: {percent} % – also Ctrl + mouse wheel", percent = percent), window, cx, zoom_menu)
                    .separator();
                    let menu = panels.iter().fold(menu, |menu, &(kind, open)| {
                        let w = weak.clone();
                        menu.item(PopupMenuItem::new(kind.label()).checked(open).on_click(move |_, window, cx| {
                            w.update(cx, |this, cx| this.set_panel_open(kind, !open, window, cx)).ok();
                        }))
                    });
                    // The sections of visited folders in the tree.
                    let menu = sections.iter().fold(menu.separator(), |menu, &(section, shown)| {
                        let folders = folders.clone();
                        menu.item(PopupMenuItem::new(section.label()).checked(shown).on_click(move |_, _, cx| {
                            folders.update(cx, |f, cx| f.set_shown(section, !shown, cx));
                        }))
                    });
                    let w = weak.clone();
                    menu.item(PopupMenuItem::new(tr!("Another Files panel")).on_click(move |_, window, cx| {
                        w.update(cx, |this, cx| this.add_file_view(window, cx)).ok();
                    }))
                }
            });

        // "…": what applies to the selection, or else to the folder shown.
        let target = first.or(in_folder.then_some(current));
        let more = Button::new("more")
            .ghost()
            .icon(Icon::new(IconName::Ellipsis))
            .tooltip(tr!("More commands"))
            .disabled(target.is_none())
            .dropdown_menu({
                let weak = weak.clone();
                move |menu, _, _| {
                    let Some(node) = target else { return menu };
                    let item = |label: &'static str, cmd: Command| {
                        let weak = weak.clone();
                        PopupMenuItem::new(label).on_click(move |_, window, cx| {
                            weak.update(cx, |this, cx| this.run_command(cmd, node, window, cx)).ok();
                        })
                    };
                    let menu = menu
                        .item(item(tr!("Compress to archive…"), Command::Archive))
                        .item(item(tr!("Copy as path"), Command::CopyPath))
                        .item(item(shell::reveal_label(), Command::Reveal))
                        .separator()
                        .item(item(tr!("Rescan"), Command::Rescan));
                    if shell::HAS_PROPERTIES { menu.separator().item(item(tr!("Properties"), Command::Properties)) } else { menu }
                }
            });

        // The rename panel: open with the selection, or close it.
        let rename_open = self.dock.read(cx).panel(PanelId::from(self.rename.entity_id())).is_some();
        let rename_many = Button::new("rename-many")
            .ghost()
            .icon(Icon::new(IconName::ReplaceAll))
            .label(tr!("Rename"))
            .tooltip(tr!("Rename many"))
            .selected(rename_open)
            .on_click(cx.listener(move |this, _, window, cx| {
                if rename_open {
                    this.close_rename_panel(window, cx);
                } else {
                    let selection = this.table().map(|t| t.read(cx).delegate().selection()).unwrap_or_default();
                    this.open_rename_panel(&selection, window, cx);
                }
            }));
        // Views next to "Details", with short names.
        let treemap_open = self.panel_open(PanelKind::Treemap, cx);
        let treemap = Button::new("treemap")
            .ghost()
            .icon(Icon::new(IconName::LayoutGrid))
            .label(PanelKind::Treemap.label())
            .selected(treemap_open)
            .on_click(cx.listener(move |this, _, window, cx| this.set_panel_open(PanelKind::Treemap, !treemap_open, window, cx)));
        let groups = Button::new("groups")
            .ghost()
            .icon(Icon::new(IconName::CalendarDays))
            .label(tr!("Groups"))
            .tooltip(tr!("Group by date: today, yesterday, last week …"))
            .selected(grouped)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_grouping(cx)));
        let flat = Button::new("flat")
            .ghost()
            .icon(Icon::new(IconName::List))
            .label(tr!("Flat"))
            .tooltip(tr!("All files below the folder in one list (while searching: all matches below it)"))
            .selected(self.flat)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_flat(cx)));
        let console_open = self.panel_open(PanelKind::Console, cx);
        let console = Button::new("console")
            .ghost()
            .icon(Icon::new(IconName::SquareTerminal))
            .label(PanelKind::Console.label())
            .tooltip(tr!("A shell in the folder shown: PowerShell, Command Prompt and more"))
            .selected(console_open)
            .on_click(cx.listener(move |this, _, window, cx| this.set_panel_open(PanelKind::Console, !console_open, window, cx)));
        let preview_open = self.panel_open(PanelKind::Preview, cx);
        let preview = Button::new("preview")
            .ghost()
            .icon(Icon::new(IconName::Eye))
            .label(PanelKind::Preview.label())
            .tooltip(tr!("The selected file: text and code, images, documents"))
            .selected(preview_open)
            .on_click(cx.listener(move |this, _, window, cx| this.set_panel_open(PanelKind::Preview, !preview_open, window, cx)));
        let details_open = self.panel_open(PanelKind::Details, cx);
        let details = Button::new("details")
            .ghost()
            .icon(Icon::new(IconName::PanelRight))
            .label(PanelKind::Details.label())
            .selected(details_open)
            .on_click(cx.listener(move |this, _, window, cx| this.set_panel_open(PanelKind::Details, !details_open, window, cx)));

        h_flex()
            .px_2()
            .pb_1p5()
            .gap_0p5()
            .child(self.render_new_button(cx))
            .child(separator())
            .child(cut)
            .child(copy)
            .child(paste)
            .child(rename)
            .child(delete)
            .child(undo_button)
            .child(separator())
            .child(crate::clipboard_view::field(&self.clipboard, cx))
            .child(separator())
            .child(sort)
            .child(view)
            .child(self.render_view_switch(window, cx))
            .child(separator())
            .child(more)
            // The room left over: too little, and the panel buttons go.
            .child(div().flex_1().debug_selector(|| "command-bar-room".into()).child({
                let fit = self.panel_buttons.clone();
                canvas(
                    move |bounds, window, _| {
                        if fit.fit(bounds.size.width) {
                            window.request_animation_frame();
                        }
                    },
                    |_, _, _, _| {},
                )
                .size_full()
            }))
            .child(flat)
            .child(rename_many)
            .child(groups)
            .when(!self.panel_buttons.hidden.get(), |bar| {
                let fit = self.panel_buttons.clone();
                bar.child(
                    h_flex()
                        .relative()
                        .gap_0p5()
                        .debug_selector(|| "panel-buttons".into())
                        .child(treemap)
                        .child(details)
                        .child(preview)
                        .child(console)
                        .child(canvas(move |bounds, _, _| fit.width.set(bounds.size.width), |_, _, _, _| {}).absolute().size_full()),
                )
            })
            .child(self.render_settings(window, cx))
            .into_any_element()
    }
}

impl Render for Platzwart {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The preview in full screen: nothing else is drawn – no click, no key
        // can reach the panels, the lists or the search field below.
        if self.preview.read(cx).is_fullscreen() {
            return div().size_full().child(self.preview.clone()).into_any_element();
        }
        // The settings card lies over the right dock: the native preview hides.
        let covered = self.settings_open;
        self.preview.update(cx, |p, _| p.set_covered(covered));
        // The folder from the command line, now that it is scanned. (Handed
        // over, it is where the way back goes on from: not one step of it.)
        if let Some(node) = self.open_soon.take() {
            cx.defer_in(window, move |this, window, cx| {
                let is_dir = this.tree.as_ref().is_some_and(|t| t.borrow().node(node).is_dir());
                let origin = if this.arriving.is_some() { Origin::History } else { Origin::Other };
                if is_dir {
                    this.open_folder(node, origin, window, cx);
                } else if let Some(parent) = this.parent_of(node) {
                    this.open_folder(parent, origin, window, cx);
                    this.select_in_list(node, cx);
                }
            });
        }
        let theme = cx.theme().clone();
        let (selection, scan) = match &self.tree {
            Some(tree) => {
                let tree = tree.borrow();
                (self.selection_status(&tree, cx), self.scan_status(&tree, cx))
            }
            None => (String::new(), String::new()),
        };
        // A list from the details panel is a filter that can be removed here.
        let restriction = self.search.as_ref().filter(|s| s.from_details).map(|s| s.summary.clone());
        let middle = match (&self.search, &self.message) {
            (Some(active), _) if active.from_details => String::new(),
            (Some(active), _) => {
                let progress = active.contents.as_ref().map(|c| c.progress());
                match progress {
                    Some((done, total)) => format!("{} {} / {}", active.summary, format::count(done), format::count(total as u64)),
                    None => active.summary.clone(),
                }
            }
            (None, Some(message)) => message.to_string(),
            (None, None) => String::new(),
        };
        let archive = self.archive_jobs.first().map(|job| (job.status(), job.fraction()));
        let last_content_search = self.last_content_search;
        let exclusions_note = self.exclusions.as_ref().map(|_| tr!("Exclusions active"));

        let toolbar = self.render_toolbar(window, cx);
        let search_card = self.search_bar.read(cx).expanded.then(|| self.render_search_card(cx));
        let status_bar = h_flex()
            .px_3()
            .py_1()
            .gap_4()
            .border_t_1()
            .border_color(theme.border)
            .text_sm()
            .text_color(theme.muted_foreground)
            .child(div().flex_shrink_0().child(selection))
            .children(exclusions_note.map(|note| {
                div()
                    .id("exclusions-note")
                    .flex_shrink_0()
                    .cursor_pointer()
                    .text_color(theme.warning)
                    .child(format!("{note} ×"))
                    .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new(tr!("Click to turn the exclusions off")).build(window, cx))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.exclusion_editor.update(cx, |e, cx| e.set_active(false, cx));
                    }))
            }))
            .children(restriction.map(|summary| {
                div()
                    .id("restriction")
                    .flex_shrink_0()
                    .cursor_pointer()
                    .text_color(theme.primary)
                    .child(format!("{summary} ×"))
                    .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new(tr!("Click to remove the filter")).build(window, cx))
                    .on_click(cx.listener(|this, _, _, cx| this.clear_search(cx)))
            }))
            .child(div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(middle))
            .children(archive.map(|(status, fraction)| {
                h_flex()
                    .flex_shrink_0()
                    .gap_2()
                    .text_color(theme.foreground)
                    // A bar for the progress, next to the text.
                    .child(
                        div()
                            .w(zoom::scaled(160., cx))
                            .h(px(6.))
                            .rounded_sm()
                            .bg(theme.muted)
                            .child(div().h_full().rounded_sm().bg(theme.primary).w(relative(fraction))),
                    )
                    .child(status)
                    .child(Button::new("archive-stop").xsmall().label(tr!("Cancel")).on_click(cx.listener(|this, _, _, cx| this.cancel_archives(cx))))
            }))
            // The scan summary hides in the tooltip of an info icon; while a scan
            // runs, a short note of it stays visible.
            .children(self.index.read(cx).scanning().map(|elapsed| {
                div().flex_shrink_0().child(tr!("Scanning … {time}", time = format::seconds(elapsed)))
            }))
            .child(
                div()
                    .id("scan-info")
                    .flex_shrink_0()
                    .child(Icon::new(IconName::Info).small())
                    // The cache line is read when the tooltip opens, so it is current.
                    .tooltip(move |window, cx| {
                        let text = format!("{scan}
{}", content_memory::status_line(last_content_search, cx));
                        gpui_kit::component::tooltip::Tooltip::new(text).build(window, cx)
                    }),
            );

        v_flex()
            .size_full()
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                // The console gets every key (F5, Ctrl+Z, Alt+arrows mean something there).
                if this.console_focused(window, cx) {
                    return;
                }
                let k = &event.keystroke;
                let ctrl = k.modifiers.control || k.modifiers.platform;
                // Ctrl+Z undoes the last file operation – unless a text field has
                // the focus, where it undoes typing.
                if ctrl && k.key == "z" && !k.modifiers.shift && !this.text_field_focused(window, cx) {
                    this.undo_last(window, cx);
                    cx.stop_propagation();
                    return;
                }
                // F5 reads the folder shown again (on "This PC": everything).
                if k.key == "f5" && !ctrl {
                    let current = this.current;
                    if this.tree.as_ref().is_some_and(|t| current == t.borrow().root()) {
                        this.start_scan(cx);
                    } else {
                        this.rescan(&[current], cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                if k.modifiers.alt && !ctrl && matches!(k.key.as_str(), "left" | "right" | "up") {
                    match k.key.as_str() {
                        "left" => this.go_history(false, window, cx),
                        "right" => this.go_history(true, window, cx),
                        _ => this.go_up(window, cx),
                    }
                    cx.stop_propagation();
                    return;
                }
                if ctrl && k.key == "n" && k.modifiers.shift {
                    this.new_entry(NewKind::Folder, window, cx);
                    cx.stop_propagation();
                } else if ctrl && k.key == "n" && k.modifiers.alt {
                    this.new_entry(NewKind::Text, window, cx);
                    cx.stop_propagation();
                } else if ctrl && k.key == "n" {
                    // Like Explorer: another window, on the same folder.
                    this.open_new_window(window, cx);
                    cx.stop_propagation();
                }
            }))
            // [Esc] no one else took (a name edited, full screen, a menu …):
            // the search and filters off, and on again – not while renaming
            // many, where Esc belongs to its fields.
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let k = &event.keystroke;
                if k.key == "escape" && !k.modifiers.modified() && !this.rename.focus_handle(cx).contains_focused(window, cx) {
                    this.toggle_filters(window, cx);
                    cx.stop_propagation();
                }
            }))
            // The back and forward buttons of the mouse.
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _: &MouseDownEvent, window, cx| this.go_history(false, window, cx)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _: &MouseDownEvent, window, cx| this.go_history(true, window, cx)),
            )
            .when(cfg!(windows), |this| {
                this.on_drag_move::<DragEntries>(cx.listener(|this, event: &DragMoveEvent<DragEntries>, window, cx| {
                    this.drag_past_edge(event, window, cx)
                }))
            })
            .bg(theme.background)
            .text_color(theme.foreground)
            // First, so its capture listener sees Ctrl + wheel before any list.
            .child(zoom::wheel_listener())
            .child(toolbar)
            .children(search_card)
            .when(self.clipboard.read(cx).expanded(), |this| this.child(self.clipboard.clone()))
            .child(div().flex_1().min_h(px(0.)).child(self.dock.clone()))
            .child(status_bar)
            // The menu about a context menu entry, above everything.
            .child(crate::menu_custom::overlay(window))
            .into_any_element()
    }
}
