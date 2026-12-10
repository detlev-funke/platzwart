//! The window's own shortcuts – those no panel takes: undo, read again,
//! back / forward / up, new folder, text file and window.

use super::*;

impl Platzwart {
    /// Does what `k` stands for in the whole window; whether it was one of
    /// these. (The file commands of the lists are `model::command_for_key`.)
    pub(super) fn on_global_key(&mut self, k: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let m = k.modifiers;
        let ctrl = m.control || m.platform;
        match (k.key.as_str(), ctrl, m.shift, m.alt) {
            // Ctrl+Z undoes the last file operation – unless a text field has
            // the focus, where it undoes typing.
            ("z", true, false, _) if !self.text_field_focused(window, cx) => self.undo_last(window, cx),
            // F5 reads the folder shown again (on "This PC": everything).
            ("f5", false, _, _) => {
                let current = self.current;
                if self.tree.as_ref().is_some_and(|t| current == t.borrow().root()) {
                    self.start_scan(cx);
                } else {
                    self.rescan(&[current], cx);
                }
            }
            // Shift+Alt+← / →: the menus of back and forward.
            ("left", false, true, true) => self.open_history_menu(false, window, cx),
            ("right", false, true, true) => self.open_history_menu(true, window, cx),
            // Alt+← / → / ↑: back, forward, up.
            ("left", false, _, true) => self.go_history(false, window, cx),
            ("right", false, _, true) => self.go_history(true, window, cx),
            ("up", false, _, true) => self.go_up(window, cx),
            // Ctrl+Shift+N a folder, Ctrl+Alt+N a text file; Ctrl+N another
            // window on the same folder, like Explorer.
            ("n", true, true, _) => self.new_entry(NewKind::Folder, window, cx),
            ("n", true, false, true) => self.new_entry(NewKind::Text, window, cx),
            ("n", true, false, false) => self.open_new_window(window, cx),
            _ => return false,
        }
        true
    }
}
