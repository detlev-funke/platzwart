//! Dock panels: the trait boilerplate, and the slim frame every panel draws
//! on top instead of a heading — a grip to drag it to another place in the
//! dock, and a close button.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{DockArea, DockPlacement, DragPanel, PanelId};
use gpui_kit::component::{Icon, Sizable as _, h_flex};
use gpui_kit::*;

use crate::model::DragPreview;

macro_rules! dock_panel {
    ($ty:ty, $name:literal, $title:literal) => {
        impl gpui_kit::EventEmitter<gpui_kit::component::dock::PanelEvent> for $ty {}

        impl gpui_kit::component::dock::BasePanel for $ty {
            fn panel_name(&self) -> &'static str {
                $name
            }
        }

        impl gpui_kit::component::dock::Panel for $ty {
            fn tab_name(&self, _: &gpui_kit::App) -> Option<gpui_kit::SharedString> {
                Some($title.into())
            }

            fn title(
                &mut self,
                _: &mut gpui_kit::Window,
                _: &mut gpui_kit::Context<Self>,
            ) -> impl gpui_kit::IntoElement {
                $title
            }

            fn inner_padding(&self, _: &gpui_kit::App) -> bool {
                false
            }

            /// No heading over a panel that has its group to itself; the
            /// panel draws its own frame (see `PanelFrame`).
            fn title_bar(&self, _: &gpui_kit::App) -> bool {
                false
            }
        }
    };
}

/// Closes a panel (from its frame).
pub type CloseHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// What a panel needs to draw its frame: where it is docked and how to close it.
#[derive(Clone)]
pub struct PanelFrame {
    pub dock: WeakEntity<DockArea>,
    pub title: &'static str,
    pub on_close: CloseHandler,
}

impl PanelFrame {
    /// The strip on top of the panel `panel` (its entity id).
    /// `extra` goes before the close button (the pin of a file panel).
    pub fn render(&self, panel: EntityId, extra: Option<AnyElement>, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let id = PanelId::from(panel);
        let source = self.dock.upgrade().and_then(|dock| {
            let dock = dock.read(cx);
            [DockPlacement::Center, DockPlacement::Left, DockPlacement::Right, DockPlacement::Bottom]
                .into_iter()
                .find_map(|placement| dock.layout(placement)?.find_panel_node(id))
        });
        let title = self.title;
        let on_close = self.on_close.clone();

        h_flex()
            .id(("panel-frame", panel.as_u64() as usize))
            .h(px(20.))
            .px_1()
            .flex_shrink_0()
            .justify_between()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .id(("panel-grip", panel.as_u64() as usize))
                    .h_full()
                    .px_1()
                    .gap_1()
                    .rounded_sm()
                    .cursor_grab()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .hover(|s| s.bg(theme.list_hover))
                    .tooltip(move |window, cx| Tooltip::new(format!("{title} – ziehen, um es anders anzudocken")).build(window, cx))
                    .child(Icon::new(IconName::GripHorizontal).xsmall())
                    .when_some(source, |this, source| {
                        this.on_drag(DragPanel::new(id, source), move |drag, offset, _, cx| {
                            cx.stop_propagation();
                            drag.set_drag_offset(offset);
                            drag.set_preview_size(size(px(160.), px(32.)));
                            cx.new(|_| DragPreview(title.into()))
                        })
                    }),
            )
            .child(
                h_flex().gap_0p5().children(extra).child(Button::new(("panel-close", panel.as_u64() as usize))
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(IconName::X))
                    .tooltip("Schließen – über das Zahnrad wieder einblenden")
                    .on_click(move |_, window, cx| on_close(window, cx))),
            )
            .into_any_element()
    }
}

use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
