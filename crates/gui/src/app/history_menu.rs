//! The menus of Back and Forward. Held down a moment – or right-clicked,
//! or Shift+Alt+← / → – a button lists the folders it goes to, the nearest
//! first, each with the search and the filters it was shown with (see
//! [`Visit`]). The one chosen opens in a new Files panel, pinned, with
//! them; the way back and forward stay as they are. A short click goes one
//! step, as ever.

use super::navigation::address_of;
use super::*;
use gpui_kit::component::menu::PopupMenu;

/// How long Back or Forward is held down before its menu opens.
pub(super) const HOLD: Duration = Duration::from_millis(450);

/// Back or Forward held down (see [`HOLD`]).
#[derive(Default)]
pub(super) struct Press {
    /// Opens the menu once it is held long enough; dropped, it never does.
    timer: Option<Task<()>>,
    /// The press opened the menu: letting go is no step. (Taken by the
    /// click that letting go makes – or by the next press, let go
    /// elsewhere.)
    opened: bool,
}

/// Where Back and Forward were last drawn.
#[derive(Default)]
pub(super) struct Buttons {
    back: Cell<Bounds<Pixels>>,
    forward: Cell<Bounds<Pixels>>,
}

impl Buttons {
    fn of(&self, forward: bool) -> &Cell<Bounds<Pixels>> {
        if forward { &self.forward } else { &self.back }
    }
}

/// The menu of Back or Forward, open.
pub(super) struct Open {
    /// Forward's (else Back's).
    pub(super) forward: bool,
    pub(super) menu: Entity<PopupMenu>,
    /// Its top left corner: below its button.
    position: Point<Pixels>,
    /// What had the keys before it opened.
    back_to: Option<FocusHandle>,
    _dismissed: Subscription,
}

impl Open {
    /// The menu, drawn above everything else.
    pub(super) fn overlay(&self) -> AnyElement {
        deferred(anchored().position(self.position).snap_to_window_with_margin(px(8.)).child(self.menu.clone()))
            .with_priority(1)
            .into_any_element()
    }
}

impl Platzwart {
    /// Back (`forward == false`) or Forward: a click goes one step; held
    /// down a moment, or right-clicked, it opens its menu.
    pub(super) fn history_button(&self, forward: bool, cx: &mut Context<Self>) -> AnyElement {
        let (id, icon, tooltip, enabled) = if forward {
            (
                "forward",
                IconName::ArrowRight,
                tr!("Forward (Alt+→) – hold or right-click for the list (Shift+Alt+→)"),
                !self.forward.is_empty(),
            )
        } else {
            ("back", IconName::ArrowLeft, tr!("Back (Alt+←) – hold or right-click for the list (Shift+Alt+←)"), !self.back.is_empty())
        };
        let open = self.history_menu.as_ref().is_some_and(|o| o.forward == forward);
        let buttons = self.history_buttons.clone();
        div()
            .relative()
            .debug_selector(move || format!("history-{id}"))
            .when(enabled, |this| {
                this.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| this.press_history(forward, window, cx)))
                    // Let go before the time (here or elsewhere): no menu.
                    .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.history_press.timer = None))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, _| this.history_press.timer = None))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.open_history_menu(forward, window, cx);
                        }),
                    )
            })
            .child(
                Button::new(id)
                    .ghost()
                    .icon(Icon::new(icon))
                    .tooltip(tooltip)
                    .selected(open)
                    .disabled(!enabled)
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        // Held until the menu opened: letting go goes nowhere.
                        // (The next press starts afresh; a key always goes.)
                        if event.is_keyboard() || !std::mem::take(&mut this.history_press.opened) {
                            this.go_history(forward, window, cx);
                        }
                    })),
            )
            .child(canvas(move |bounds, _, _| buttons.of(forward).set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
            .into_any_element()
    }

    /// Back or Forward pressed: held for [`HOLD`], its menu opens.
    fn press_history(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let timer = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(HOLD).await;
            this.update_in(cx, |this, window, cx| {
                this.history_press.opened = true;
                this.open_history_menu(forward, window, cx);
            })
            .ok();
        });
        self.history_press = Press { timer: Some(timer), opened: false };
    }

    /// The folders Back (`forward == false`) or Forward goes to, the
    /// nearest first: those still there, where they are now.
    pub(super) fn history_steps(&self, forward: bool, tree: &TreeView) -> Vec<Visit> {
        let stack = if forward { &self.forward } else { &self.back };
        stack
            .iter()
            .rev()
            .filter_map(|visit| {
                // Moved along when the folder above it was listed again.
                let folder = tree.moved(visit.folder).unwrap_or(visit.folder);
                (!tree.node(folder).removed).then(|| Visit { folder, filters: visit.filters.clone(), place: visit.place.clone() })
            })
            .collect()
    }

    /// Opens the menu of Back (`forward == false`) or Forward below its
    /// button – with nowhere to go, none.
    pub(super) fn open_history_menu(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let steps: Vec<(Visit, String, Option<String>)> = {
            let tree = tree.borrow();
            self.history_steps(forward, &tree)
                .into_iter()
                .map(|visit| {
                    let folder = address_of(&tree, visit.folder);
                    let options = options_line(&visit.filters);
                    (visit, folder, options)
                })
                .collect()
        };
        if steps.is_empty() {
            return;
        }
        // Closed without a choice, the keys go back where they were (before
        // the menu this one replaces).
        let back_to = match &self.history_menu {
            Some(open) => open.back_to.clone(),
            None => window.focused(cx).or_else(|| self.table().map(|t| t.focus_handle(cx))),
        };
        let app = cx.entity().downgrade();
        let focus = back_to.clone();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let menu = menu.scrollable(true).max_h(px(480.)).min_w(px(240.)).max_w(px(640.));
            let menu = match focus { Some(focus) => menu.action_context(focus), None => menu };
            steps.into_iter().fold(menu, |menu, (visit, folder, options)| {
                let app = app.clone();
                let label = match &options {
                    Some(options) => format!("{folder} – {options}"),
                    None => folder.clone(),
                };
                let item = PopupMenuItem::element(move |_, cx| step_lines(&folder, options.as_deref(), cx))
                    .accessibility_label(label)
                    .on_click(move |_, window, cx| {
                        app.update(cx, |this, cx| this.open_visit(visit.clone(), window, cx)).ok();
                    });
                menu.item(item)
            })
        });
        let id = menu.entity_id();
        let dismissed = cx.subscribe_in(&menu, window, move |this, _, _: &DismissEvent, _, cx| {
            if this.history_menu.as_ref().is_some_and(|open| open.menu.entity_id() == id) {
                let open = this.history_menu.take();
                // Not while its own subscription runs.
                cx.defer(move |_| drop(open));
                cx.notify();
            }
        });
        menu.focus_handle(cx).focus(window, cx);
        let position = self.history_buttons.of(forward).get().bottom_left() + point(px(0.), px(2.));
        self.history_menu = Some(Open { forward, menu, position, back_to, _dismissed: dismissed });
        cx.notify();
    }

    /// Opens `visit`'s folder in a new Files panel, pinned, with the search
    /// and the filters it was shown with – in place of those there are now.
    /// The way back and forward stay as they are; the panel that was active
    /// keeps its folder.
    pub(super) fn open_visit(&mut self, visit: Visit, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let folder = tree.borrow().moved(visit.folder).unwrap_or(visit.folder);
        let there = {
            let tree = tree.borrow();
            let node = tree.node(folder);
            !node.removed && node.is_dir()
        };
        if !there {
            return;
        }
        // The search there is ends before the new panel shows anything: it
        // does not show that one's matches meanwhile.
        if self.search.is_some() {
            self.clear_search(cx);
        }
        let ix = self.new_view(window, cx);
        self.open_folder_at(folder, Origin::History, &visit.place, window, cx);
        self.views[ix].panel.update(cx, |panel, cx| {
            panel.pinned = true;
            cx.notify();
        });
        self.put_back((*visit.filters).clone(), window, cx);
        let table = self.views[ix].table.clone();
        window.focus(&table.focus_handle(cx), cx);
        cx.notify();
    }
}

/// What was searched for and filtered while a step was shown, as one line
/// of its menu – `None`: nothing.
pub(super) fn options_line(filters: &Parked) -> Option<String> {
    let search = &filters.search;
    let words: Vec<&str> = if search.expanded {
        search.terms.iter().filter(|(_, on)| *on).map(|(term, _)| term.trim()).chain([search.typed.trim()]).filter(|t| !t.is_empty()).collect()
    } else {
        [search.line.trim()].into_iter().filter(|t| !t.is_empty()).collect()
    };
    let mut parts: Vec<String> = words.iter().map(|word| tr!("“{text}”", text = word)).collect();
    parts.extend(search.chips.iter().filter(|chip| chip.on).map(|chip| chip.kind.name()));
    // The options mean something only with words to look for.
    if !words.is_empty() {
        let flags = search.flags;
        let named = [
            (flags.regex, tr!("Regular expression")),
            (flags.case_sensitive, tr!("Match case")),
            (flags.whole_word, tr!("Whole words only")),
            (flags.contents, tr!("Search file contents")),
        ];
        parts.extend(named.into_iter().filter(|(on, _)| *on).map(|(_, name)| name.to_string()));
    }
    parts.extend(filters.details.as_ref().map(|(_, _, summary)| summary.clone()));
    if filters.exclusions_on {
        parts.push(tr!("Exclusions active").to_string());
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// A step as its menu shows it: the folder, and below it, smaller, what was
/// searched for and filtered.
fn step_lines(folder: &str, options: Option<&str>, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    v_flex()
        .py_0p5()
        .min_w_0()
        .child(div().whitespace_nowrap().overflow_hidden().text_ellipsis().child(folder.to_string()))
        .when_some(options, |this, options| {
            this.child(div().text_xs().text_color(muted).whitespace_nowrap().overflow_hidden().text_ellipsis().child(options.to_string()))
        })
}
