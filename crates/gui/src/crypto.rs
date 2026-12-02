//! Encryption with GnuPG in the app: the key manager ("GnuPG keys" – create,
//! import, export, delete) and the password prompt for decrypting. The work
//! itself is in `platzwart_archive::gpg`.

use std::rc::Rc;
use std::sync::LazyLock;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_archive::gpg::{Gpg, Key};

/// The installed GnuPG, looked for once.
pub fn gpg() -> Option<&'static Gpg> {
    static GPG: LazyLock<Option<Gpg>> = LazyLock::new(Gpg::find);
    GPG.as_ref()
}

/// What runs when the keys changed.
pub type OnChanged = Rc<dyn Fn(&mut App)>;

/// What runs with the password typed.
pub type OnPassword = Rc<dyn Fn(String, &mut Window, &mut App)>;

// ----------------------------------------------------------------------------
// The key manager

pub struct KeyManager {
    keys: Vec<Key>,
    loading: bool,
    /// A gpg call is running (creating a key takes a moment).
    busy: Option<&'static str>,
    message: Option<(bool, String)>,
    /// The key asked about: a second click on "Delete" deletes it.
    confirm_delete: Option<String>,
    /// The form for a new key, when open.
    new_key: Option<NewKey>,
    on_changed: OnChanged,
    _task: Option<Task<()>>,
}

struct NewKey {
    name: Entity<InputState>,
    email: Entity<InputState>,
    password: Entity<InputState>,
    repeat: Entity<InputState>,
}

impl KeyManager {
    fn new(on_changed: OnChanged, cx: &mut Context<Self>) -> Self {
        let mut manager =
            Self { keys: Vec::new(), loading: true, busy: None, message: None, confirm_delete: None, new_key: None, on_changed, _task: None };
        manager.reload(cx);
        manager
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(gpg) = gpg() else { return };
        self.loading = true;
        let read = cx.background_executor().spawn(async move { gpg.keys() });
        self._task = Some(cx.spawn(async move |this, cx| {
            let keys = read.await;
            this.update(cx, |this, cx| {
                this.loading = false;
                match keys {
                    Ok(keys) => this.keys = keys,
                    Err(err) => this.message = Some((false, err.to_string())),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Runs `work` with gpg in the background; then reports and reloads.
    fn run(
        &mut self,
        doing: &'static str,
        done: String,
        work: impl FnOnce(&Gpg) -> std::io::Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(gpg) = gpg() else { return };
        self.busy = Some(doing);
        self.message = None;
        let job = cx.background_executor().spawn(async move { work(gpg) });
        self._task = Some(cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |this, cx| {
                this.busy = None;
                this.message = Some(match result {
                    Ok(()) => (true, done),
                    Err(err) => (false, err.to_string()),
                });
                (this.on_changed)(cx);
                this.reload(cx);
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn open_new_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = |placeholder: &'static str, masked: bool, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).masked(masked))
        };
        let form = NewKey {
            name: input(tr!("Name"), false, window, cx),
            email: input(tr!("E-mail address"), false, window, cx),
            password: input(tr!("Password for the key"), true, window, cx),
            repeat: input(tr!("Repeat the password"), true, window, cx),
        };
        window.focus(&form.name.focus_handle(cx), cx);
        self.new_key = Some(form);
        cx.notify();
    }

    fn create_key(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.new_key else { return };
        let value = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        let (name, email) = (value(&form.name), value(&form.email));
        let (password, repeat) = (form.password.read(cx).value().to_string(), form.repeat.read(cx).value().to_string());
        let problem = if name.is_empty() {
            Some(tr!("The key needs a name."))
        } else if password.chars().count() < 8 {
            Some(tr!("The password needs at least 8 characters."))
        } else if password != repeat {
            Some(tr!("The passwords differ."))
        } else {
            None
        };
        if let Some(problem) = problem {
            self.message = Some((false, problem.to_string()));
            return cx.notify();
        }
        self.new_key = None;
        let done = tr!("Key for {name} created.", name = name);
        self.run(tr!("Creating the key …"), done, move |gpg| gpg.generate(&name, &email, &password), cx);
    }

    fn import(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("Import").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(file) = paths.into_iter().next() else { return };
            this.update(cx, |this, cx| {
                let done = tr!("Imported: {name}", name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                this.run(tr!("Importing …"), done, move |gpg| gpg.import(&file), cx);
            })
            .ok();
        })
        .detach();
    }

    fn export(&mut self, key: &Key, cx: &mut Context<Self>) {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(std::path::PathBuf::from).unwrap_or_default();
        let documents = home.join("Documents");
        let dir = if documents.is_dir() { documents } else { home };
        let name = format!("{}.asc", key.name().split('<').next().unwrap_or("key").trim().replace([' ', '/', '\\', ':'], "_"));
        let target = cx.prompt_for_new_path(&dir, Some(&name));
        let fingerprint = key.fingerprint.clone();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(file))) = target.await else { return };
            this.update(cx, |this, cx| {
                let done = tr!("Public key saved: {path}", path = file.display());
                this.run(tr!("Exporting …"), done, move |gpg| gpg.export(&fingerprint, &file), cx);
            })
            .ok();
        })
        .detach();
    }

    fn delete(&mut self, key: &Key, cx: &mut Context<Self>) {
        if self.confirm_delete.as_deref() != Some(&key.fingerprint) {
            self.confirm_delete = Some(key.fingerprint.clone());
            return cx.notify();
        }
        self.confirm_delete = None;
        let (fingerprint, name) = (key.fingerprint.clone(), key.name().to_string());
        self.run(tr!("Deleting …"), tr!("Key deleted: {name}", name = name), move |gpg| gpg.delete(&fingerprint), cx);
    }
}

impl Render for KeyManager {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let Some(gpg) = gpg() else {
            return v_flex().gap_2().text_sm().child(tr!("GnuPG is not installed. Install Gpg4win (gpg4win.org) – or GnuPG from Homebrew on a Mac – to encrypt with keys.")).into_any_element();
        };
        let busy = self.busy.is_some();
        let rows: Vec<AnyElement> = self
            .keys
            .iter()
            .enumerate()
            .map(|(ix, key)| {
                let created = chrono::DateTime::from_timestamp(key.created, 0).map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default();
                let details = format!("{} · {} {created}", key.short_id(), tr!("created"));
                let asking = self.confirm_delete.as_deref() == Some(key.fingerprint.as_str());
                let (export_key, delete_key) = (key.clone(), key.clone());
                h_flex()
                    .gap_2()
                    .py_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(Icon::new(if key.secret { IconName::KeyRound } else { IconName::Key }).small().text_color(muted))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(0.))
                            .child(div().text_sm().overflow_hidden().text_ellipsis().whitespace_nowrap().child(key.name().to_string()))
                            .child(div().text_xs().text_color(muted).child(details))
                            .child(div().text_xs().text_color(muted).child(match (key.secret, key.can_encrypt) {
                                (true, _) => tr!("Your key: files encrypted for it open here"),
                                (false, true) => tr!("Someone else's key: you can encrypt for them"),
                                (false, false) => tr!("Cannot encrypt (expired or revoked)"),
                            })),
                    )
                    .child(
                        Button::new(("key-export", ix))
                            .xsmall()
                            .label(tr!("Export …"))
                            .tooltip(tr!("Save the public key to give it to others"))
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| this.export(&export_key, cx))),
                    )
                    .child(
                        Button::new(("key-delete", ix))
                            .xsmall()
                            .when(asking, |b| b.danger())
                            .label(if asking { tr!("Really delete?") } else { tr!("Delete") })
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| this.delete(&delete_key, cx))),
                    )
                    .into_any_element()
            })
            .collect();
        let new_key = self.new_key.as_ref().map(|form| {
            v_flex()
                .gap_1()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .child(div().text_xs().text_color(muted).child(tr!("A new key pair: the public key you give away, the secret one stays here, protected by the password.")))
                .child(h_flex().gap_2().child(div().flex_1().child(Input::new(&form.name).small())).child(div().flex_1().child(Input::new(&form.email).small())))
                .child(h_flex().gap_2().child(div().flex_1().child(Input::new(&form.password).small())).child(div().flex_1().child(Input::new(&form.repeat).small())))
                .child(
                    h_flex()
                        .gap_2()
                        .justify_end()
                        .child(Button::new("key-new-cancel").small().label(tr!("Cancel")).on_click(cx.listener(|this, _, _, cx| {
                            this.new_key = None;
                            cx.notify();
                        })))
                        .child(Button::new("key-new-create").small().primary().label(tr!("Create key")).on_click(cx.listener(|this, _, _, cx| this.create_key(cx)))),
                )
        });
        v_flex()
            .gap_2()
            .text_sm()
            .child(div().text_xs().text_color(muted).child(tr!("GnuPG: {program}", program = gpg.program().display())))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("key-new")
                            .small()
                            .icon(Icon::new(IconName::Plus))
                            .label(tr!("New key …"))
                            .disabled(busy || self.new_key.is_some())
                            .on_click(cx.listener(|this, _, window, cx| this.open_new_key(window, cx))),
                    )
                    .child(
                        Button::new("key-import")
                            .small()
                            .icon(Icon::new(IconName::FolderInput))
                            .label(tr!("Import …"))
                            .tooltip(tr!("A key file from someone else (.asc, .gpg, .pgp)"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.import(cx))),
                    ),
            )
            .children(new_key)
            .when(self.loading && self.keys.is_empty(), |this| this.child(div().text_xs().text_color(muted).child(tr!("Loading …"))))
            .when(!self.loading && self.keys.is_empty(), |this| {
                this.child(div().text_xs().text_color(muted).child(tr!("No keys yet: create one, or import the key of whoever the archive is for.")))
            })
            .child(v_flex().max_h(px(320.)).overflow_y_scrollbar().children(rows))
            .children(self.busy.map(|doing| div().text_xs().text_color(theme.primary).child(doing)))
            .children(self.message.clone().map(|(ok, text)| div().text_xs().text_color(if ok { theme.success } else { theme.danger }).child(text)))
            .into_any_element()
    }
}

/// Opens "GnuPG keys"; `on_changed` runs after every change.
pub fn open_key_manager(window: &mut Window, cx: &mut App, on_changed: OnChanged) {
    let manager = cx.new(|cx| KeyManager::new(on_changed, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(tr!("GnuPG keys"))
            .w(px(620.))
            .child(manager.clone())
            .footer(h_flex().w_full().justify_end().child(Button::new("keys-close").label(tr!("Close")).on_click(|_, window, cx| window.close_dialog(cx))))
    });
}

/// Asks for a password; `on_ok` gets it (Enter or "OK").
pub fn ask_password(title: String, note: String, window: &mut Window, cx: &mut App, on_ok: OnPassword) {
    let input = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr!("Password")));
    let confirm = {
        let input = input.clone();
        Rc::new(move |window: &mut Window, cx: &mut App| {
            let password = input.read(cx).value().to_string();
            if password.is_empty() {
                return;
            }
            window.close_dialog(cx);
            on_ok(password, window, cx);
        })
    };
    let enter = confirm.clone();
    window
        .subscribe(&input, cx, move |_, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                enter(window, cx);
            }
        })
        .detach();
    let dialog_input = input.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let ok = confirm.clone();
        dialog
            .title(title.clone())
            .w(px(420.))
            .child(
                v_flex()
                    .gap_2()
                    .child(div().text_xs().text_color(cx.theme().muted_foreground).child(note.clone()))
                    .child(Input::new(&dialog_input)),
            )
            .footer(
                h_flex()
                    .w_full()
                    .gap_2()
                    .justify_end()
                    .child(Button::new("password-cancel").label(tr!("Cancel")).on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("password-ok").primary().label(tr!("OK")).on_click(move |_, window, cx| ok(window, cx))),
            )
    });
    window.focus(&input.focus_handle(cx), cx);
}

/// Where a decrypted file goes: next to it without `.gpg`/`.pgp`, with a
/// number added where that name is taken.
pub fn decrypted_path(encrypted: &std::path::Path) -> std::path::PathBuf {
    let plain = encrypted.with_extension("");
    if !plain.exists() {
        return plain;
    }
    let stem = plain.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = plain.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..)
        .map(|n| plain.with_file_name(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .unwrap_or(plain)
}

#[cfg(test)]
mod tests {
    use super::decrypted_path;

    #[test]
    fn decrypted_names() {
        let dir = tempfile_dir();
        let sealed = dir.join("bericht.zip.gpg");
        assert_eq!(decrypted_path(&sealed), dir.join("bericht.zip"));
        std::fs::write(dir.join("bericht.zip"), "").unwrap();
        assert_eq!(decrypted_path(&sealed), dir.join("bericht (2).zip"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn tempfile_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("platzwart-crypto-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
