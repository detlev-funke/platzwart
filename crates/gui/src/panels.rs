//! Dock panels: the trait boilerplate, and what the tab row (see
//! `dock_skin`) needs to know about a panel — its title and how to close it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::component::dock::PanelId;
use gpui_kit::{AnyElement, App, EntityId, Window};

/// `dock_panel!(Type, "id", title)`: the id is stable; the title, usually a
/// `tr!` call, is shown (and evaluated each time, so it follows the language).
/// A block after the title adds methods of the dock's panel trait
/// (`set_active`, `on_removed`, …).
macro_rules! dock_panel {
    ($ty:ty, $name:literal, $title:expr) => {
        dock_panel!($ty, $name, $title, {});
    };
    ($ty:ty, $name:literal, $title:expr, { $($extra:tt)* }) => {
        impl gpui_kit::EventEmitter<gpui_kit::component::dock::PanelEvent> for $ty {}

        impl gpui_kit::component::dock::BasePanel for $ty {
            fn panel_name(&self) -> &'static str {
                $name
            }

            $($extra)*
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
                gpui_kit::SharedString::from($title)
            }

            fn inner_padding(&self, _: &gpui_kit::App) -> bool {
                false
            }
        }
    };
}

/// Closes a panel (from its tab row).
pub type CloseHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// What the tab row needs to know about a panel.
#[derive(Clone)]
pub struct PanelFrame {
    pub title: &'static str,
    pub on_close: CloseHandler,
    /// May be dragged elsewhere even as the only panel where it is (the
    /// dock only lets panels go that leave others behind). Tool panels
    /// roam – a dock left empty just closes –, file panels keep the
    /// centre from emptying.
    pub roams: bool,
}

/// Builds a panel's own controls for its tab row – a button with a menu,
/// say, which the dock's `toolbar_buttons` (plain buttons) cannot be.
pub type BarBuilder = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

thread_local! {
    static FRAMES: RefCell<HashMap<PanelId, PanelFrame>> = RefCell::new(HashMap::new());
    static BARS: RefCell<HashMap<PanelId, BarBuilder>> = RefCell::new(HashMap::new());
}

/// Gives `panel` (its entity id) controls of its own in the tab row.
pub fn set_bar(panel: EntityId, bar: BarBuilder) {
    BARS.with(|bars| bars.borrow_mut().insert(PanelId::from(panel), bar));
}

pub fn bar(panel: PanelId) -> Option<BarBuilder> {
    BARS.with(|bars| bars.borrow().get(&panel).cloned())
}

/// Makes `panel` (its entity id) closable from the tab row.
pub fn register(panel: EntityId, frame: PanelFrame) {
    FRAMES.with(|frames| frames.borrow_mut().insert(PanelId::from(panel), frame));
}

pub fn unregister(panel: EntityId) {
    FRAMES.with(|frames| frames.borrow_mut().remove(&PanelId::from(panel)));
}

pub fn frame(panel: PanelId) -> Option<PanelFrame> {
    FRAMES.with(|frames| frames.borrow().get(&panel).cloned())
}
