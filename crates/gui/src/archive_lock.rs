//! Archives locked with a password (ZIP, 7z), in the window: the passwords
//! entered in this session, and the dialog that asks for one.
//!
//! A password typed is kept in memory only, for this session: it is never
//! written anywhere – not into the settings, not into a log or the crash
//! report –, and Platzwart forgets it when it closes. Before the dialog
//! asks, the passwords entered so far are tried on the archive (on a
//! thread): an archive opened once opens again without asking, and ten
//! archives sealed with the same password ask once.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, v_flex};
use gpui_kit::*;
use platzwart_archive::{Lock, Password};

use crate::dialog_choices::{Choice, Choices, Kind, WithChoices as _};

/// At most this many passwords are kept, the last entered.
const KEPT: usize = 16;

/// The passwords entered, the last first, each with the archives it opened.
#[derive(Default)]
pub struct Known(Vec<(Password, Vec<PathBuf>)>);

impl Known {
    /// Notes that `password` opens `archive`; it goes first.
    pub fn remember(&mut self, archive: &Path, password: &Password) {
        let mut archives = match self.0.iter().position(|(known, _)| known == password) {
            Some(ix) => self.0.remove(ix).1,
            None => Vec::new(),
        };
        if !archives.iter().any(|known| known == archive) {
            archives.push(archive.to_path_buf());
        }
        self.0.insert(0, (password.clone(), archives));
        self.0.truncate(KEPT);
    }

    /// The passwords to try on `archive`: those that opened it first, then
    /// the others – the last entered first.
    pub fn candidates(&self, archive: &Path) -> Vec<Password> {
        let (own, others): (Vec<_>, Vec<_>) = self.0.iter().partition(|(_, archives)| archives.iter().any(|known| known == archive));
        own.into_iter().chain(others).map(|(password, _)| password.clone()).collect()
    }
}

/// This session's passwords.
static KNOWN: Mutex<Known> = Mutex::new(Known(Vec::new()));

fn known() -> std::sync::MutexGuard<'static, Known> {
    KNOWN.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Notes for this session that `password` opens `archive`.
pub fn remember(archive: &Path, password: &Password) {
    known().remember(archive, password);
}

/// What reading an archive needs.
#[derive(Clone, Debug)]
pub enum Key {
    /// Nothing: it is not locked – or its lock cannot be read, which
    /// reading it then tells.
    Open,
    /// This password, entered before in this session.
    Known(Password),
    /// A password not entered yet: to be asked for.
    Ask(Lock),
}

/// What `archive` needs to be read: reads its table of contents and tries
/// the passwords of this session on it. Blocking: for a thread.
pub fn find_key(archive: &Path) -> Key {
    let Ok(Some(lock)) = platzwart_archive::lock(archive) else { return Key::Open };
    let candidates = known().candidates(archive);
    for password in candidates {
        if platzwart_archive::check_password(archive, &password).unwrap_or(false) {
            remember(archive, &password);
            return Key::Known(password);
        }
    }
    Key::Ask(lock)
}

/// The passwords of this session to try on `archive`: those that opened it
/// first.
pub fn candidates(archive: &Path) -> Vec<Password> {
    known().candidates(archive)
}

/// What the dialog hands over: the password that opens the archive (it is
/// remembered for the session), or `None`: cancelled.
pub type Answer = Box<dyn FnOnce(Option<Password>, &mut Window, &mut App)>;

/// Where the dialog is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asking {
    /// Waits for a password.
    Typing,
    /// The one typed is being checked (on a thread).
    Checking,
    /// The one typed was wrong: it says so, and waits for another.
    Wrong,
}

/// Asks for the password of `archive` (locked as `lock`) until one typed
/// opens it – checked on a thread while the dialog stays; a wrong one
/// empties the field and says so – or the dialog is cancelled (also by
/// Esc). `answer` is called once, after the dialog is gone.
pub fn ask(archive: PathBuf, lock: Lock, window: &mut Window, cx: &mut App, answer: Answer) {
    let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let method = lock.method.to_string();
    let note = if lock.names {
        tr!("Encrypted with {method}, the names of its files too.", method = method)
    } else {
        tr!("Encrypted with {method}.", method = method)
    };
    let input = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr!("Password")));
    let state = Rc::new(Cell::new(Asking::Typing));
    // Taken once: by a password that opens it, or by cancelling. Taken,
    // the dialog is gone (or going).
    let answer = Rc::new(RefCell::new(Some(answer)));
    let cancel = {
        let answer = answer.clone();
        move |window: &mut Window, cx: &mut App| {
            if let Some(answer) = answer.borrow_mut().take() {
                window.defer(cx, move |window, cx| answer(None, window, cx));
            }
        }
    };
    let ok = {
        let (input, answer, state) = (input.clone(), answer.clone(), state.clone());
        move |window: &mut Window, cx: &mut App| {
            let typed = input.read(cx).value().to_string();
            if typed.is_empty() || state.get() == Asking::Checking {
                return;
            }
            state.set(Asking::Checking);
            window.refresh();
            let password = Password::new(typed);
            let check = cx.background_executor().spawn({
                let (archive, password) = (archive.clone(), password.clone());
                async move { platzwart_archive::check_password(&archive, &password) }
            });
            let (archive, answer, state, input) = (archive.clone(), answer.clone(), state.clone(), input.clone());
            window
                .spawn(cx, async move |cx| {
                    let right = check.await;
                    cx.update(|window, cx| {
                        // Cancelled meanwhile: nothing more to do.
                        if answer.borrow().is_none() {
                            return;
                        }
                        if matches!(right, Ok(false)) {
                            state.set(Asking::Wrong);
                            input.update(cx, |i, cx| i.set_value("", window, cx));
                            window.focus(&input.focus_handle(cx), cx);
                            window.refresh();
                            return;
                        }
                        let Some(answer) = answer.borrow_mut().take() else { return };
                        window.close_dialog(cx);
                        // Right – or the archive not to be read: reading it
                        // then tells why.
                        if matches!(right, Ok(true)) {
                            remember(&archive, &password);
                        }
                        answer(Some(password), window, cx);
                    })
                    .ok();
                })
                .detach();
        }
    };
    let choices = Choices::beside_input(vec![Choice::new(tr!("Cancel"), Kind::Plain, cancel.clone()), Choice::checked(tr!("OK"), Kind::Plain, ok)], 1, cx);
    let dialog_input = input.clone();
    let title = tr!("Password for “{name}”", name = name);
    window.open_dialog(cx, move |dialog, window, cx| {
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let cancel = cancel.clone();
        let said = match state.get() {
            Asking::Typing => None,
            Asking::Checking => Some(("password-checking", muted, tr!("Checking the password …"))),
            Asking::Wrong => Some(("password-wrong", danger, tr!("The password is not right – try again."))),
        };
        dialog
            .title(title.clone())
            .w(px(440.))
            .child(
                v_flex()
                    .gap_2()
                    .child(div().text_xs().text_color(muted).child(note.clone()))
                    .child(Input::new(&dialog_input))
                    .children(said.map(|(id, color, text)| div().debug_selector(move || id.into()).text_xs().text_color(color).child(text))),
            )
            .choices(&choices, window, cx)
            // Closed otherwise (Esc, a click beside it): cancelled.
            .on_close(move |_, window, cx| cancel(window, cx))
    });
    window.focus(&input.focus_handle(cx), cx);
}

/// Asks in turn for the passwords of the archives `keys` say are to be
/// asked for – before each, the passwords entered meanwhile are tried on
/// it (on a thread). `done` gets the archives to be read, each with its
/// password (none: it needs none); one whose dialog was cancelled is left
/// out.
pub fn resolve(keys: Vec<(PathBuf, Key)>, window: &mut Window, cx: &mut App, done: impl FnOnce(Vec<(PathBuf, Option<Password>)>, &mut Window, &mut App) + 'static) {
    next(keys.into(), Vec::new(), window, cx, Box::new(done));
}

type Resolved = Vec<(PathBuf, Option<Password>)>;
type Done = Box<dyn FnOnce(Resolved, &mut Window, &mut App)>;

fn next(mut rest: VecDeque<(PathBuf, Key)>, mut resolved: Resolved, window: &mut Window, cx: &mut App, done: Done) {
    let Some((archive, key)) = rest.pop_front() else { return done(resolved, window, cx) };
    match key {
        Key::Open => {
            resolved.push((archive, None));
            next(rest, resolved, window, cx, done);
        }
        Key::Known(password) => {
            resolved.push((archive, Some(password)));
            next(rest, resolved, window, cx, done);
        }
        Key::Ask(_) => {
            // A password entered for one before may open it.
            let found = cx.background_executor().spawn({
                let archive = archive.clone();
                async move { find_key(&archive) }
            });
            window
                .spawn(cx, async move |cx| {
                    let key = found.await;
                    cx.update(|window, cx| match key {
                        Key::Ask(lock) => {
                            let asked = archive.clone();
                            let answer: Answer = Box::new(move |password, window, cx| {
                                if let Some(password) = password {
                                    resolved.push((archive, Some(password)));
                                }
                                next(rest, resolved, window, cx, done);
                            });
                            ask(asked, lock, window, cx, answer);
                        }
                        key => {
                            rest.push_front((archive, key));
                            next(rest, resolved, window, cx, done);
                        }
                    })
                    .ok();
                })
                .detach();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Known;
    use platzwart_archive::Password;
    use std::path::Path;

    fn shown(passwords: Vec<Password>) -> Vec<String> {
        passwords.iter().map(|p| p.as_str().to_string()).collect()
    }

    /// The password that opened an archive is tried on it first; then the
    /// others, the last entered first. Entered again, a password goes
    /// first, once.
    #[test]
    fn the_password_of_the_archive_comes_first() {
        let mut known = Known::default();
        known.remember(Path::new("a.zip"), &Password::new("eins"));
        known.remember(Path::new("b.zip"), &Password::new("zwei"));
        known.remember(Path::new("c.zip"), &Password::new("drei"));
        assert_eq!(shown(known.candidates(Path::new("a.zip"))), ["eins", "drei", "zwei"]);
        assert_eq!(shown(known.candidates(Path::new("neu.7z"))), ["drei", "zwei", "eins"]);
        known.remember(Path::new("d.zip"), &Password::new("eins"));
        assert_eq!(shown(known.candidates(Path::new("neu.7z"))), ["eins", "drei", "zwei"]);
        assert_eq!(shown(known.candidates(Path::new("a.zip"))), ["eins", "drei", "zwei"], "still a.zip's");
    }

    /// At most `KEPT` passwords: the oldest goes.
    #[test]
    fn only_the_last_passwords_stay() {
        let mut known = Known::default();
        for n in 0..super::KEPT + 3 {
            known.remember(Path::new("a.zip"), &Password::new(format!("p{n}")));
        }
        let kept = shown(known.candidates(Path::new("x.zip")));
        assert_eq!(kept.len(), super::KEPT);
        assert_eq!(kept.first().map(String::as_str), Some(format!("p{}", super::KEPT + 2).as_str()));
        assert!(!kept.contains(&"p0".to_string()));
    }
}
