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

use std::sync::{LazyLock, Mutex};

use platzwart_core::browse;
use platzwart_core::search::{type_group, type_group_code};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChipKind {
    Extension(String),
    Folder(String),
    Group(&'static str),
    /// A group of one's own, by name (see [`own_groups`]).
    Own(String),
    /// The files on a list, by its name (`&1`: `1.filelist` in their folder).
    List(String),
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
        if let Some(list) = word.strip_prefix('&') {
            return (!list.is_empty() && !list.contains(['/', '\\', '&'])).then(|| ChipKind::List(list.to_string()));
        }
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
            ChipKind::List(name) => format!("&{name}"),
        }
    }

    /// A group's name in words (the others: their label).
    pub fn name(&self) -> String {
        match self {
            ChipKind::Group(key) => group_label(key).to_string(),
            ChipKind::Own(name) => name.clone(),
            ChipKind::List(name) => format!("{name}.filelist"),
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
            ChipKind::List(name) => tr!("Files on the list “{name}” – {name}.filelist in their folder", name = name),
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
            ChipKind::List(name) if crate::marks::list_of_key(name).is_some() => tr!("Files marked with [{key}]", key = name),
            ChipKind::List(_) => tr!("Files on this list").to_string(),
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

/// Pasted text in its parts: split at any whitespace (spaces, tabs, line
/// breaks) and, with `commas`, at `,` and `;` too. A "quoted" part keeps
/// its spaces (`"Program Files"`).
pub fn pasted_parts(text: &str, commas: bool) -> Vec<String> {
    let push = |parts: &mut Vec<String>, part: String| {
        let part = part.trim();
        if !part.is_empty() {
            parts.push(part.to_string());
        }
    };
    let mut parts = Vec::new();
    let mut part = String::new();
    let mut quoted = false;
    for c in text.chars() {
        if c == '"' {
            quoted = !quoted;
        } else if !quoted && (c.is_whitespace() || commas && matches!(c, ',' | ';')) {
            push(&mut parts, std::mem::take(&mut part));
        } else {
            part.push(c);
        }
    }
    push(&mut parts, part);
    parts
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
            ChipKind::List(_) => {} // see `lists`
        }
    }
    (extensions, folders)
}

/// The lists the switched-on chips ask for (also within groups).
pub fn lists(chips: &[Chip]) -> Vec<String> {
    let on: Vec<ChipKind> = chips.iter().filter(|c| c.on).map(|c| c.kind.clone()).collect();
    expand(&on)
        .into_iter()
        .filter_map(|kind| match kind {
            ChipKind::List(name) => Some(name),
            _ => None,
        })
        .collect()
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
    use super::{Chip, ChipKind, OwnGroup, filters, groups_text, parse_groups, parse_members, pasted_parts, save_group, take_chips, words};

    /// Pasted lists come apart at any whitespace (and in the exclusions at
    /// `,` and `;`); quotes keep spaces.
    #[test]
    fn pasted_text_comes_apart() {
        let text = "rechnung angebot\tmahnung\r\n\r\n  \"Program Files\"\u{a0}*.pdf\nnode_modules/,Thumbs.db; ";
        assert_eq!(pasted_parts(text, false), ["rechnung", "angebot", "mahnung", "Program Files", "*.pdf", "node_modules/,Thumbs.db;"]);
        assert_eq!(pasted_parts(text, true), ["rechnung", "angebot", "mahnung", "Program Files", "*.pdf", "node_modules/", "Thumbs.db"]);
        assert_eq!(pasted_parts("einzeln\n", false), ["einzeln"]);
        assert!(pasted_parts(" \t\n", true).is_empty());
    }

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

    /// `&name`: the files on a list; in groups too.
    #[test]
    fn lists_as_chips() {
        assert_eq!(ChipKind::parse("&1"), Some(ChipKind::List("1".into())));
        assert_eq!(ChipKind::parse("&favoriten"), Some(ChipKind::List("favoriten".into())));
        for text in ["&", "&a/b"] {
            assert_eq!(ChipKind::parse(text), None, "{text}");
        }
        assert_eq!(ChipKind::List("^".into()).label(), "&^");
        assert!(ChipKind::List("2".into()).explain().contains("2.filelist"));
        let chips = [
            Chip { kind: ChipKind::List("1".into()), on: true },
            Chip { kind: ChipKind::List("2".into()), on: false },
            Chip { kind: ChipKind::Extension("jpg".into()), on: true },
        ];
        assert_eq!(super::lists(&chips), ["1"]);
        assert_eq!(filters(&chips).0, ["jpg"], "lists are no extensions");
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

