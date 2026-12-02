//! Chips in the search field: they narrow the search to file types and
//! folders, independent of the text searched for (names or contents).
//!
//! Only clear forms become chips when a word is finished (space, comma,
//! Enter); everything else stays search text:
//! - `*.pdf` or `.pdf` – an extension (`*` and `?` allowed: `*.c*`),
//! - `Projekte/` (or `Projekte\`) – everything somewhere inside folders of
//!   that name,
//! - `@code` – a group of types by its short code (`@doc`, `@img`, …), or
//!   a group of one's own by its name (spaces left out), saved from chips
//!   ("Save as group …"). The info button lists them all.
//!
//! The same words in the search terms of the expanded search (one term per
//! line) become chips too, in the search field above them.
//!
//! Extensions and groups widen each other (any of them), folders too; the
//! two kinds narrow each other. A chip clicked is switched off (and on
//! again), × removes it.

use std::sync::{LazyLock, Mutex};

use gpui_kit::component::input::TextareaState;
use gpui_kit::{App, Entity, Window};
use platzwart_core::browse;
use platzwart_core::search::{type_group, type_group_code};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChipKind {
    Extension(String),
    Folder(String),
    Group(&'static str),
    /// A group of one's own, by name (see [`own_groups`]).
    Own(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chip {
    pub kind: ChipKind,
    pub on: bool,
}

impl ChipKind {
    /// The chip a finished word stands for, or `None` for search text.
    pub fn parse(word: &str) -> Option<Self> {
        let word = word.trim();
        if let Some(group) = word.strip_prefix('@') {
            // Its own groups first: a name the user gave wins.
            let code = own_code(group).to_lowercase();
            let own = own_groups().into_iter().find(|g| own_code(&g.name).to_lowercase() == code).map(|g| ChipKind::Own(g.name));
            return own.or_else(|| type_group_code(group).map(ChipKind::Group));
        }
        if let Some(folder) = word.strip_suffix(['/', '\\']) {
            return (!folder.is_empty() && !folder.contains(['/', '\\'])).then(|| ChipKind::Folder(folder.to_string()));
        }
        let extension = word.strip_prefix("*.").or_else(|| word.strip_prefix('.'))?;
        let valid = !extension.is_empty()
            && !extension.contains(['/', '\\', ' '])
            && !extension.starts_with('.')
            && !extension.ends_with('.');
        valid.then(|| ChipKind::Extension(extension.to_lowercase()))
    }

    /// As shown on the chip: groups by their code.
    pub fn label(&self) -> String {
        match self {
            ChipKind::Extension(ext) => format!("*.{ext}"),
            ChipKind::Folder(name) => format!("{name}/"),
            ChipKind::Group(key) => format!("@{key}"),
            ChipKind::Own(name) => format!("@{}", own_code(name)),
        }
    }

    /// A group's name in words (the others: their label).
    pub fn name(&self) -> String {
        match self {
            ChipKind::Group(key) => group_label(key).to_string(),
            ChipKind::Own(name) => name.clone(),
            other => other.label(),
        }
    }

    /// As written in a saved group: like the label, groups with `@`.
    fn word(&self) -> String {
        match self {
            ChipKind::Group(key) => format!("@{key}"),
            ChipKind::Own(name) => format!("@{name}"),
            other => other.label(),
        }
    }

    /// What the chip stands for, for its tooltip.
    pub fn explain(&self) -> String {
        match self {
            ChipKind::Extension(ext) => tr!("Files ending in .{ext}", ext = ext),
            ChipKind::Folder(name) => tr!("Everything inside folders named “{name}”", name = name),
            ChipKind::Group(_) | ChipKind::Own(_) => format!("{}: {}", self.name(), self.holds()),
        }
    }

    /// What a group holds (`*.rs, *.c, …`); others: nothing.
    pub fn holds(&self) -> String {
        match self {
            ChipKind::Group(key) => {
                let extensions: Vec<String> = type_group(key).unwrap_or_default().iter().map(|e| format!("*.{e}")).collect();
                extensions.join(", ")
            }
            ChipKind::Own(name) => {
                let members = own_group(name).map(|g| g.members).unwrap_or_default();
                members.iter().map(ChipKind::label).collect::<Vec<_>>().join(", ")
            }
            _ => String::new(),
        }
    }
}

/// A group of one's own as typed: its name without spaces (`Mein C++` is
/// `@MeinC++`).
pub fn own_code(name: &str) -> String {
    name.split_whitespace().collect()
}

/// The name of a built-in type group, in the UI language.
pub fn group_label(key: &str) -> &'static str {
    match key {
        "code" => tr!("Source code"),
        "doc" => tr!("Documents"),
        "sheet" => tr!("Spreadsheets"),
        "img" => tr!("Images"),
        "video" => tr!("Videos"),
        "audio" => tr!("Music"),
        "zip" => tr!("Archives"),
        "exe" => tr!("Programs"),
        _ => "",
    }
}

/// Takes the chips out of `text`: returns them and the text without them.
/// With `all` every word counts (Enter); otherwise only finished words – all
/// but the last, unless the text ends with a space or a comma.
pub fn take_chips(text: &str, all: bool) -> (Vec<ChipKind>, String) {
    let finished_last = all || text.ends_with([' ', ',']);
    let words: Vec<&str> = text.split([' ', ',']).filter(|w| !w.is_empty()).collect();
    let mut chips = Vec::new();
    let mut rest: Vec<&str> = Vec::new();
    for (ix, word) in words.iter().enumerate() {
        let finished = finished_last || ix + 1 < words.len();
        match ChipKind::parse(word).filter(|_| finished) {
            Some(chip) => chips.push(chip),
            None => rest.push(word),
        }
    }
    if chips.is_empty() {
        return (chips, text.to_string());
    }
    let mut rest = rest.join(" ");
    // Typing goes on after the space that finished the chip.
    if !all && text.ends_with([' ', ',']) && !rest.is_empty() {
        rest.push(' ');
    }
    (chips, rest)
}

/// Takes the chips out of search terms written one per line: every word
/// that is a chip, except the one the cursor is in or right behind – it is
/// still being typed. Other words stay as written; a line left without
/// words goes, unless the cursor is on it. Returns the chips, the text
/// without them and the cursor's place in that text (byte offsets).
pub fn take_chips_from_lines(text: &str, cursor: usize) -> (Vec<ChipKind>, String, usize) {
    let separator = |c: char| matches!(c, ' ' | ',' | '\t' | '\r');
    let mut chips: Vec<ChipKind> = Vec::new();
    // The lines kept, and the cursor among them as (line, offset).
    let mut lines: Vec<String> = Vec::new();
    let mut at: Option<(usize, usize)> = None;
    let mut start = 0;
    for line in text.split('\n') {
        let end = start + line.len();
        let here = (start..=end).contains(&cursor).then(|| cursor - start);
        start = end + 1;
        // The words, each with the separators after it: (start, end, next).
        let lead = line.len() - line.trim_start_matches(separator).len();
        let mut words = Vec::new();
        let mut ix = lead;
        while ix < line.len() {
            let word_end = line[ix..].find(separator).map_or(line.len(), |p| ix + p);
            let next = line[word_end..].find(|c| !separator(c)).map_or(line.len(), |p| word_end + p);
            words.push((ix, word_end, next));
            ix = next;
        }
        let typing = |s: usize, e: usize| here.is_some_and(|c| (s..=e).contains(&c));
        let taken: Vec<Option<ChipKind>> =
            words.iter().map(|&(s, e, _)| if typing(s, e) { None } else { ChipKind::parse(&line[s..e]) }).collect();
        if taken.iter().all(Option::is_none) {
            if let Some(c) = here {
                at = Some((lines.len(), c));
            }
            lines.push(line.to_string());
            continue;
        }
        let mut rebuilt = line[..lead].to_string();
        let mut offset = here.filter(|&c| c <= lead);
        let mut has_words = false;
        for (&(s, _, next), chip) in words.iter().zip(taken) {
            let cursor_in = here.filter(|&c| offset.is_none() && (s..=next).contains(&c));
            match chip {
                Some(chip) => {
                    if !chips.contains(&chip) {
                        chips.push(chip);
                    }
                    if cursor_in.is_some() {
                        offset = Some(rebuilt.len());
                    }
                }
                None => {
                    if let Some(c) = cursor_in {
                        offset = Some(rebuilt.len() + c - s);
                    }
                    rebuilt.push_str(&line[s..next]);
                    has_words = true;
                }
            }
        }
        match offset {
            Some(c) => {
                at = Some((lines.len(), c));
                lines.push(rebuilt);
            }
            None if has_words => lines.push(rebuilt.trim_end_matches(separator).to_string()),
            None => {} // Nothing but chips: the line goes.
        }
    }
    if chips.is_empty() {
        return (chips, text.to_string(), cursor);
    }
    let text = lines.join("\n");
    let cursor = at.map_or(text.len(), |(line, offset)| lines[..line].iter().map(|l| l.len() + 1).sum::<usize>() + offset);
    (chips, text, cursor)
}

/// Takes the chips out of a field of search terms (see
/// [`take_chips_from_lines`]) in place – its undo history kept, the cursor
/// where it was in the text – and returns them.
pub fn take_from_terms(terms: &Entity<TextareaState>, window: &mut Window, cx: &mut App) -> Vec<ChipKind> {
    let (text, cursor) = {
        let terms = terms.read(cx);
        (terms.value().to_string(), terms.cursor())
    };
    let (chips, rest, cursor) = take_chips_from_lines(&text, cursor);
    if !chips.is_empty() {
        terms.update(cx, |terms, cx| {
            terms.replace_all(rest, window, cx);
            terms.set_selected_range(cursor..cursor, cx);
        });
    }
    chips
}

/// The extensions and folders the switched-on chips stand for.
pub fn filters(chips: &[Chip]) -> (Vec<String>, Vec<String>) {
    let (mut extensions, mut folders) = (Vec::new(), Vec::new());
    let on: Vec<ChipKind> = chips.iter().filter(|c| c.on).map(|c| c.kind.clone()).collect();
    for kind in expand(&on) {
        match kind {
            ChipKind::Extension(ext) => extensions.push(ext),
            ChipKind::Folder(name) => folders.push(name),
            ChipKind::Group(key) => extensions.extend(type_group(key).unwrap_or_default().iter().map(|e| e.to_string())),
            ChipKind::Own(_) => {} // expanded above
        }
    }
    (extensions, folders)
}

/// The chips with groups of one's own replaced by what they hold (built-in
/// groups stay), without duplicates.
pub fn expand(chips: &[ChipKind]) -> Vec<ChipKind> {
    let mut out: Vec<ChipKind> = Vec::new();
    for chip in chips {
        let members = match chip {
            ChipKind::Own(name) => own_group(name).map(|g| g.members).unwrap_or_default(),
            other => vec![other.clone()],
        };
        for member in members {
            if !out.contains(&member) {
                out.push(member);
            }
        }
    }
    out
}

/// A group of one's own: a name and the chips it stands for (extensions,
/// folders, built-in groups – never other groups of one's own).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnGroup {
    pub name: String,
    pub members: Vec<ChipKind>,
}

/// The saved groups, loaded once; tests start without any and never save.
static OWN_GROUPS: LazyLock<Mutex<Vec<OwnGroup>>> = LazyLock::new(|| {
    let text = if cfg!(test) { None } else { groups_file().and_then(|f| std::fs::read_to_string(f).ok()) };
    Mutex::new(text.map(|t| parse_groups(&t)).unwrap_or_default())
});

/// The groups of one's own, in the order they were saved.
pub fn own_groups() -> Vec<OwnGroup> {
    OWN_GROUPS.lock().map(|g| g.clone()).unwrap_or_default()
}

fn own_group(name: &str) -> Option<OwnGroup> {
    own_groups().into_iter().find(|g| g.name == name)
}

/// Saves `chips` as a group called `name` (replacing one of the same name)
/// and returns the chip that stands for it, or `None` if there is nothing
/// to save.
pub fn save_group(name: &str, chips: &[ChipKind]) -> Option<ChipKind> {
    let name = name.trim().replace(['\t', '\n', '\r'], " ");
    let members = expand(chips);
    if name.is_empty() || members.is_empty() {
        return None;
    }
    let mut groups = OWN_GROUPS.lock().ok()?;
    groups.retain(|g| g.name.to_lowercase() != name.to_lowercase());
    groups.push(OwnGroup { name: name.clone(), members });
    store(&groups);
    Some(ChipKind::Own(name))
}

/// Replaces all groups of one's own (the group dialog's "Save"). Of groups
/// with the same name (any case) the first counts.
pub fn replace_groups(new: Vec<OwnGroup>) {
    let Ok(mut groups) = OWN_GROUPS.lock() else { return };
    groups.clear();
    for group in new {
        if !groups.iter().any(|g| g.name.to_lowercase() == group.name.to_lowercase()) {
            groups.push(group);
        }
    }
    store(&groups);
}

/// A group's chips as typed, separated by spaces (`*.h src/ @code`).
pub fn words(members: &[ChipKind]) -> String {
    members.iter().map(ChipKind::word).collect::<Vec<_>>().join(" ")
}

/// Typed words as a group's chips (groups of one's own in it replaced by
/// what they hold), and the words that are no chips.
pub fn parse_members(text: &str) -> (Vec<ChipKind>, Vec<String>) {
    let (mut chips, mut wrong) = (Vec::new(), Vec::new());
    for word in text.split([' ', ',']).filter(|w| !w.is_empty()) {
        match ChipKind::parse(word) {
            Some(chip) => chips.push(chip),
            None => wrong.push(word.to_string()),
        }
    }
    (expand(&chips), wrong)
}

fn store(groups: &[OwnGroup]) {
    let Some(file) = groups_file().filter(|_| !cfg!(test)) else { return };
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(file, groups_text(groups));
}

fn groups_file() -> Option<std::path::PathBuf> {
    browse::config_dir().map(|d| d.join("suchgruppen.txt"))
}

/// One group per line: the name, a tab, the chips as typed.
fn groups_text(groups: &[OwnGroup]) -> String {
    groups
        .iter()
        .map(|g| format!("{}\t{}\n", g.name, g.members.iter().map(ChipKind::word).collect::<Vec<_>>().join(" ")))
        .collect()
}

fn parse_groups(text: &str) -> Vec<OwnGroup> {
    text.lines()
        .filter_map(|line| {
            let (name, words) = line.split_once('\t')?;
            let members: Vec<ChipKind> =
                words.split(' ').filter_map(ChipKind::parse).filter(|m| !matches!(m, ChipKind::Own(_))).collect();
            (!name.trim().is_empty() && !members.is_empty()).then(|| OwnGroup { name: name.trim().to_string(), members })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        Chip, ChipKind, OwnGroup, filters, groups_text, parse_groups, parse_members, save_group, take_chips, take_chips_from_lines,
        words,
    };

    /// Typed into the group dialog: chips kept, other words reported.
    #[test]
    fn groups_from_typed_words() {
        let (members, wrong) = parse_members("*.h, src/  foo @code *.h");
        assert_eq!(members, [ChipKind::Extension("h".into()), ChipKind::Folder("src".into()), ChipKind::Group("code")]);
        assert_eq!(wrong, ["foo"]);
        assert_eq!(words(&members), "*.h src/ @code");
    }

    #[test]
    fn only_clear_forms_become_chips() {
        assert_eq!(ChipKind::parse("*.PDF"), Some(ChipKind::Extension("pdf".into())));
        assert_eq!(ChipKind::parse(".md"), Some(ChipKind::Extension("md".into())));
        assert_eq!(ChipKind::parse("*.tar.gz"), Some(ChipKind::Extension("tar.gz".into())));
        assert_eq!(ChipKind::parse("*.c*"), Some(ChipKind::Extension("c*".into())));
        assert_eq!(ChipKind::parse("Projekte/"), Some(ChipKind::Folder("Projekte".into())));
        assert_eq!(ChipKind::parse("src\\"), Some(ChipKind::Folder("src".into())));
        assert_eq!(ChipKind::parse("@code"), Some(ChipKind::Group("code")));
        // Short codes, any case; the earlier long ones still count.
        assert_eq!(ChipKind::parse("@IMG"), Some(ChipKind::Group("img")));
        assert_eq!(ChipKind::parse("@documents"), Some(ChipKind::Group("doc")));
        for text in ["rechnung", "foto.jpg", "IMG_2023", "@nothing", "a/b/", ".", "*."] {
            assert_eq!(ChipKind::parse(text), None, "{text}");
        }
    }

    #[test]
    fn finished_words_are_taken_out() {
        // Still typing: the last word stays text.
        assert_eq!(take_chips("rechnung *.pd", false), (vec![], "rechnung *.pd".into()));
        // Finished with a space.
        assert_eq!(take_chips("rechnung *.pdf ", false), (vec![ChipKind::Extension("pdf".into())], "rechnung ".into()));
        assert_eq!(take_chips("*.pdf rech", false), (vec![ChipKind::Extension("pdf".into())], "rech".into()));
        // Enter takes everything.
        assert_eq!(
            take_chips("src/ main @code", true),
            (vec![ChipKind::Folder("src".into()), ChipKind::Group("code")], "main".into())
        );
    }

    /// The search terms, one per line: finished chip words leave them, the
    /// cursor stays where it was in the text.
    #[test]
    fn chips_leave_the_lines_of_terms() {
        let (code, pdf) = (ChipKind::Group("code"), ChipKind::Extension("pdf".into()));
        // Still typing (the cursor right behind it): text – even with a line after it.
        assert_eq!(take_chips_from_lines("@code", 5), (vec![], "@code".into(), 5));
        assert_eq!(take_chips_from_lines("@code\nfoo", 5), (vec![], "@code\nfoo".into(), 5));
        // A space finishes it; its line stays for what comes next.
        assert_eq!(take_chips_from_lines("@code ", 6), (vec![code.clone()], "".into(), 0));
        // Enter too: a line with nothing else goes.
        assert_eq!(take_chips_from_lines("rechnung\n@code\n", 15), (vec![code.clone()], "rechnung\n".into(), 9));
        assert_eq!(take_chips_from_lines("rechnung\n@code", 0), (vec![code.clone()], "rechnung".into(), 0));
        // Among other words only the chip goes; the term stays as written.
        let text = "Müller,  Hans *.pdf\nangebot";
        let want = "Müller,  Hans\nangebot";
        assert_eq!(take_chips_from_lines(text, text.len()), (vec![pdf.clone()], want.into(), want.len()));
        // The cursor before, behind or between them.
        assert_eq!(take_chips_from_lines("foo @img bar", 2), (vec![ChipKind::Group("img")], "foo bar".into(), 2));
        assert_eq!(take_chips_from_lines("foo @img bar", 12), (vec![ChipKind::Group("img")], "foo bar".into(), 7));
        assert_eq!(take_chips_from_lines("@img bar", 5), (vec![ChipKind::Group("img")], "bar".into(), 0));
        // Several, each once; lines without chips are left alone.
        assert_eq!(
            take_chips_from_lines("a  b\n*.pdf src/ *.pdf\n\nc", 0),
            (vec![pdf, ChipKind::Folder("src".into())], "a  b\n\nc".into(), 0)
        );
    }

    #[test]
    fn switched_off_chips_do_not_filter() {
        let chips = [
            Chip { kind: ChipKind::Extension("pdf".into()), on: true },
            Chip { kind: ChipKind::Folder("tmp".into()), on: false },
            Chip { kind: ChipKind::Group("audio"), on: true },
        ];
        let (extensions, folders) = filters(&chips);
        assert!(extensions.contains(&"pdf".to_string()) && extensions.contains(&"mp3".to_string()));
        assert!(folders.is_empty());
    }

    #[test]
    fn own_groups_hold_chips_and_filter_like_them() {
        let chips = [
            ChipKind::Extension("h".into()),
            ChipKind::Extension("cpp".into()),
            ChipKind::Folder("src".into()),
            ChipKind::Group("audio"),
        ];
        let group = save_group("  Mein C++ ", &chips).unwrap();
        assert_eq!(group, ChipKind::Own("Mein C++".into()));
        assert_eq!(group.label(), "@MeinC++");
        assert_eq!(ChipKind::parse("@meinc++"), Some(group.clone()));
        assert!(group.explain().contains("*.cpp") && group.explain().contains("src/"));
        let (extensions, folders) = filters(&[Chip { kind: group.clone(), on: true }]);
        assert!(extensions.contains(&"h".to_string()) && extensions.contains(&"mp3".to_string()));
        assert_eq!(folders, ["src"]);
        // A group made of a group holds what that one holds.
        let bigger = save_group("Mehr", &[group, ChipKind::Extension("rs".into())]).unwrap();
        assert_eq!(filters(&[Chip { kind: bigger, on: true }]).1, ["src"]);
        assert_eq!(ChipKind::parse("@mehr"), Some(ChipKind::Own("Mehr".into())));
        assert_eq!(save_group(" ", &chips), None);

        // The file keeps them as typed.
        let saved = [OwnGroup { name: "Web Sachen".into(), members: chips.to_vec() }];
        assert_eq!(groups_text(&saved), "Web Sachen\t*.h *.cpp src/ @audio\n");
        assert_eq!(parse_groups(&groups_text(&saved)), saved);
    }
}

#[cfg(test)]
mod view_tests {
    use super::{ChipKind, take_from_terms};
    use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
    use gpui_kit::{AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _, TestAppContext, Window, div, px};

    struct Harness {
        terms: Entity<TextareaState>,
        chips: Vec<ChipKind>,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(div().w(px(300.)).h(px(120.)).child(Textarea::new(&self.terms).h_full()))
        }
    }

    /// Typed into the field of search terms (drawn in a window never
    /// shown), as the app does it: `@img` and a space become a chip, and
    /// typing goes on where it stood.
    #[gpui_kit::test]
    fn typed_terms_give_chips(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (harness, cx) = cx.add_window_view(|window, cx| {
            let terms = cx.new(|cx| TextareaState::new(window, cx));
            cx.subscribe_in(&terms, window, |this: &mut Harness, terms, event: &InputEvent, window, cx| {
                if let InputEvent::Change = event {
                    let taken = take_from_terms(terms, window, cx);
                    this.chips.extend(taken);
                }
            })
            .detach();
            Harness { terms, chips: Vec::new() }
        });
        let terms = harness.read_with(cx, |h, _| h.terms.clone());
        cx.update(|window, cx| terms.update(cx, |t, cx| t.focus(window, cx)));
        cx.simulate_input("rechnung");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("@img");
        cx.run_until_parked();
        assert!(harness.read_with(cx, |h, _| h.chips.is_empty()), "still being typed");
        cx.simulate_input(" ");
        cx.run_until_parked();
        assert_eq!(harness.read_with(cx, |h, _| h.chips.clone()), [ChipKind::Group("img")]);
        cx.simulate_input("angebot");
        cx.run_until_parked();
        assert_eq!(terms.read_with(cx, |t, _| t.value().to_string()), "rechnung\nangebot");
    }
}
