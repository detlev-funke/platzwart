//! Light or dark: chosen in the settings, or following the system (the
//! default). Remembered between runs. Scrollbars always stay (slightly)
//! visible, also where Windows hides them until hovered; their thumb is
//! paler until the mouse is on it.

use gpui_kit::component::scroll::ScrollbarMode;
use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode};
use gpui_kit::{App, Global, Window};
use platzwart_core::settings;

use crate::zoom;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Design {
    /// Like the operating system, also when it switches.
    #[default]
    System,
    Light,
    Dark,
}

impl Design {
    pub const ALL: [Design; 3] = [Design::System, Design::Light, Design::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Design::System => tr!("Same as system"),
            Design::Light => tr!("Light"),
            Design::Dark => tr!("Dark"),
        }
    }

    /// How the choice is stored in `design.txt` (kept as it was).
    fn key(self) -> &'static str {
        match self {
            Design::System => "system",
            Design::Light => "hell",
            Design::Dark => "dunkel",
        }
    }
}

struct Chosen(Design);

impl Global for Chosen {}

pub fn design(cx: &App) -> Design {
    cx.try_global::<Chosen>().map_or(Design::System, |chosen| chosen.0)
}

/// Switches to `design` and remembers it.
pub fn set(design: Design, window: &mut Window, cx: &mut App) {
    cx.set_global(Chosen(design));
    apply(window, cx);
    let _ = settings::write(FILE, &format!("{}\n", design.key()));
}

/// Applies the remembered design (at startup).
pub fn restore(window: &mut Window, cx: &mut App) {
    let saved = settings::read(FILE).unwrap_or_default();
    let design = Design::ALL.into_iter().find(|d| d.key() == saved.trim()).unwrap_or_default();
    cx.set_global(Chosen(design));
    apply(window, cx);
}

/// The system switched between light and dark.
pub fn system_changed(window: &mut Window, cx: &mut App) {
    if design(cx) == Design::System {
        apply(window, cx);
    }
}

fn apply(window: &mut Window, cx: &mut App) {
    let mode = match design(cx) {
        Design::System => ThemeMode::from(window.appearance()),
        Design::Light => ThemeMode::Light,
        Design::Dark => ThemeMode::Dark,
    };
    if cx.theme().mode != mode {
        Theme::change(mode, Some(window), cx);
        // A fresh theme: put the zoom back.
        zoom::reapply(cx);
        window.refresh();
    }
    if cx.theme().scrollbar_mode != ScrollbarMode::Always {
        Theme::set_scrollbar_mode(ScrollbarMode::Always, cx);
    }
    soften_scrollbars(cx);
}

/// How much of its hovered color a scrollbar's thumb keeps at rest.
const RESTING_THUMB: f32 = 0.55;

/// The thumb at rest: the color it has under the mouse, paler – a
/// scrollbar draws less of the eye until it is wanted. The theme's own
/// thumb is nearly as strong at rest as hovered. A fresh theme (light ↔
/// dark) brings its own colors, so this follows every switch.
fn soften_scrollbars(cx: &mut App) {
    let resting = cx.theme().scrollbar_thumb_hover.opacity(RESTING_THUMB);
    if cx.theme().scrollbar_thumb != resting {
        Theme::update(cx, |theme| theme.scrollbar_thumb = resting);
    }
}

const FILE: &str = "design.txt";

#[cfg(test)]
mod tests {
    use super::{Design, design, set};
    use crate::zoom;
    use gpui_kit::component::ActiveTheme as _;
    use gpui_kit::{
        AppContext as _, Bounds, Context, IntoElement, Render, TestAppContext, Window, WindowBounds, WindowOptions,
        div, point, px, size,
    };

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[gpui_kit::test]
    fn switching_the_design_keeps_the_zoom(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.update(|cx| {
            let bounds = Bounds { origin: point(px(0.), px(0.)), size: size(px(200.), px(100.)) };
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| Blank)).expect("test window").0
        });
        cx.update_window(window, |_, window, cx| {
            zoom::set(1.25, window, cx);
            set(Design::Dark, window, cx);
            assert_eq!(design(cx), Design::Dark);
            assert!(cx.theme().mode.is_dark());
            assert_eq!(cx.theme().font_size, px(20.));
            set(Design::Light, window, cx);
            assert!(!cx.theme().mode.is_dark());
            assert_eq!(cx.theme().font_size, px(20.));
            // Scrollbars stay visible, whatever the system hides.
            assert_eq!(cx.theme().scrollbar_mode, gpui_kit::component::scroll::ScrollbarMode::Always);
        })
        .unwrap();
    }

    /// At rest a scrollbar's thumb is paler than under the mouse, in light
    /// and in dark, also after switching; hovered it keeps the theme's own
    /// color.
    #[gpui_kit::test]
    fn the_resting_scrollbar_thumb_is_paler(cx: &mut TestAppContext) {
        use super::RESTING_THUMB;
        use gpui_kit::component::{Theme, ThemeMode};
        cx.update(gpui_kit::init);
        let window = cx.update(|cx| {
            let bounds = Bounds { origin: point(px(0.), px(0.)), size: size(px(200.), px(100.)) };
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| Blank)).expect("test window").0
        });
        cx.update_window(window, |_, window, cx| {
            // The themes' own hovered colors, before anything is changed.
            let own = |mode: ThemeMode, cx: &mut gpui_kit::App| {
                Theme::change(mode, None, cx);
                cx.theme().tokens.scrollbar_thumb_hover.color
            };
            let (dark_hover, light_hover) = (own(ThemeMode::Dark, cx), own(ThemeMode::Light, cx));
            assert!(cx.theme().scrollbar_thumb.a > 0.85, "the theme's own thumb at rest is nearly as strong");
            for (design, hover) in [(Design::Light, light_hover), (Design::Dark, dark_hover), (Design::Light, light_hover)] {
                set(design, window, cx);
                let tokens = cx.theme().tokens;
                assert_eq!(tokens.scrollbar_thumb_hover.color, hover, "{design:?}: hovered as the theme has it");
                assert_eq!(tokens.scrollbar_thumb.color, hover.opacity(RESTING_THUMB), "{design:?}: paler at rest");
                assert!(tokens.scrollbar_thumb.color.a < hover.a, "{design:?}");
            }
        })
        .unwrap();
    }
}
