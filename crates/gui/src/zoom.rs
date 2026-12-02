//! Zoom: scales fonts and row heights. Set with Ctrl + mouse wheel, a touchpad
//! pinch or the slider in the settings card; remembered between runs.

use std::cell::Cell;

use gpui_kit::component::Theme;
use gpui_kit::{
    App, DispatchPhase, Global, IntoElement, PinchEvent, Pixels, ScrollDelta, ScrollEvent, Styled as _, Window, canvas,
    px,
};
use platzwart_core::browse;

const BASE_FONT: f32 = 16.0;
const BASE_MONO: f32 = 13.0;
pub const MIN: f32 = 0.7;
pub const MAX: f32 = 2.0;
/// One zoom step.
const STEP: f32 = 0.05;
/// Touchpad scrolling with Ctrl held: pixels per zoom step.
const PIXELS_PER_STEP: f32 = 40.0;
/// Touchpad pinch: change of scale per zoom step.
const PINCH_PER_STEP: f32 = 0.05;

/// The zoom, kept apart from the theme: switching between light and dark
/// loads a fresh theme with the default font sizes.
struct Zoom(f32);

impl Global for Zoom {}

/// The current zoom factor (1.0 = 100 %).
pub fn factor(cx: &App) -> f32 {
    cx.try_global::<Zoom>().map_or(1.0, |zoom| zoom.0)
}

/// A length scaled with the zoom.
pub fn scaled(value: f32, cx: &App) -> Pixels {
    px((value * factor(cx)).round())
}

pub fn set(factor: f32, window: &mut Window, cx: &mut App) {
    let factor = (factor * 20.0).round() / 20.0; // 5 % steps
    let factor = factor.clamp(MIN, MAX);
    cx.set_global(Zoom(factor));
    reapply(cx);
    window.refresh();
    // Tests must not touch the real settings.
    if let Some(file) = file().filter(|_| !cfg!(test)) {
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(file, format!("{factor}\n"));
    }
}

/// Sets the theme's font sizes for the zoom (also after a theme change).
pub fn reapply(cx: &mut App) {
    let factor = factor(cx);
    let theme = Theme::global_mut(cx);
    theme.font_size = px(BASE_FONT * factor);
    theme.mono_font_size = px(BASE_MONO * factor);
}

/// Apply the remembered zoom (at startup).
pub fn restore(window: &mut Window, cx: &mut App) {
    let saved = file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| t.trim().parse::<f32>().ok());
    if let Some(factor) = saved.filter(|f| (MIN..=MAX).contains(f)) {
        set(factor, window, cx);
    }
}

fn file() -> Option<std::path::PathBuf> {
    browse::config_dir().map(|d| d.join("zoom.txt"))
}

/// An invisible element that turns Ctrl + mouse wheel and touchpad pinches
/// into zoom steps, wherever the pointer is. Paint it before everything
/// else: capture listeners run in the order they were registered, and a
/// list would otherwise claim the wheel for scrolling first.
pub fn wheel_listener() -> impl IntoElement {
    canvas(
        |_, _, _| {},
        |_, _, window, _| {
            window.on_mouse_event(|event: &ScrollEvent, phase, window, cx| {
                let modifiers = event.modifiers;
                if phase != DispatchPhase::Capture || !(modifiers.control || modifiers.platform) {
                    return;
                }
                cx.stop_propagation();
                let steps = match event.delta {
                    // A wheel notch is one step, however many lines it scrolls.
                    ScrollDelta::Lines(delta) => delta.y.signum(),
                    ScrollDelta::Pixels(delta) => whole_steps(delta.y.as_f32() / PIXELS_PER_STEP),
                };
                if steps != 0.0 {
                    set(factor(cx) + STEP * steps, window, cx);
                }
            });
            window.on_mouse_event(|event: &PinchEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                cx.stop_propagation();
                let steps = whole_steps(event.delta / PINCH_PER_STEP);
                if steps != 0.0 {
                    set(factor(cx) + STEP * steps, window, cx);
                }
            });
        },
    )
    .absolute()
    .size_0()
}

thread_local! {
    /// Fractions of a step left over from smooth touchpad deltas.
    static PENDING: Cell<f32> = const { Cell::new(0.0) };
}

/// Adds `steps` to what is pending and takes out the whole steps.
fn whole_steps(steps: f32) -> f32 {
    PENDING.with(|pending| {
        let total = pending.get() + steps;
        let whole = total.trunc();
        pending.set(total - whole);
        whole
    })
}

#[cfg(test)]
mod tests {
    use super::{factor, wheel_listener, whole_steps};
    use gpui_kit::test::{TestEventExt as _, TestSupportExt as _, TestWindowExt as _};
    use gpui_kit::{
        AppContext as _, Context, DispatchPhase, InteractiveElement as _, IntoElement, Modifiers, ParentElement as _,
        Render, ScrollDelta, ScrollEvent, Styled as _, TestAppContext, Window, WindowBounds, WindowOptions, canvas,
        div, point, px, size,
    };

    /// A list that, like a table's scroll area, claims every wheel event in
    /// the capture phase.
    struct GreedyList;

    impl Render for GreedyList {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let greedy = canvas(
                |_, _, _| {},
                |_, _, window, _| {
                    window.on_mouse_event(|_: &ScrollEvent, phase, _, cx| {
                        if phase == DispatchPhase::Capture {
                            cx.stop_propagation();
                        }
                    });
                },
            )
            .size_full();
            div()
                .size_full()
                .child(wheel_listener())
                .child(div().id("list").test_support().size_full().child(greedy))
        }
    }

    #[gpui_kit::test]
    fn ctrl_wheel_zooms_even_over_a_list_that_claims_the_wheel(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.update(|cx| {
            let bounds = gpui_kit::Bounds { origin: point(px(0.), px(0.)), size: size(px(400.), px(300.)) };
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| GreedyList)).expect("test window").0
        });
        cx.update_window(window, |_, window, cx| {
            let before = factor(cx);
            window.change_modifiers(Modifiers::control(), cx);
            window.scroll("list", ScrollDelta::Lines(point(0., 3.)), cx);
            assert!((factor(cx) - (before + 0.05)).abs() < 1e-4, "zoomed in one step");
            window.scroll("list", ScrollDelta::Lines(point(0., -3.)), cx);
            assert!((factor(cx) - before).abs() < 1e-4, "and back out");
            // Without Ctrl the wheel belongs to the list.
            window.change_modifiers(Modifiers::none(), cx);
            window.scroll("list", ScrollDelta::Lines(point(0., 3.)), cx);
            assert!((factor(cx) - before).abs() < 1e-4, "plain wheel does not zoom");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn smooth_deltas_add_up_to_whole_steps(_: &mut TestAppContext) {
        assert_eq!(whole_steps(0.4), 0.0);
        assert_eq!(whole_steps(0.4), 0.0);
        assert_eq!(whole_steps(0.4), 1.0); // 1.2: one step, 0.2 left
        assert_eq!(whole_steps(-1.2), -1.0); // -1.0: one step back, 0 left
        assert_eq!(whole_steps(0.0), 0.0);
    }
}
