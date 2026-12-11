//! The login a computer in the network wants, as Explorer asks for it: user
//! name (`DOMAIN\user` too), password, and whether the system is to keep it
//! (the Credential Manager, the keyring). The user name typed last for a
//! computer is offered again (this run only); passwords are never kept
//! here.

use std::cell::RefCell;
use std::collections::HashMap;

use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::dialog_choices::{Choice, Choices, Kind, WithChoices as _};
use crate::index::network::{Login, Wants};

thread_local! {
    /// The user name typed last, by computer (lower case).
    static USERS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

/// What the dialog asks.
pub struct LoginAsk {
    /// The place, as shown: `\\NAS\Privat`.
    pub place: String,
    /// The computer, for the user name offered.
    pub server: String,
    /// Asked for the first time, or again (the login was not taken).
    pub wants: Wants,
    /// What the system said.
    pub error: Option<String>,
}

struct LoginForm {
    user: Entity<InputState>,
    password: Entity<InputState>,
    remember: bool,
}

impl Render for LoginForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let remember = if cfg!(windows) {
            tr!("Remember in the Credential Manager")
        } else if cfg!(target_os = "macos") {
            tr!("Remember in the keychain")
        } else {
            tr!("Remember in the keyring")
        };
        v_flex()
            .gap_2()
            .child(Input::new(&self.user))
            .child(Input::new(&self.password))
            .child(Checkbox::new("login-remember").label(remember).checked(self.remember).on_click(cx.listener(
                |this, checked: &bool, _, cx| {
                    this.remember = *checked;
                    cx.notify();
                },
            )))
    }
}

/// Asks for a login; `on_ok` gets it ("Log in" or Enter, once a user name
/// is there).
pub fn ask_login(ask: LoginAsk, window: &mut Window, cx: &mut App, on_ok: impl Fn(Login, &mut Window, &mut App) + 'static) {
    let LoginAsk { place, server, wants, error } = ask;
    let key = server.to_lowercase();
    let last = USERS.with(|users| users.borrow().get(&key).cloned()).unwrap_or_default();
    let user = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("User name (or DOMAIN\\user)")).default_value(last.clone()));
    let password = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Password")).masked(true));
    let form = cx.new(|_| LoginForm { user: user.clone(), password: password.clone(), remember: false });
    let confirm = {
        let form = form.clone();
        move |window: &mut Window, cx: &mut App| {
            let form = form.read(cx);
            let (typed, secret, remember) = (form.user.read(cx).value().to_string(), form.password.read(cx).value().to_string(), form.remember);
            if typed.trim().is_empty() {
                let field = form.user.focus_handle(cx);
                window.focus(&field, cx);
                return;
            }
            USERS.with(|users| users.borrow_mut().insert(key.clone(), typed.trim().to_string()));
            window.close_dialog(cx);
            on_ok(Login::typed(&typed, &secret, remember), window, cx);
        }
    };
    let choices = Choices::beside_input(vec![Choice::cancel(tr!("Cancel")), Choice::checked(tr!("Log in"), Kind::Plain, confirm)], 1, cx);
    let title: SharedString = tr!("Log in to {place}", place = place).into();
    let note: SharedString = match wants {
        Wants::OtherLogin => tr!("The user name or password was not taken."),
        _ => tr!("This computer wants a user name and password."),
    }
    .into();
    window.open_dialog(cx, move |dialog, window, cx| {
        let theme = cx.theme();
        let (muted, danger) = (theme.muted_foreground, theme.danger);
        dialog
            .title(title.clone())
            .w(px(420.))
            .child(
                v_flex()
                    .gap_2()
                    .child(div().text_sm().when(wants == Wants::OtherLogin, |this| this.text_color(danger)).child(note.clone()))
                    .children(error.clone().map(|error| div().text_xs().text_color(muted).child(error)))
                    .child(form.clone()),
            )
            .choices(&choices, window, cx)
    });
    // Where something is to be typed.
    let field = if last.is_empty() { user.focus_handle(cx) } else { password.focus_handle(cx) };
    window.focus(&field, cx);
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{
        AppContext as _, Bounds, Context, IntoElement, Render, Styled as _, TestAppContext, VisualTestContext, Window, WindowBounds,
        WindowOptions, div, point, px, size,
    };

    use super::{LoginAsk, Wants, ask_login};
    use crate::index::network::Login;

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    fn open(cx: &mut TestAppContext) -> VisualTestContext {
        cx.update(gpui_kit::init);
        let window = cx.update(|cx| {
            let bounds = Bounds { origin: point(px(0.), px(0.)), size: size(px(600.), px(400.)) };
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| Blank)).expect("test window").0
        });
        VisualTestContext::from_window(window, cx)
    }

    fn dialog_open(cx: &mut VisualTestContext) -> bool {
        cx.run_until_parked();
        cx.update(|window, cx| window.has_active_dialog(cx))
    }

    fn ask(cx: &mut VisualTestContext, server: &str) -> Rc<RefCell<Vec<Login>>> {
        let got = Rc::new(RefCell::new(Vec::new()));
        let log = got.clone();
        let server = server.to_string();
        cx.update(|window, cx| {
            let ask = LoginAsk { place: format!(r"\\{server}\Privat"), server, wants: Wants::Login, error: Some("Zugriff verweigert".into()) };
            ask_login(ask, window, cx, move |login, _, _| log.borrow_mut().push(login));
        });
        cx.run_until_parked();
        got
    }

    /// User name (with its domain), Tab, password, Enter: the login. Without
    /// a user name the dialog stays. Next time the user name is offered and
    /// the password is what is typed.
    #[gpui_kit::test]
    fn a_login_is_typed(cx: &mut TestAppContext) {
        let cx = &mut open(cx);
        let got = ask(cx, "NAS");
        cx.simulate_keystrokes("enter");
        assert!(dialog_open(cx), "no user name: the dialog stays");
        assert!(got.borrow().is_empty());
        cx.simulate_input(r"BUERO\jan");
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        cx.simulate_input("geheim");
        cx.simulate_keystrokes("enter");
        assert!(!dialog_open(cx), "logged in: closed");
        assert_eq!(*got.borrow(), [Login::typed(r"BUERO\jan", "geheim", false)]);

        let got = ask(cx, "nas");
        cx.simulate_input("anders");
        cx.simulate_keystrokes("enter");
        assert!(!dialog_open(cx));
        assert_eq!(*got.borrow(), [Login::typed(r"BUERO\jan", "anders", false)], "the user name offered again");
    }

    /// Escape: nothing happens.
    #[gpui_kit::test]
    fn escape_logs_in_nowhere(cx: &mut TestAppContext) {
        let cx = &mut open(cx);
        let got = ask(cx, "PC");
        cx.simulate_input("jan");
        cx.simulate_keystrokes("escape");
        assert!(!dialog_open(cx));
        assert!(got.borrow().is_empty());
    }
}
