//! Chips in the search field: they narrow the search to file types and
//! folders, independent of the text searched for (names or contents).
//!
//! Only clear forms become chips when a word is finished (space, comma,
//! Enter); everything else stays search text:
//! - `*.pdf` or `.pdf` – an extension (`*` and `?` allowed: `*.c*`),
//! - `Projekte/` (or `Projekte\`) – everything somewhere inside folders of
//!   that name,
//! - `&1` – the files on a list (marked with [1]; any `name.filelist`
//!   in their folder for `&name`, see `marks`),
//! - `@code` – a group of types by its short code (`@doc`, `@img`, …), or
//!   a group of one's own by its name (spaces left out), saved from chips
//!   ("Save as group …"). The info button lists them all.
//!
//! The search terms of the expanded search take them the same way (see
//! `search_terms`).
//!
//! Extensions and groups widen each other (any of them), folders too; the
//! two kinds narrow each other. A chip clicked is switched off (and on
//! again), × removes it.
//!
//! What a chip is and stands for is `platzwart_core::search::chips`; here
//! are the groups of one's own (saved in the settings folder), the
//! functions of that module with them, and the chips' texts in the UI
//! language ([`ChipText`]).

use std::sync::{LazyLock, Mutex};

use platzwart_core::search::chips;
use platzwart_core::search::{Exclusions, type_group};
use platzwart_core::settings;

pub use platzwart_core::search::chips::{Chip, ChipKind, OwnGroup, pasted_parts};

/// The chip a finished word stands for (with the groups of one's own), or
/// `None` for search text.
pub fn parse(word: &str) -> Option<ChipKind> {
    chips::parse(word, &own_groups())
}

/// The chips' texts in the UI language.
pub trait ChipText {
    /// A group's name in words (the others: their label).
    fn name(&self) -> String;
    /// What the chip stands for, for its tooltip.
    fn explain(&self) -> String;
    /// What a group holds (`*.rs, *.c, …`); others: nothing.
    fn holds(&self) -> String;
}

impl ChipText for ChipKind {
    fn name(&self) -> String {
        match self {
            ChipKind::Group(key) => group_label(key).to_string(),
            ChipKind::Own(name) => name.clone(),
            ChipKind::List(name) => format!("{name}.filelist"),
            other => other.label(),
        }
    }

    fn explain(&self) -> String {
        match self {
            ChipKind::Extension(ext) => tr!("Files ending in .{ext}", ext = ext),
            ChipKind::Folder(name) => tr!("Everything inside folders named “{name}”", name = name),
            ChipKind::Group(_) | ChipKind::Own(_) => format!("{}: {}", self.name(), self.holds()),
            ChipKind::List(name) => tr!("Files on the list “{name}” – {name}.filelist in their folder", name = name),
        }
    }

    fn holds(&self) -> String {
        match self {
            ChipKind::Group(key) => {
                let extensions: Vec<String> = type_group(key).unwrap_or_default().iter().map(|e| format!("*.{e}")).collect();
                extensions.join(", ")
            }
            ChipKind::Own(name) => {
                let members = own_group(name).map(|g| g.members).unwrap_or_default();
                members.iter().map(ChipKind::label).collect::<Vec<_>>().join(", ")
            }
            ChipKind::List(name) if crate::marks::list_of_key(name).is_some() => tr!("Files marked with [{key}]", key = name),
            ChipKind::List(_) => tr!("Files on this list").to_string(),
            _ => String::new(),
        }
    }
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

/// Takes the chips out of `text`: returns them and the text without them
/// (see [`chips::take_chips`]).
pub fn take_chips(text: &str, all: bool) -> (Vec<ChipKind>, String) {
    chips::take_chips(text, all, &own_groups())
}

/// The extensions and folders the switched-on chips stand for.
pub fn filters(chips: &[Chip]) -> (Vec<String>, Vec<String>) {
    chips::filters(chips, &own_groups())
}

/// The lists the switched-on chips ask for (also within groups).
pub fn lists(chips: &[Chip]) -> Vec<String> {
    chips::lists(chips, &own_groups())
}

/// The chips with groups of one's own replaced by what they hold (built-in
/// groups stay), without duplicates.
pub fn expand(chips: &[ChipKind]) -> Vec<ChipKind> {
    chips::expand(chips, &own_groups())
}

/// Adds what the chips stand for to `exclusions` (lists: nothing, their
/// files are found by the app).
pub fn into_exclusions(chips: &[ChipKind], exclusions: &mut Exclusions) {
    chips::into_exclusions(chips, &own_groups(), exclusions);
}

/// The saved groups, loaded once; tests start without any and never save.
static OWN_GROUPS: LazyLock<Mutex<Vec<OwnGroup>>> = LazyLock::new(|| {
    let text = settings::read(GROUPS_FILE);
    Mutex::new(text.map(|t| parse_groups(&t)).unwrap_or_default())
});

/// The groups of one's own, in the order they were saved.
pub fn own_groups() -> Vec<OwnGroup> {
    OWN_GROUPS.lock().map(|g| g.clone()).unwrap_or_default()
}

/// Whether there is a group of one's own called `name`.
pub fn own_group_exists(name: &str) -> bool {
    own_group(name).is_some()
}

fn own_group(name: &str) -> Option<OwnGroup> {
    chips::own_group(name, &own_groups()).cloned()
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
        match parse(word) {
            Some(chip) => chips.push(chip),
            None => wrong.push(word.to_string()),
        }
    }
    (expand(&chips), wrong)
}

fn store(groups: &[OwnGroup]) {
    let _ = settings::write(GROUPS_FILE, &groups_text(groups));
}

const GROUPS_FILE: &str = "suchgruppen.txt";

/// One group per line: the name, a tab, the chips as typed.
fn groups_text(groups: &[OwnGroup]) -> String {
    groups.iter().map(|g| format!("{}\t{}\n", g.name, words(&g.members))).collect()
}

/// The saved groups. Their members are never groups of one's own, so they
/// are read without those (which also keeps this out of `OWN_GROUPS`,
/// which is being loaded by it).
fn parse_groups(text: &str) -> Vec<OwnGroup> {
    text.lines()
        .filter_map(|line| {
            let (name, words) = line.split_once('\t')?;
            let members: Vec<ChipKind> = words.split(' ').filter_map(|word| chips::parse(word, &[])).collect();
            (!name.trim().is_empty() && !members.is_empty()).then(|| OwnGroup { name: name.trim().to_string(), members })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Chip, ChipKind, ChipText as _, OwnGroup, filters, groups_text, parse, parse_groups, parse_members, save_group, words};

    /// Typed into the group dialog: chips kept, other words reported.
    #[test]
    fn groups_from_typed_words() {
        let (members, wrong) = parse_members("*.h, src/  foo @code *.h");
        assert_eq!(members, [ChipKind::Extension("h".into()), ChipKind::Folder("src".into()), ChipKind::Group("code")]);
        assert_eq!(wrong, ["foo"]);
        assert_eq!(words(&members), "*.h src/ @code");
    }

    /// A list chip explains where its files come from.
    #[test]
    fn lists_explained() {
        assert!(ChipKind::List("2".into()).explain().contains("2.filelist"));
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
        assert_eq!(parse("@meinc++"), Some(group.clone()));
        assert!(group.explain().contains("*.cpp") && group.explain().contains("src/"));
        let (extensions, folders) = filters(&[Chip { kind: group.clone(), on: true }]);
        assert!(extensions.contains(&"h".to_string()) && extensions.contains(&"mp3".to_string()));
        assert_eq!(folders, ["src"]);
        // A group made of a group holds what that one holds.
        let bigger = save_group("Mehr", &[group, ChipKind::Extension("rs".into())]).unwrap();
        assert_eq!(filters(&[Chip { kind: bigger, on: true }]).1, ["src"]);
        assert_eq!(parse("@mehr"), Some(ChipKind::Own("Mehr".into())));
        assert_eq!(save_group(" ", &chips), None);

        // The file keeps them as typed.
        let saved = [OwnGroup { name: "Web Sachen".into(), members: chips.to_vec() }];
        assert_eq!(groups_text(&saved), "Web Sachen\t*.h *.cpp src/ @audio\n");
        assert_eq!(parse_groups(&groups_text(&saved)), saved);
    }
}
