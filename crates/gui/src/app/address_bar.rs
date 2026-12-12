//! The address bar: typing a path, its suggestions, going there.

use super::*;

impl Platzwart {
    /// A breadcrumb while the field is not focused; the path as text (to
    /// copy, paste or type) with a list of places while it is.
    pub(super) fn render_address(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let focused = self.address.focus_handle(cx).is_focused(window);
        let theme = cx.theme().clone();
        let Some(tree) = self.tree.clone() else { return div().flex_1().into_any_element() };
        // An icon in front, for the kind of place shown, as in Explorer.
        let place_icon = Icon::new(crate::model::icon_for(&tree.borrow(), self.current, false))
            .small()
            .text_color(theme.muted_foreground);
        let min_width = zoom::scaled(200., cx);

        if !focused {
            let weak = cx.entity().downgrade();
            let chain: Vec<NodeId> = {
                let tree = tree.borrow();
                let mut chain: Vec<NodeId> = tree.ancestors_and_self(self.current).collect::<Vec<_>>().into_iter().rev().collect();
                // The network stands beside "This PC", as in Explorer.
                if chain.get(1).is_some_and(|&n| Some(n) == tree.network()) {
                    chain.remove(0);
                }
                chain
            };
            let mut crumbs = h_flex().gap_0p5().min_w(px(0.)).overflow_hidden();
            for &node in &chain {
                let name = crate::model::display_name(&tree.borrow(), node).to_string();
                crumbs = crumbs
                    .child(
                        div()
                            .id(("crumb", node as usize))
                            .px_1()
                            .rounded_sm()
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.list_hover))
                            .child(name)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| this.open_folder(node, Origin::Other, window, cx))),
                    )
                    .child(subfolder_chevron(node, tree.clone(), weak.clone()));
            }
            // A click beside the crumbs switches to the text field.
            return field_frame(false, cx)
                .id("breadcrumb")
                .flex_1()
                .min_w(min_width)
                .px(px(10.))
                .gap_1()
                .text_sm()
                .cursor_text()
                .child(place_icon)
                .child(crumbs)
                .child(div().flex_1().h_full())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        let address = this.address.clone();
                        window.focus(&address.focus_handle(cx), cx);
                        address.update(cx, |i, cx| i.select_all(window, cx));
                        cx.notify();
                    }),
                )
                .into_any_element();
        }

        // Places to jump to: the user folder first, then the known folders and drives.
        let mut places: Vec<(String, PathBuf, IconName)> = Vec::new();
        if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
            let home = PathBuf::from(home);
            let name = home.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            places.push((tr!("User folder ({name})", name = name), home, IconName::House));
        }
        places.extend(crate::favorites::known_folders().into_iter().map(|(label, path)| (label, path, IconName::Folder)));
        places.extend(self.drives.iter().filter(|d| d.scanned()).map(|d| (d.label.clone(), d.root.clone(), IconName::HardDrive)));
        if tree.borrow().network().is_some() {
            places.push((tr!("Network").to_string(), PathBuf::from(platzwart_core::network::NETWORK), IconName::Network));
        }

        let list = places.into_iter().enumerate().map(|(ix, (label, path, icon))| {
            h_flex()
                .id(("place", ix))
                .gap_2()
                .px_2()
                .py_1()
                .rounded_sm()
                .cursor_pointer()
                .hover(|s| s.bg(theme.list_hover))
                .child(Icon::new(icon).small().text_color(theme.muted_foreground))
                .child(div().flex_1().child(label))
                .child(div().text_xs().text_color(theme.muted_foreground).child(path.display().to_string()))
                // On mouse down, before the field loses focus and the list closes.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.go_to_path(&path, window, cx);
                        window.blur(cx);
                    }),
                )
        });
        let card = deferred(
            v_flex()
                .id("address-places")
                .absolute()
                .top(zoom::scaled(36., cx))
                .left_0()
                .w(zoom::scaled(560., cx))
                .p_1()
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .text_color(theme.popover_foreground)
                .text_sm()
                .shadow_lg()
                .occlude()
                .children(list),
        )
        .with_priority(1);
        div()
            .relative()
            .flex_1()
            .min_w(min_width)
            .child(field_frame(true, cx).child(Input::new(&self.address).appearance(false).prefix(place_icon)))
            .child(card)
            .into_any_element()
    }

    /// The file at `path` shown in its folder: the folder opened, the
    /// file selected once it is listed (see `pending_select`).
    pub(super) fn show_file(&mut self, path: &std::path::Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = path.parent() else { return };
        self.go_to_path(folder, window, cx);
        self.pending_select = Some((vec![path.to_path_buf()], std::time::Instant::now()));
    }

    /// A place picked below the address: shown in the tree in its own place,
    /// as a path typed is.
    pub(super) fn go_to_path(&mut self, path: &std::path::Path, window: &mut Window, cx: &mut Context<Self>) {
        let found = self.tree.as_ref().and_then(|t| t.borrow().find_path(path));
        match found {
            Some(node) => self.open_folder_at(node, Origin::Other, &Place::Own, window, cx),
            None if let Some(unc) = UncPath::parse(&path.to_string_lossy()) => self.go_to_network(unc, cx),
            None => {
                self.message = Some(tr!("“{path}” not found (not scanned yet?)", path = path.display()).into());
                cx.notify();
            }
        }
    }
}
