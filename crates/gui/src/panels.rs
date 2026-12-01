//! Makes a view a dockable panel with a fixed tab title.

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

            /// No heading over a panel that has its group to itself; tabs
            /// still appear when panels share a group.
            fn title_bar(&self, _: &gpui_kit::App) -> bool {
                false
            }
        }
    };
}
