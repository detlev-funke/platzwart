//! The previews: the first (the Preview panel) and those opened beside it
//! with the button in a preview's tab row or the View menu. The files
//! selected go to the unpinned preview clicked or brought to the front
//! last; a pinned one keeps its file, and with all pinned none is shown.

use super::*;
use crate::layout::PreviewPin;

impl Platzwart {
    /// All previews, the first first – also those not open.
    pub(super) fn previews(&self) -> impl Iterator<Item = &Entity<PreviewPanel>> {
        std::iter::once(&self.preview).chain(&self.more_previews)
    }

    fn preview_open(&self, preview: &Entity<PreviewPanel>, cx: &App) -> bool {
        self.dock.read(cx).panel(PanelId::from(preview.entity_id())).is_some()
    }

    /// Where the files selected are shown: of the open, unpinned previews
    /// the one clicked or brought to the front last; none if all are pinned.
    pub(super) fn preview_target(&self, cx: &App) -> Option<Entity<PreviewPanel>> {
        self.previews()
            .filter(|p| self.preview_open(p, cx) && !p.read(cx).pinned)
            .max_by_key(|p| p.read(cx).focused_at)
            .cloned()
    }

    /// The preview shown over the whole window, if one is.
    pub(super) fn fullscreen_preview(&self, cx: &App) -> Option<Entity<PreviewPanel>> {
        self.previews().find(|p| p.read(cx).is_fullscreen()).cloned()
    }

    /// Opens another preview, as a tab where the Preview panel goes; the
    /// files selected go to it from now on.
    pub(super) fn add_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<PreviewPanel> {
        let preview = cx.new(PreviewPanel::new);
        let id = preview.entity_id();
        let weak = cx.entity().downgrade();
        panels::register(
            id,
            PanelFrame {
                title: tr!("Preview"),
                roams: true,
                on_close: Rc::new(move |window, cx| {
                    weak.update(cx, |this, cx| this.close_preview(id, window, cx)).ok();
                }),
            },
        );
        self._subscriptions.push(cx.subscribe_in(&preview, window, Self::on_preview_event));
        self.dock.update(cx, |area, cx| {
            area.add_panel_view(panel_handle(preview.clone()), DockPlacement::Right, None, window, cx)
        });
        self.tidy_docks(window, cx);
        self.more_previews.push(preview.clone());
        self.focus_preview(&preview, cx);
        cx.notify();
        preview
    }

    /// Closes a preview opened beside the first (that one is a panel of
    /// its own, see `set_panel_open`).
    pub(super) fn close_preview(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.more_previews.iter().position(|p| p.entity_id() == id) else { return };
        // Text edited in it: saved or given up first.
        if self.more_previews[ix].read(cx).is_dirty() {
            let (preview, weak) = (self.more_previews[ix].clone(), cx.entity().downgrade());
            let then = move |window: &mut Window, cx: &mut App| {
                weak.update(cx, |this, cx| this.close_preview(id, window, cx)).ok();
            };
            preview.update(cx, |p, cx| p.when_saved(Box::new(then), window, cx));
            return;
        }
        let preview = self.more_previews.remove(ix);
        panels::unregister(id);
        self.dock.update(cx, |area, cx| area.remove_panel(preview, window, cx));
        self.tidy_docks(window, cx);
        cx.notify();
    }

    /// Whether no preview holds text edited and not saved. Else the first
    /// such one asks for it to be saved or given up – then the window
    /// closes (or the next one asks).
    pub(super) fn all_saved(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(preview) = self.previews().find(|p| p.read(cx).is_dirty()).cloned() else { return true };
        let weak = cx.entity().downgrade();
        let then = move |window: &mut Window, cx: &mut App| {
            if weak.update(cx, |this, cx| this.all_saved(window, cx)).unwrap_or(true) {
                window.remove_window();
            }
        };
        preview.update(cx, |p, cx| p.when_saved(Box::new(then), window, cx));
        false
    }

    /// `preview` was clicked or brought to the front (or its pin
    /// toggled): unpinned, it shows the files selected – from now on, and
    /// the one selected now.
    fn focus_preview(&mut self, preview: &Entity<PreviewPanel>, cx: &mut Context<Self>) {
        self.preview_clock += 1;
        let at = self.preview_clock;
        preview.update(cx, |p, _| p.focused_at = at);
        self.update_details(cx);
    }

    pub(super) fn on_preview_event(
        &mut self,
        preview: &Entity<PreviewPanel>,
        event: &PreviewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            // Full screen: the arrows go through the list; leaving it, the keys go back to it.
            PreviewEvent::Step(delta) => {
                if let Some(view) = self.views.get(self.active) {
                    view.panel.update(cx, |p, cx| p.step_to_file(*delta, cx));
                }
            }
            PreviewEvent::Left => {
                if let Some(table) = self.table().cloned() {
                    window.focus(&table.focus_handle(cx), cx);
                }
                cx.notify();
            }
            // Full screen: the app shows nothing but the preview (see `render`).
            PreviewEvent::Entered => cx.notify(),
            PreviewEvent::Marked(error) => self.marks_changed(error.clone(), cx),
            PreviewEvent::Activated => self.focus_preview(preview, cx),
            PreviewEvent::Another => {
                self.add_preview(window, cx);
            }
        }
    }

    /// The pins of the previews, for the layout: the first's, the others'.
    pub(super) fn preview_pins(&self, cx: &App) -> (PreviewPin, Vec<PreviewPin>) {
        let pin = |p: &Entity<PreviewPanel>| {
            let p = p.read(cx);
            PreviewPin { pinned: p.pinned, file: p.shown().filter(|_| p.pinned).map(|f| f.to_path_buf()) }
        };
        (pin(&self.preview), self.more_previews.iter().map(pin).collect())
    }

    /// A pin from the layout: pinned, `preview` shows its file again.
    pub(super) fn set_preview_pin(preview: &Entity<PreviewPanel>, pin: &PreviewPin, cx: &mut Context<Self>) {
        preview.update(cx, |p, cx| {
            p.pinned = pin.pinned;
            if pin.pinned {
                p.show(pin.file.clone(), false, cx);
            }
        });
    }
}
