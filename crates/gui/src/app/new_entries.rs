//! New folders and files.

use super::*;

impl Platzwart {
    /// Ask for a name (prefilled with a free one) and create the entry in the
    /// folder shown; it is selected once the folder has been listed again.
    pub(super) fn new_entry(&mut self, kind: NewKind, window: &mut Window, cx: &mut Context<Self>) {
        self.new_entry_in(kind, self.current, window, cx);
    }

    /// Asks for a name, then creates the folder or file in `folder`.
    pub(super) fn new_entry_in(&mut self, kind: NewKind, folder: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        if folder == tree.borrow().root() {
            self.message = Some(tr!("Open a folder first to create something in it").into());
            return cx.notify();
        }
        let dir = tree.borrow().path(folder);
        let name = platzwart_core::rename::unique_path(&dir.join(kind.default_name())).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // Select the name without the extension, like Explorer.
        let stem_len = name.rfind('.').filter(|_| kind != NewKind::Folder).unwrap_or(name.len());
        let weak = cx.entity().downgrade();
        let ask = TextAsk {
            initial: name,
            select: Some(0..stem_len),
            ok: tr!("Create").into(),
            width: 440.,
            valid: valid_name,
            ..TextAsk::new(kind.title())
        };
        ask_text(ask, window, cx, move |name, _, cx| {
            weak.update(cx, |this, cx| this.create_entry(kind, &dir, name.trim(), cx)).ok();
        });
    }

    pub(super) fn create_entry(&mut self, kind: NewKind, dir: &std::path::Path, name: &str, cx: &mut Context<Self>) {
        if name.is_empty() || name.contains(['/', '\\']) {
            self.message = Some(tr!("Invalid name").into());
            return cx.notify();
        }
        let path = dir.join(name);
        let result = match kind {
            NewKind::Folder => std::fs::create_dir(&path),
            _ => std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .and_then(|mut file| std::io::Write::write_all(&mut file, kind.content())),
        };
        match result {
            Ok(()) => {
                self.message = Some(tr!("Created: {path}", path = path.display()).into());
                self.history.push(tr!("New").to_string(), undo::Entry::Created(vec![path.clone()]));
                let dirs = vec![dir.to_path_buf()];
                self.show_change(OwnChange { dirs, select: vec![path], ..OwnChange::default() }, cx);
            }
            Err(err) => self.message = Some(tr!("Could not create: {error}", error = err).into()),
        }
        cx.notify();
    }

    pub(super) fn render_new_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        Button::new("new")
            .ghost()
            .icon(Icon::new(IconName::Plus))
            .label(tr!("New"))
            .dropdown_caret(true)
            .tooltip(tr!("Create new (Ctrl+Shift+N: folder, Ctrl+Alt+N: text document)"))
            .dropdown_menu(move |menu, _, _| {
                NewKind::ALL.iter().fold(menu, |menu, &kind| {
                    let weak = weak.clone();
                    menu.item(PopupMenuItem::new(kind.menu_label()).on_click(move |_, window, cx| {
                        weak.update(cx, |this, cx| this.new_entry(kind, window, cx)).ok();
                    }))
                })
            })
            .into_any_element()
    }
}
