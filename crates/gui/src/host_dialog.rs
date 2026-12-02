//! "Remote hosts": set up the computers reached over SSH – name, address,
//! login, key, start folder, SFTP or SCP – and take over those of
//! `~/.ssh/config`. Passwords are not stored: they are asked for when needed.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_remote::{Profile, Protocol};

use crate::hosts;

struct Form {
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    key: Entity<InputState>,
    start: Entity<InputState>,
}

pub struct HostEditor {
    profiles: Vec<Profile>,
    selected: Option<usize>,
    form: Form,
    protocol: Protocol,
    message: Option<String>,
}

impl HostEditor {
    fn new(select: Option<&str>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let form = Form {
            name: input(tr!("Name, e.g. NAS"), window, cx),
            host: input(tr!("Address, e.g. nas.local or 192.168.1.10"), window, cx),
            port: input("22", window, cx),
            user: input(tr!("User name"), window, cx),
            key: input(tr!("Key file (empty: SSH agent, then ~/.ssh/id_*)"), window, cx),
            start: input(tr!("Start folder (empty: home folder)"), window, cx),
        };
        let profiles = hosts::all();
        let selected = select.and_then(|name| profiles.iter().position(|p| p.name == name)).or((!profiles.is_empty()).then_some(0));
        let mut editor = Self { profiles, selected: None, form, protocol: Protocol::Sftp, message: None };
        editor.select(selected, window, cx);
        editor
    }

    /// Keeps what the form holds in the profile shown.
    fn store(&mut self, cx: &App) {
        let Some(profile) = self.selected.and_then(|ix| self.profiles.get_mut(ix)) else { return };
        let value = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        profile.name = value(&self.form.name);
        profile.host = value(&self.form.host);
        profile.port = value(&self.form.port).parse().unwrap_or(22);
        profile.user = value(&self.form.user);
        profile.key_file = Some(value(&self.form.key)).filter(|k| !k.is_empty()).map(Into::into);
        profile.start_dir = Some(value(&self.form.start)).filter(|s| !s.is_empty());
        profile.protocol = self.protocol;
    }

    fn select(&mut self, ix: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.store(cx);
        self.selected = ix;
        let profile = ix.and_then(|ix| self.profiles.get(ix)).cloned().unwrap_or_else(|| Profile::new("", "", ""));
        let set = |input: &Entity<InputState>, value: String, window: &mut Window, cx: &mut Context<Self>| {
            input.update(cx, |i, cx| i.set_value(value, window, cx));
        };
        set(&self.form.name, profile.name.clone(), window, cx);
        set(&self.form.host, profile.host.clone(), window, cx);
        set(&self.form.port, profile.port.to_string(), window, cx);
        set(&self.form.user, profile.user.clone(), window, cx);
        set(&self.form.key, profile.key_file.map(|k| k.display().to_string()).unwrap_or_default(), window, cx);
        set(&self.form.start, profile.start_dir.unwrap_or_default(), window, cx);
        self.protocol = profile.protocol;
        cx.notify();
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.store(cx);
        let name = (1..).map(|n| if n == 1 { tr!("New host").to_string() } else { format!("{} {n}", tr!("New host")) }).find(|n| !self.profiles.iter().any(|p| &p.name == n)).unwrap_or_default();
        self.profiles.push(Profile::new(&name, "", ""));
        self.selected = None;
        self.select(Some(self.profiles.len() - 1), window, cx);
        window.focus(&self.form.host.focus_handle(cx), cx);
    }

    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.selected else { return };
        self.profiles.remove(ix);
        self.selected = None;
        let next = (!self.profiles.is_empty()).then(|| ix.min(self.profiles.len() - 1));
        self.select(next, window, cx);
    }

    /// Takes over the hosts of `~/.ssh/config` that are not here yet.
    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.store(cx);
        let found = hosts::from_ssh_config();
        let new: Vec<Profile> = found.into_iter().filter(|f| !self.profiles.iter().any(|p| p.name == f.name)).collect();
        self.message = Some(if new.is_empty() {
            tr!("No further hosts in ~/.ssh/config.").to_string()
        } else {
            trn!(new.len(), "{n} host taken over from ~/.ssh/config.", "{n} hosts taken over from ~/.ssh/config.")
        });
        let first_new = self.profiles.len();
        let added = !new.is_empty();
        self.profiles.extend(new);
        if added {
            self.selected = None;
            self.select(Some(first_new), window, cx);
        }
        cx.notify();
    }

    /// The profiles as entered; problems are reported, not saved.
    fn finish(&mut self, cx: &mut Context<Self>) -> Result<Vec<Profile>, String> {
        self.store(cx);
        for profile in &self.profiles {
            if profile.name.is_empty() || profile.host.is_empty() {
                return Err(tr!("Every host needs a name and an address.").into());
            }
        }
        Ok(self.profiles.clone())
    }
}

impl Render for HostEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let label = |text: &'static str| div().text_xs().text_color(muted).child(text);
        let list: Vec<AnyElement> = self
            .profiles
            .iter()
            .enumerate()
            .map(|(ix, profile)| {
                let selected = self.selected == Some(ix);
                h_flex()
                    .id(("host", ix))
                    .px_2()
                    .py_1()
                    .gap_2()
                    .rounded_md()
                    .cursor_pointer()
                    .when(selected, |this| this.bg(theme.list_active))
                    .when(!selected, |this| this.hover(|s| s.bg(theme.list_hover)))
                    .child(Icon::new(IconName::Server).small().text_color(muted))
                    .child(
                        v_flex()
                            .min_w(px(0.))
                            .child(div().text_sm().overflow_hidden().text_ellipsis().whitespace_nowrap().child(profile.name.clone()))
                            .child(div().text_xs().text_color(muted).overflow_hidden().text_ellipsis().whitespace_nowrap().child(profile.address())),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| this.select(Some(ix), window, cx)))
                    .into_any_element()
            })
            .collect();
        let has_selection = self.selected.is_some();
        let protocol = |id: &'static str, protocol: Protocol, cx: &mut Context<Self>| {
            Button::new(id)
                .small()
                .label(protocol.name())
                .selected(self.protocol == protocol)
                .disabled(!has_selection)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.protocol = protocol;
                    cx.notify();
                }))
        };
        v_flex()
            .gap_3()
            .text_sm()
            .child(div().text_xs().text_color(muted).child(tr!(
                "A remote host is a computer reached over SSH. Platzwart logs in with your SSH agent or key (~/.ssh), else it asks for the password – passwords are not stored. The hosts appear in the folder tree under “Remote hosts”."
            )))
            .child(
                h_flex()
                    .items_start()
                    .gap_3()
                    .child(
                        v_flex()
                            .w(px(210.))
                            .flex_shrink_0()
                            .gap_1()
                            .child(v_flex().id("host-list").h(px(260.)).overflow_y_scroll().children(list))
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(Button::new("host-add").small().icon(Icon::new(IconName::Plus)).tooltip(tr!("New host")).on_click(cx.listener(|this, _, window, cx| this.add(window, cx))))
                                    .child(
                                        Button::new("host-remove")
                                            .small()
                                            .icon(Icon::new(IconName::Trash))
                                            .tooltip(tr!("Delete host"))
                                            .disabled(!has_selection)
                                            .on_click(cx.listener(|this, _, window, cx| this.remove(window, cx))),
                                    )
                                    .child(
                                        Button::new("host-import")
                                            .small()
                                            .label(tr!("From ~/.ssh/config"))
                                            .on_click(cx.listener(|this, _, window, cx| this.import(window, cx))),
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(0.))
                            .gap_1()
                            .child(label(tr!("Name")))
                            .child(Input::new(&self.form.name).small().disabled(!has_selection))
                            .child(label(tr!("Address and port")))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(div().flex_1().child(Input::new(&self.form.host).small().disabled(!has_selection)))
                                    .child(div().w(px(70.)).child(Input::new(&self.form.port).small().disabled(!has_selection))),
                            )
                            .child(label(tr!("User name")))
                            .child(Input::new(&self.form.user).small().disabled(!has_selection))
                            .child(label(tr!("Key file")))
                            .child(Input::new(&self.form.key).small().disabled(!has_selection))
                            .child(label(tr!("Start folder")))
                            .child(Input::new(&self.form.start).small().disabled(!has_selection))
                            .child(label(tr!("Transfer")))
                            .child(h_flex().gap_1().child(protocol("proto-sftp", Protocol::Sftp, cx)).child(protocol("proto-scp", Protocol::Scp, cx)))
                            .child(div().text_xs().text_color(muted).child(tr!("SFTP fits almost every host; SCP is for hosts without SFTP (it lists and searches with shell commands)."))),
                    ),
            )
            .children(self.message.clone().map(|m| div().text_xs().text_color(theme.primary).child(m)))
    }
}

/// What runs after "Save".
pub type OnSaved = Rc<dyn Fn(&mut Window, &mut App)>;

/// Opens "Remote hosts" (showing `select`, if given; with `new`, a new
/// host to fill in).
pub fn open(select: Option<&str>, new: bool, window: &mut Window, cx: &mut App, saved: OnSaved) {
    let editor = cx.new(|cx| HostEditor::new(select, window, cx));
    if new {
        editor.update(cx, |e, cx| e.add(window, cx));
    }
    window.open_dialog(cx, move |dialog, _, _| {
        let (editor_ok, saved) = (editor.clone(), saved.clone());
        dialog.title(tr!("Remote hosts")).w(px(720.)).child(editor.clone()).footer(
            h_flex()
                .w_full()
                .gap_2()
                .justify_end()
                .child(Button::new("hosts-cancel").label(tr!("Cancel")).on_click(|_, window, cx| window.close_dialog(cx)))
                .child(Button::new("hosts-save").primary().label(tr!("Save")).on_click(move |_, window, cx| {
                    match editor_ok.update(cx, |e, cx| e.finish(cx)) {
                        Ok(profiles) => {
                            hosts::set(profiles);
                            window.close_dialog(cx);
                            saved(window, cx);
                        }
                        Err(message) => editor_ok.update(cx, |e, cx| {
                            e.message = Some(message);
                            cx.notify();
                        }),
                    }
                })),
        )
    });
}

#[cfg(test)]
mod tests {
    use super::HostEditor;
    use gpui_kit::TestAppContext;

    /// A new host, filled in, comes out as a profile; one without address
    /// is refused (drawn in a window that is never shown).
    #[gpui_kit::test]
    fn hosts_are_edited(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (editor, cx) = cx.add_window_view(|window, cx| HostEditor::new(None, window, cx));
        editor.update_in(cx, |e, window, cx| {
            e.add(window, cx);
            e.form.host.update(cx, |i, cx| i.set_value("nas.local", window, cx));
            e.form.user.update(cx, |i, cx| i.set_value("admin", window, cx));
            e.form.port.update(cx, |i, cx| i.set_value("2222", window, cx));
        });
        let profiles = editor.update(cx, |e, cx| e.finish(cx)).unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].address(), "admin@nas.local:2222");
        editor.update_in(cx, |e, window, cx| {
            e.add(window, cx);
        });
        assert!(editor.update(cx, |e, cx| e.finish(cx)).is_err());
    }
}
