//! Dragging with the right mouse button, as in Explorer: let go, a menu asks
//! what to do there – move, copy, link, extract … (see `app::drop_menu`).
//!
//! gpui drags with the left button only, and context menus open as soon as
//! the right button goes down. So a right press on something that can be
//! dragged (an entry of the list, a tile, a folder in the tree – each calls
//! [`press`]) is held back here. Moved a few pixels with the button down,
//! gpui's own drag starts from where it was pressed: a left press there is
//! handed to gpui, and from then on it is the drag a left press starts –
//! everything that takes drops takes it as ever. Let go without moving,
//! the press is handed on as it came, and the context menu opens – as the
//! button goes up, as in Explorer.
//!
//! [`take_drop`] tells a drop from such a drag – or from outside, dragged
//! with the right button (on Windows from Explorer or the desktop: the
//! button is read while the files are over the window, see
//! [`outside_moved`]).

use std::cell::{Cell, RefCell};

use gpui_kit::*;

/// How far the pointer moves, the button held, before it is a drag.
const THRESHOLD: f32 = 4.;

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Idle,
    /// Pressed on something to drag, not moved yet.
    Pressed { window: WindowId, at: Point<Pixels>, modifiers: Modifiers },
    /// gpui's drag runs, the right button held.
    Dragging,
    /// Let go while dragging: the drop that follows asks.
    Dropped,
    /// Files from outside over the window, the right button held.
    Outside,
}

thread_local! {
    static STATE: Cell<State> = const { Cell::new(State::Idle) };
    /// A press handed on (to gpui, or to the context menu): the listeners
    /// that hold presses back let it through.
    static HANDING_ON: Cell<bool> = const { Cell::new(false) };
    /// The windows whose root view has [`listener`]: only there is a press
    /// held back (elsewhere nothing would hand it on).
    static LISTENING: RefCell<Vec<WindowId>> = const { RefCell::new(Vec::new()) };
    /// Tests: the right button as if held while files come from outside.
    #[cfg(test)]
    static HELD: Cell<bool> = const { Cell::new(false) };
}

/// For the capture listener (`capture_any_mouse_down`) of something that
/// can be dragged: a right press is held back (see the module's text).
pub fn press(event: &MouseDownEvent, window: &mut Window, cx: &mut App) {
    let id = window.window_handle().window_id();
    if event.button != MouseButton::Right || HANDING_ON.get() || !LISTENING.with_borrow(|l| l.contains(&id)) {
        return;
    }
    STATE.set(State::Pressed { window: id, at: event.position, modifiers: event.modifiers });
    cx.stop_propagation();
}

/// Whether the left press gpui is handed just now starts a right drag:
/// what a left press does besides (opening a folder in the tree) is not
/// wanted then.
pub fn starting() -> bool {
    HANDING_ON.get() && STATE.get() == State::Dragging
}

/// Whether the drop going on comes from a drag with the right button –
/// asked once per drop.
pub fn take_drop() -> bool {
    matches!(STATE.replace(State::Idle), State::Dropped | State::Outside)
}

/// The drag went on to the system's drag and drop (past the window's
/// edge): back over the window it is one from outside.
pub fn handed_on() {
    if STATE.get() == State::Dragging {
        STATE.set(State::Idle);
    }
}

/// Files from outside moved over the window (gpui's drag of
/// `ExternalPaths`): whether the right button drags them.
pub fn outside_moved() {
    if matches!(STATE.get(), State::Idle | State::Outside | State::Dropped) {
        STATE.set(if right_button_held() { State::Outside } else { State::Idle });
    }
}

/// Tests: drag files from outside with the right button (`true`) or not.
#[cfg(test)]
pub fn pretend_right_held(held: bool) {
    HELD.set(held);
}

/// The window's listeners, for its root view: to be drawn first (its
/// capture listeners come before those of what can be dragged), every time.
pub fn listener() -> impl IntoElement {
    canvas(|_, _, _| {}, |_, _, window, _| listen(window))
}

fn listen(window: &mut Window) {
    let id = window.window_handle().window_id();
    LISTENING.with_borrow_mut(|l| {
        if !l.contains(&id) {
            l.push(id);
        }
    });
    window.on_mouse_event(|event: &MouseDownEvent, phase, _, _| {
        if phase != DispatchPhase::Capture || HANDING_ON.get() {
            return;
        }
        // A drop asked about earlier went nowhere; another button while one
        // is held back: no drag, no menu.
        match STATE.get() {
            State::Dropped | State::Outside => STATE.set(State::Idle),
            State::Pressed { .. } if event.button != MouseButton::Right => STATE.set(State::Idle),
            _ => {}
        }
    });
    window.on_mouse_event(|event: &MouseMoveEvent, phase, window, cx| {
        if phase != DispatchPhase::Capture {
            return;
        }
        let State::Pressed { window: id, at, .. } = STATE.get() else { return };
        if id != window.window_handle().window_id() {
            return;
        }
        // Let go where it was not seen (outside the window): nothing.
        if event.pressed_button != Some(MouseButton::Right) {
            STATE.set(State::Idle);
            return;
        }
        if (event.position - at).magnitude() <= THRESHOLD as f64 {
            return;
        }
        STATE.set(State::Dragging);
        let to = event.position;
        // Not inside this event: gpui hands its events out one at a time.
        window.defer(cx, move |window, cx| {
            HANDING_ON.set(true);
            let down = MouseDownEvent { button: MouseButton::Left, position: at, modifiers: Modifiers::none(), click_count: 1, first_mouse: false };
            window.dispatch_event(PlatformInput::MouseDown(down), cx);
            let moved = MouseMoveEvent { position: to, pressed_button: Some(MouseButton::Left), modifiers: Modifiers::none() };
            window.dispatch_event(PlatformInput::MouseMove(moved), cx);
            HANDING_ON.set(false);
        });
    });
    window.on_mouse_event(|event: &MouseUpEvent, phase, window, cx| {
        if phase != DispatchPhase::Capture || event.button != MouseButton::Right || HANDING_ON.get() {
            return;
        }
        match STATE.get() {
            State::Pressed { window: id, at, modifiers } if id == window.window_handle().window_id() => {
                STATE.set(State::Idle);
                // Not moved: the press and this, handed on as they came –
                // the context menu opens.
                cx.stop_propagation();
                let up = event.clone();
                window.defer(cx, move |window, cx| {
                    HANDING_ON.set(true);
                    let down = MouseDownEvent { button: MouseButton::Right, position: at, modifiers, click_count: up.click_count.max(1), first_mouse: false };
                    window.dispatch_event(PlatformInput::MouseDown(down), cx);
                    window.dispatch_event(PlatformInput::MouseUp(up), cx);
                    HANDING_ON.set(false);
                });
            }
            State::Dragging => STATE.set(State::Dropped),
            _ => {}
        }
    });
}

/// Whether the right mouse button is down now – the one that is right for
/// the user (Windows swaps them for the left hand).
#[cfg(all(windows, not(test)))]
fn right_button_held() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};
    // SAFETY: plain queries of the system's state.
    unsafe {
        let key = if GetSystemMetrics(SM_SWAPBUTTON) != 0 { VK_LBUTTON } else { VK_RBUTTON };
        GetAsyncKeyState(key as i32) < 0
    }
}

/// Other systems tell no button with files dragged in from outside.
#[cfg(all(not(windows), not(test)))]
fn right_button_held() -> bool {
    false
}

#[cfg(test)]
fn right_button_held() -> bool {
    HELD.get()
}
