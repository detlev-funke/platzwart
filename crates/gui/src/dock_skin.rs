//! The dock's look: gpui-component's skin, with Platzwart's own row on top
//! of every tab group. The row
//! - scales with the zoom and carries a light accent tint,
//! - starts with a grip to drag the panel shown elsewhere (its title and
//!   the empty rest of the row drag it too), then – for a
//!   panel alone – its title, small and muted, or the tabs when the group
//!   holds several panels, then right of them the buttons of the panel
//!   shown (the pin of a file panel or a preview) – short ways for the
//!   mouse –,
//! - ends with a close button,
//! - and has a context menu on each tab.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::ResizeHandleContext;
use gpui_kit::base::dock::PanelView as BasePanelView;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{
    AnyDrag, DockAreaRenderer, DockContext, DockPlacement, DockSkin, DragPanel, DropIndicator, NodeId, PanelHandle,
    PanelState, TabGroupContext, TabGroupRenderer,
};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::*;

use crate::model::DragPreview;
use crate::panels;
use crate::zoom;

/// Height of the row at 100 % zoom.
const ROW_HEIGHT: f32 = 26.0;

pub struct Skin {
    inner: Rc<DockSkin>,
}

impl Skin {
    pub fn new(inner: Rc<DockSkin>) -> Rc<Self> {
        Rc::new(Self { inner })
    }
}

impl DockAreaRenderer for Skin {
    fn frame(&self, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        self.inner.frame(window, cx)
    }

    fn split_frame(&self, node: NodeId, axis: Axis, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        self.inner.split_frame(node, axis, window, cx)
    }

    fn center_frame(&self, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        self.inner.center_frame(window, cx)
    }

    fn render_split_handle(&self, handle: &ResizeHandleContext, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        self.inner.render_split_handle(handle, window, cx)
    }

    /// Nothing: a dock folds up only once its last panel is gone (see
    /// `tidy_docks`), and the buttons in the command bar bring panels back –
    /// a strip kept for the bottom dock's tab bar would only stay empty.
    fn closed_dock_extent(&self, _: DockPlacement) -> Pixels {
        px(0.)
    }

    fn render_dock(&self, dock: &DockContext, content: AnyElement, window: &mut Window, cx: &mut App) -> AnyElement {
        self.inner.render_dock(dock, content, window, cx)
    }

    fn build_placeholder(
        &self,
        state: &PanelState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Arc<dyn BasePanelView>> {
        self.inner.build_placeholder(state, window, cx)
    }

    fn tab_group_renderer(&self) -> Rc<dyn TabGroupRenderer> {
        Rc::new(Tabs { inner: self.inner.tab_group_renderer() })
    }
}

struct Tabs {
    inner: Rc<dyn TabGroupRenderer>,
}

impl TabGroupRenderer for Tabs {
    fn frame(&self, group: &TabGroupContext, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        self.inner.frame(group, window, cx)
    }

    fn content_frame(&self, group: &TabGroupContext, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        self.inner.content_frame(group, window, cx)
    }

    fn render_active_panel(&self, panel: AnyView, group: &TabGroupContext, window: &mut Window, cx: &mut App) -> AnyElement {
        self.inner.render_active_panel(panel, group, window, cx)
    }

    fn render_drop_indicator(&self, indicator: DropIndicator, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        self.inner.render_drop_indicator(indicator, window, cx)
    }

    fn render_empty(&self, group: &TabGroupContext, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        self.inner.render_empty(group, window, cx)
    }

    fn render_tab_bar(&self, group: &TabGroupContext, window: &mut Window, cx: &mut App) -> AnyElement {
        let visible: Vec<usize> =
            group.panels().iter().enumerate().filter(|(_, panel)| panel.visible(cx)).map(|(ix, _)| ix).collect();
        if visible.is_empty() || group.is_collapsed() {
            return self.inner.render_tab_bar(group, window, cx);
        }
        let theme = cx.theme();
        let (border, tint, muted) = (theme.border, theme.primary.opacity(0.07), theme.muted_foreground);
        let node = group.node().as_u64() as usize;
        let displayed = group.active_panel().map(|panel| panel.panel_id(cx));

        // The grip, always first, drags the panel shown; tabs only for several.
        let active_ix = group.active_ix().min(group.panels().len().saturating_sub(1));
        let shown_ix = if visible.contains(&active_ix) { active_ix } else { visible[0] };
        let grip = grip(group, shown_ix, cx);
        // A panel alone names itself quietly; several have their tabs.
        let title = (visible.len() == 1).then(|| {
            let title = div()
                .id("panel-title")
                .test_support()
                .flex_shrink_1()
                .min_w(px(0.))
                .pr_2()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_xs()
                .child(panel_title(group, shown_ix, cx));
            drags(title, group, shown_ix, cx)
        });
        let tabs = (visible.len() > 1).then(|| {
            h_flex()
                .debug_selector(|| "tab-row-tabs".into())
                .h_full()
                .children(visible.iter().map(|&ix| tab(group, ix, displayed, cx)))
                .into_any_element()
        });

        // The rest of the row: room to drop a panel behind the last tab.
        // The grey of the row drags the panel shown, like the grip.
        let space = div().id(("tab-space", node)).debug_selector(|| "tab-space".into()).flex_1().h_full();
        let space = drags(space, group, shown_ix, cx).when(group.is_droppable(), |this| {
            let (on_panel, on_item) = (group.clone(), group.clone());
            let target = theme.drop_target;
            this.drag_over::<DragPanel>(move |style, _, _, _| style.bg(target))
                .on_drop(move |drag: &DragPanel, window, cx| on_panel.drop_panel(drag.clone(), None, true, window, cx))
                .drag_over::<AnyDrag>(move |style, _, _, _| style.bg(target))
                .on_drop(move |item: &AnyDrag, window, cx| on_item.drop_item(item.clone(), None, window, cx))
        });

        let active = group.active_panel().cloned();
        let buttons = active
            .as_ref()
            .and_then(PanelHandle::of)
            .and_then(|handle| handle.toolbar_buttons(window, cx))
            .unwrap_or_default();
        let bar = active.as_ref().and_then(|panel| panels::bar(panel.panel_id(cx))).map(|bar| bar(window, cx));
        let close = active.and_then(|panel| {
            let frame = panels::frame(panel.panel_id(cx))?;
            Some(
                Button::new("panel-close")
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(IconName::X))
                    .tooltip(tr!("Close – show it again from the gear menu"))
                    .on_click(move |_, window, cx| (frame.on_close)(window, cx)),
            )
        });

        h_flex()
            .id(("tab-row", node))
            .h(zoom::scaled(ROW_HEIGHT, cx))
            .w_full()
            .flex_shrink_0()
            .bg(tint)
            .border_b_1()
            .border_color(border)
            .text_sm()
            .text_color(muted)
            .child(grip)
            .children(title)
            .children(bar.map(|bar| h_flex().h_full().items_center().child(bar)))
            .children(tabs)
            // Right of the title or the tabs: they belong to the panel shown.
            .when(!buttons.is_empty(), |this| {
                this.child(
                    h_flex()
                        .debug_selector(|| "tab-row-buttons".into())
                        .h_full()
                        .gap_0p5()
                        .children(buttons.into_iter().map(|button| button.xsmall().ghost())),
                )
            })
            .child(space)
            .child(h_flex().h_full().px_1().children(close))
            .into_any_element()
    }
}

/// What dragging panel `ix` moves, if it may go: as the dock allows, or –
/// alone where it is, e.g. the console in the bottom dock – when it roams.
fn drag_of(group: &TabGroupContext, ix: usize, cx: &App) -> Option<DragPanel> {
    let roams = || panels::frame(group.panels()[ix].panel_id(cx)).is_some_and(|f| f.roams);
    let may = group.is_draggable() || (!group.is_locked() && roams());
    may.then(|| group.drag_panel(ix, cx)).flatten()
}

/// The grip: drags the panel shown to another place.
fn grip(group: &TabGroupContext, ix: usize, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let panel = &group.panels()[ix];
    let title = panels::frame(panel.panel_id(cx)).map_or(tr!("Panel"), |f| f.title);
    let grip = h_flex()
        .id("panel-grip")
        .test_support()
        .h_full()
        .px_2()
        .cursor_grab()
        .hover(|s| s.bg(theme.list_hover))
        .tooltip(move |window, cx| {
            Tooltip::new(tr!("{title} – drag to dock it elsewhere", title = title)).build(window, cx)
        })
        .child(Icon::new(IconName::Grip).xsmall());
    drags(grip, group, ix, cx).into_any_element()
}

/// `element` drags panel `ix` elsewhere – where the dock lets it go (or it
/// roams): the grip, the title of a panel alone, the empty rest of the row.
fn drags<E: StatefulInteractiveElement + Styled>(element: E, group: &TabGroupContext, ix: usize, cx: &App) -> E {
    let Some(drag) = drag_of(group, ix, cx) else { return element };
    let title = panel_title(group, ix, cx);
    element.cursor_grab().on_drag(drag, move |drag, offset, _, cx| {
        cx.stop_propagation();
        drag.set_drag_offset(offset);
        drag.set_preview_size(size(px(160.), px(32.)));
        cx.new(|_| DragPreview::new(title.clone()))
    })
}

/// The name of panel `ix`: its tab name, else the title it was registered
/// with, else its id.
fn panel_title(group: &TabGroupContext, ix: usize, cx: &App) -> SharedString {
    let panel = &group.panels()[ix];
    PanelHandle::of(panel)
        .and_then(|handle| handle.tab_name(cx))
        .or_else(|| panels::frame(panel.panel_id(cx)).map(|f| f.title.into()))
        .unwrap_or_else(|| panel.panel_name(cx).into())
}

/// One tab: click selects it, drag moves the panel, right click offers to
/// close it.
fn tab(group: &TabGroupContext, ix: usize, displayed: Option<gpui_kit::component::dock::PanelId>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let panel = &group.panels()[ix];
    let id = panel.panel_id(cx);
    let selected = Some(id) == displayed;
    let title = panel_title(group, ix, cx);
    let drag = drag_of(group, ix, cx);
    let (fg, bg, accent, hover, target) = (theme.foreground, theme.background, theme.primary, theme.list_hover, theme.drop_target);
    let preview = title.clone();
    let others: Vec<_> = group.panels().iter().map(|p| p.panel_id(cx)).filter(|&p| p != id).collect();

    div()
        .id(("tab", ix))
        .test_support()
        .h_full()
        .px_3()
        .flex()
        .items_center()
        .flex_shrink_0()
        .whitespace_nowrap()
        .border_r_1()
        .border_color(theme.border)
        .cursor_pointer()
        .relative()
        .when(selected, |this| {
            this.bg(bg)
                .text_color(fg)
                .child(div().absolute().left_0().right_0().bottom_0().h(px(2.)).bg(accent))
        })
        .when(!selected, |this| this.hover(move |s| s.bg(hover)))
        .child(title)
        .on_click({
            let group = group.clone();
            move |_, window, cx| group.select_tab(ix, window, cx)
        })
        .when_some(drag, |this, drag| {
            this.on_drag(drag, move |drag, offset, _, cx| {
                cx.stop_propagation();
                drag.set_drag_offset(offset);
                drag.set_preview_size(size(px(160.), px(32.)));
                cx.new(|_| DragPreview::new(preview.clone()))
            })
        })
        .when(group.is_droppable(), |this| {
            let group = group.clone();
            this.drag_over::<DragPanel>(move |style, _, _, _| style.border_l_2().border_color(target))
                .on_drop(move |drag: &DragPanel, window, cx| group.drop_panel(drag.clone(), Some(ix), true, window, cx))
        })
        .context_menu(move |menu, _, _| {
            let close = panels::frame(id);
            let closable_others: Vec<_> = others.iter().filter_map(|&p| panels::frame(p)).collect();
            menu.item(PopupMenuItem::new(tr!("Close")).disabled(close.is_none()).on_click(move |_, window, cx| {
                if let Some(frame) = &close {
                    (frame.on_close)(window, cx);
                }
            }))
            .item(PopupMenuItem::new(tr!("Close others")).disabled(closable_others.is_empty()).on_click(
                move |_, window, cx| {
                    for frame in &closable_others {
                        (frame.on_close)(window, cx);
                    }
                },
            ))
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::Skin;
    use crate::panels::{self, PanelFrame};
    use gpui_kit::component::dock::{DockArea, DockLayout, DockSkin, panel_handle};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AppContext as _, Bounds, Context, Entity, FocusHandle, Focusable, IntoElement, Modifiers, MouseButton, ParentElement as _,
        Render, Styled as _, TestAppContext, Window, WindowBounds, WindowOptions, div, point, px, size,
    };

    struct Probe {
        focus: FocusHandle,
    }
    dock_panel!(Probe, "probe", "Probe");

    impl Focusable for Probe {
        fn focus_handle(&self, _: &gpui_kit::App) -> FocusHandle {
            self.focus.clone()
        }
    }

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    struct Host {
        dock: Entity<DockArea>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.dock.clone())
        }
    }

    /// A dock with one group holding `count` probes; the first one counts
    /// how often it was closed.
    fn open(cx: &mut TestAppContext, count: usize) -> (gpui_kit::AnyWindowHandle, Rc<Cell<u32>>) {
        open_roaming(cx, count, false)
    }

    fn open_roaming(cx: &mut TestAppContext, count: usize, roams: bool) -> (gpui_kit::AnyWindowHandle, Rc<Cell<u32>>) {
        cx.update(gpui_kit::init);
        let closed = Rc::new(Cell::new(0));
        let counter = closed.clone();
        let window = cx.update(|cx| {
            let bounds = Bounds { origin: point(px(0.), px(0.)), size: size(px(600.), px(400.)) };
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, |window, cx| {
                let probes: Vec<_> = (0..count).map(|_| cx.new(|cx| Probe { focus: cx.focus_handle() })).collect();
                panels::register(
                    probes[0].entity_id(),
                    PanelFrame { title: "Probe", on_close: Rc::new(move |_, _| counter.set(counter.get() + 1)), roams },
                );
                // Controls of its own (a menu button, say) in the tab row.
                panels::set_bar(probes[0].entity_id(), Rc::new(|_, _| gpui_kit::component::button::Button::new("probe-bar").into_any_element()));
                let dock = cx.new(|cx| {
                    let skin = DockSkin::new(cx);
                    DockArea::new("test", Some(1), window, cx).with_renderer(Skin::new(skin))
                });
                dock.update(cx, |area, cx| {
                    let group = probes.iter().fold(DockLayout::tabs(), |group, probe| group.panel_view(panel_handle(probe.clone()), cx));
                    area.set_center(group, window, cx);
                });
                cx.new(|_| Host { dock })
            })
            .expect("test window")
            .0
        });
        (window, closed)
    }

    #[gpui_kit::test]
    fn a_single_panel_gets_a_grip_and_a_close_button(cx: &mut TestAppContext) {
        let (window, closed) = open(cx, 1);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("panel-grip").is_some());
            assert!(window.try_find("panel-title").is_some(), "a panel alone shows its title");
            assert!(window.try_find("probe-bar").is_some(), "the panel's own controls in the row");
            assert!(window.try_find(("tab", 0usize)).is_none());
            window.click("panel-close", cx);
        })
        .unwrap();
        assert_eq!(closed.get(), 1);
    }

    /// A panel alone where it is (the console in the bottom dock) can be
    /// dragged by its grip if it roams; one that does not stays.
    #[gpui_kit::test]
    fn a_roaming_panel_alone_can_be_dragged(cx: &mut TestAppContext) {
        for roams in [true, false] {
            let (window, _) = open_roaming(cx, 1, roams);
            let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
            // By the grip, by its title, by the grey rest of the row.
            let handles = vcx.update(|window, cx| {
                window.render_frame(cx);
                [window.find("panel-grip").bounds().center(), window.find("panel-title").bounds().center()]
            });
            let space = vcx.debug_bounds("tab-space").expect("the rest of the row").center();
            for (handle, what) in handles.into_iter().zip(["grip", "title"]).chain([(space, "grey")]) {
                vcx.simulate_mouse_down(handle, MouseButton::Left, Modifiers::none());
                vcx.simulate_mouse_move(handle + point(px(40.), px(30.)), MouseButton::Left, Modifiers::none());
                assert_eq!(vcx.update(|_, cx| cx.has_active_drag()), roams, "{what}, roams: {roams}");
                vcx.simulate_mouse_up(handle + point(px(40.), px(30.)), MouseButton::Left, Modifiers::none());
                vcx.run_until_parked();
            }
        }
    }

    /// Like the console alone in the bottom dock: dragged by its grip onto
    /// the centre's tab row it moves there, and the bottom dock is empty.
    #[gpui_kit::test]
    fn the_last_panel_of_a_dock_moves_by_its_grip(cx: &mut TestAppContext) {
        use gpui_kit::component::dock::DockPlacement;
        cx.update(gpui_kit::init);
        let slot: Rc<std::cell::RefCell<Option<Entity<DockArea>>>> = Rc::default();
        let keep = slot.clone();
        let window = cx.update(|cx| {
            let bounds = Bounds { origin: point(px(0.), px(0.)), size: size(px(600.), px(400.)) };
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, |window, cx| {
                let (center, bottom) = (cx.new(|cx| Probe { focus: cx.focus_handle() }), cx.new(|cx| Probe { focus: cx.focus_handle() }));
                panels::register(bottom.entity_id(), PanelFrame { title: "Console", on_close: Rc::new(|_, _| {}), roams: true });
                let dock = cx.new(|cx| {
                    let skin = DockSkin::new(cx);
                    DockArea::new("test", Some(1), window, cx).with_renderer(Skin::new(skin))
                });
                dock.update(cx, |area, cx| {
                    area.set_center(DockLayout::tabs().panel_view(panel_handle(center.clone()), cx), window, cx);
                    area.add_panel_view(panel_handle(bottom.clone()), DockPlacement::Bottom, None, window, cx);
                });
                *keep.borrow_mut() = Some(dock.clone());
                cx.new(|_| Host { dock })
            })
            .expect("test window")
            .0
        });
        let dock = slot.borrow().clone().expect("dock");
        let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
        let grips: Vec<Bounds<gpui_kit::Pixels>> = vcx.update(|window, cx| {
            window.render_frame(cx);
            window.find_all("panel-grip").iter().map(|g| g.bounds()).collect()
        });
        assert_eq!(grips.len(), 2, "centre and bottom dock");
        let (top, below) = if grips[0].origin.y < grips[1].origin.y { (grips[0], grips[1]) } else { (grips[1], grips[0]) };
        // Onto the free part of the centre's tab row.
        let target = point(px(400.), top.center().y);
        vcx.simulate_mouse_down(below.center(), MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(below.center() + point(px(20.), px(-20.)), MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(target, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(target, MouseButton::Left, Modifiers::none());
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| dock.read(cx).is_empty(DockPlacement::Bottom, cx)), "the bottom dock is left empty");
        vcx.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.try_find(("tab", 1usize)).is_some(), "both panels share the centre now");
        });
    }

    /// Measures the height it is drawn at.
    struct Measured {
        focus: FocusHandle,
        height: Rc<Cell<gpui_kit::Pixels>>,
    }
    dock_panel!(Measured, "measured", "Measured");

    impl Focusable for Measured {
        fn focus_handle(&self, _: &gpui_kit::App) -> FocusHandle {
            self.focus.clone()
        }
    }

    impl Render for Measured {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let height = self.height.clone();
            div().size_full().child(gpui_kit::canvas(move |bounds, _, _| height.set(bounds.size.height), |_, _, _, _| {}).size_full())
        }
    }

    /// The console closed, its dock folds up and leaves nothing behind: the
    /// centre is as high again as before the console was opened.
    #[gpui_kit::test]
    fn a_closed_bottom_dock_leaves_no_strip(cx: &mut TestAppContext) {
        use gpui_kit::component::dock::DockPlacement;
        cx.update(gpui_kit::init);
        let height = Rc::new(Cell::new(px(0.)));
        // The dock and the console, handed out of the window.
        type Slot = Rc<std::cell::RefCell<Option<(Entity<DockArea>, Entity<Probe>)>>>;
        let slot: Slot = Rc::default();
        let (keep, measured) = (slot.clone(), height.clone());
        let window = cx.update(|cx| {
            let bounds = Bounds { origin: point(px(0.), px(0.)), size: size(px(600.), px(400.)) };
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, |window, cx| {
                let center = cx.new(|cx| Measured { focus: cx.focus_handle(), height: measured });
                let console = cx.new(|cx| Probe { focus: cx.focus_handle() });
                panels::register(console.entity_id(), PanelFrame { title: "Console", on_close: Rc::new(|_, _| {}), roams: true });
                let dock = cx.new(|cx| {
                    let skin = DockSkin::new(cx);
                    DockArea::new("test", Some(1), window, cx).with_renderer(Skin::new(skin))
                });
                dock.update(cx, |area, cx| area.set_center(DockLayout::tabs().panel_view(panel_handle(center), cx), window, cx));
                *keep.borrow_mut() = Some((dock.clone(), console));
                cx.new(|_| Host { dock })
            })
            .expect("test window")
            .0
        });
        let (dock, console) = slot.borrow().clone().expect("dock");
        let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
        let measure = |vcx: &mut gpui_kit::VisualTestContext| {
            vcx.update(|window, cx| window.render_frame(cx));
            height.get()
        };
        let full = measure(&mut vcx);
        // As the app does: a dock with a panel opens, an empty one folds up.
        vcx.update(|window, cx| {
            dock.update(cx, |area, cx| {
                area.add_panel_view(panel_handle(console.clone()), DockPlacement::Bottom, None, window, cx);
                if !area.is_dock_open(DockPlacement::Bottom) {
                    area.toggle_dock(DockPlacement::Bottom, window, cx);
                }
            })
        });
        assert!(measure(&mut vcx) < full, "the console takes room");
        vcx.update(|window, cx| {
            dock.update(cx, |area, cx| {
                area.remove_panel(console.clone(), window, cx);
                assert!(area.is_empty(DockPlacement::Bottom, cx));
                if area.is_dock_open(DockPlacement::Bottom) {
                    area.toggle_dock(DockPlacement::Bottom, window, cx);
                }
            })
        });
        assert_eq!(measure(&mut vcx), full, "no strip left where the console was");
    }

    #[gpui_kit::test]
    fn several_panels_get_tabs(cx: &mut TestAppContext) {
        let (window, _) = open(cx, 2);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find(("tab", 0usize)).is_some());
            assert!(window.try_find(("tab", 1usize)).is_some());
            assert!(window.try_find("panel-grip").is_some(), "the grip is always there");
            assert!(window.try_find("panel-title").is_none(), "several have their tabs instead");
        })
        .unwrap();
    }
}
