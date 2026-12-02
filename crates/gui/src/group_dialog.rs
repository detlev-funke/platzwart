//! "Search groups": the groups of one's own with what each holds – to look
//! at, edit, add and delete – and a short guide to chips and groups.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::chip_help::{self, ChipHelp};
use crate::search_chips::{self, OwnGroup};

struct Row {
    name: Entity<InputState>,
    members: Entity<InputState>,
    /// Suggestions while the members are typed.
    help: Entity<ChipHelp>,
}

pub struct GroupEditor {
    rows: Vec<Row>,
}

impl GroupEditor {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let rows = search_chips::own_groups()
            .into_iter()
            .map(|group| Self::row(&group.name, &search_chips::words(&group.members), window, cx))
            .collect();
        Self { rows }
    }

    fn row(name: &str, members: &str, window: &mut Window, cx: &mut Context<Self>) -> Row {
        let (name, members) = (name.to_string(), members.to_string());
        let name = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Name, e.g. C++")).default_value(name));
        let members = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("e.g. *.h *.cpp src/ @code")).default_value(members));
        // Typing shows at once which words are no chips.
        cx.observe(&members, |_, _, cx| cx.notify()).detach();
        let help = cx.new(|cx| ChipHelp::new(&members, chip_help::Field::Members, 420., window, cx));
        Row { name, members, help }
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = Self::row("", "", window, cx);
        window.focus(&row.name.focus_handle(cx), cx);
        self.rows.push(row);
        cx.notify();
    }

    fn remove(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.rows.len() {
            self.rows.remove(ix);
            cx.notify();
        }
    }

    /// The groups as entered; rows without a name or without chips are left out.
    fn groups(&self, cx: &App) -> Vec<OwnGroup> {
        self.rows
            .iter()
            .filter_map(|row| {
                let name = row.name.read(cx).value().trim().replace(['\t', '\n', '\r'], " ");
                let (members, _) = search_chips::parse_members(row.members.read(cx).value().as_ref());
                (!name.is_empty() && !members.is_empty()).then_some(OwnGroup { name, members })
            })
            .collect()
    }
}

impl Render for GroupEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, danger) = (theme.muted_foreground, theme.danger);
        let rows: Vec<AnyElement> = self
            .rows
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                let (_, wrong) = search_chips::parse_members(row.members.read(cx).value().as_ref());
                v_flex()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().w(px(170.)).flex_shrink_0().child(Input::new(&row.name).small()))
                            .child(chip_help::keys(
                                div().flex_1().min_w(px(0.)).relative().child(Input::new(&row.members).small()).child(row.help.clone()),
                                &row.help,
                            ))
                            .child(
                                Button::new(("group-remove", ix))
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(IconName::Trash))
                                    .tooltip(tr!("Delete group"))
                                    .on_click(cx.listener(move |this, _, _, cx| this.remove(ix, cx))),
                            ),
                    )
                    .when(!wrong.is_empty(), |this| {
                        this.child(
                            div()
                                .pl(px(178.))
                                .text_xs()
                                .text_color(danger)
                                .child(tr!("Not a chip, left out: {words}", words = wrong.join(" "))),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        let empty = self.rows.is_empty();
        v_flex()
            .gap_3()
            .text_sm()
            .child(
                v_flex()
                    .gap_1()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!(
                        "Chips narrow a search to file types and folders: type *.pdf for an ending, Projects/ for everything inside folders of that name, @code for a group of types – a space or Enter turns the word into a chip."
                    ))
                    .child(tr!(
                        "A group of your own bundles chips under one name; its code is the name without spaces (“My C++” is @MyC++). Add it here, or switch on chips in the search field and choose “Save as group …” behind the info button there. To use it, type its code into the search field or the exclusions."
                    ))
                    .child(tr!(
                        "While you type, a list below the field suggests groups and extensions, each with what it holds; ↓ in an empty field lists all of them."
                    )),
            )
            .child(
                h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(muted)
                    .child(div().w(px(170.)).flex_shrink_0().child(tr!("Name")))
                    .child(div().flex_1().child(tr!("Chips, separated by spaces"))),
            )
            .children(rows)
            .when(empty, |this| this.child(div().text_xs().text_color(muted).child(tr!("No groups of your own yet."))))
            .child(
                h_flex().child(
                    Button::new("group-add")
                        .small()
                        .icon(Icon::new(IconName::Plus))
                        .label(tr!("New group"))
                        .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
                ),
            )
    }
}

/// What runs after "Save".
pub type OnSaved = Rc<dyn Fn(&mut Window, &mut App)>;

/// Opens the dialog; after "Save" the groups are replaced and `saved` runs.
pub fn open(window: &mut Window, cx: &mut App, saved: OnSaved) {
    let editor = cx.new(|cx| GroupEditor::new(window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        let (editor_ok, saved) = (editor.clone(), saved.clone());
        dialog.title(tr!("Search groups")).w(px(680.)).child(editor.clone()).footer(
            h_flex()
                .w_full()
                .gap_2()
                .justify_end()
                .child(Button::new("groups-cancel").label(tr!("Cancel")).on_click(|_, window, cx| window.close_dialog(cx)))
                .child(Button::new("groups-save").primary().label(tr!("Save")).on_click(move |_, window, cx| {
                    let groups = editor_ok.read(cx).groups(cx);
                    search_chips::replace_groups(groups);
                    window.close_dialog(cx);
                    saved(window, cx);
                })),
        )
    });
}

#[cfg(test)]
mod tests {
    use super::GroupEditor;
    use crate::search_chips::ChipKind;
    use gpui_kit::TestAppContext;

    /// Drawn in a window that is never shown; a new row with a name and
    /// chips becomes a group, words that are no chips are left out.
    #[gpui_kit::test]
    fn new_rows_become_groups(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (editor, cx) = cx.add_window_view(GroupEditor::new);
        editor.update_in(cx, |editor, window, cx| {
            editor.add(window, cx);
            let row = editor.rows.last().unwrap();
            let (name, members) = (row.name.clone(), row.members.clone());
            name.update(cx, |input, cx| input.set_value("Web", window, cx));
            members.update(cx, |input, cx| input.set_value("*.html css/ irgendwas", window, cx));
        });
        cx.run_until_parked();
        let groups = editor.read_with(cx, |editor, cx| editor.groups(cx));
        let web = groups.iter().find(|g| g.name == "Web").expect("saved");
        assert_eq!(web.members, [ChipKind::Extension("html".into()), ChipKind::Folder("css".into())]);
    }
}
