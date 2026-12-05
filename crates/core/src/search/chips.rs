//! Chips: what the search field (and the exclusions) take as more than text.
//!
//! Only clear forms become chips; everything else stays search text:
//! - `*.pdf` or `.pdf` – an extension (`*` and `?` allowed: `*.c*`),
//! - `Projekte/` (or `Projekte\`) – everything somewhere inside folders of
//!   that name,
//! - `&1` – the files on a list (by its name; the app finds them),
//! - `@code` – a built-in group of types by its short code (`@doc`, `@img`,
//!   …), or a group of one's own by its name (spaces left out).
//!
//! The groups of one's own are kept by the app; every function that needs
//! them takes them as `groups`.
//!
//! The exclusions guess more freely what a typed word means
//! ([`Exclusions::classify`]); a chip given to them leaves out what it
//! stands for ([`into_exclusions`]).

use super::{ExclusionKind, Exclusions, type_group, type_group_code};

/// What a chip stands for (see the module's text).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChipKind {
    /// An extension, lowercase and without the dot (`*` and `?` allowed).
    Extension(String),
    /// Everything somewhere inside folders of this name.
    Folder(String),
    /// A built-in group of types, by its code (`doc`, `img`, …).
    Group(&'static str),
    /// A group of one's own, by name (see [`OwnGroup`]).
    Own(String),
    /// The files on a list, by its name (`&1`: `1.filelist` in their folder).
    List(String),
}

/// A chip in a field: switched off it stands for nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chip {
    /// What it stands for.
    pub kind: ChipKind,
    /// Whether it is switched on.
    pub on: bool,
}

/// A group of one's own: a name and the chips it stands for (extensions,
/// folders, built-in groups, lists – never other groups of one's own).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnGroup {
    /// As the user named it; typed without spaces (see [`own_code`]).
    pub name: String,
    /// The chips it stands for.
    pub members: Vec<ChipKind>,
}

impl ChipKind {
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

    /// As written in a saved group: like the label, groups with `@`.
    pub fn word(&self) -> String {
        match self {
            ChipKind::Group(key) => format!("@{key}"),
            ChipKind::Own(name) => format!("@{name}"),
            other => other.label(),
        }
    }
}

/// A group of one's own as typed: its name without spaces (`Mein C++` is
/// `@MeinC++`).
pub fn own_code(name: &str) -> String {
    name.split_whitespace().collect()
}

/// The chip a finished word stands for, or `None` for search text.
pub fn parse(word: &str, groups: &[OwnGroup]) -> Option<ChipKind> {
    let word = word.trim();
    if let Some(list) = word.strip_prefix('&') {
        return (!list.is_empty() && !list.contains(['/', '\\', '&'])).then(|| ChipKind::List(list.to_string()));
    }
    if let Some(group) = word.strip_prefix('@') {
        // Its own groups first: a name the user gave wins.
        let code = own_code(group).to_lowercase();
        let own = groups.iter().find(|g| own_code(&g.name).to_lowercase() == code).map(|g| ChipKind::Own(g.name.clone()));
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

/// The group of one's own called `name`, if there is one.
pub fn own_group<'a>(name: &str, groups: &'a [OwnGroup]) -> Option<&'a OwnGroup> {
    groups.iter().find(|g| g.name == name)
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
pub fn take_chips(text: &str, all: bool, groups: &[OwnGroup]) -> (Vec<ChipKind>, String) {
    let finished_last = all || text.ends_with([' ', ',']);
    let words: Vec<&str> = text.split([' ', ',']).filter(|w| !w.is_empty()).collect();
    let mut chips = Vec::new();
    let mut rest: Vec<&str> = Vec::new();
    for (ix, word) in words.iter().enumerate() {
        let finished = finished_last || ix + 1 < words.len();
        match parse(word, groups).filter(|_| finished) {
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

/// The chips with groups of one's own replaced by what they hold (built-in
/// groups stay), without duplicates.
pub fn expand(chips: &[ChipKind], groups: &[OwnGroup]) -> Vec<ChipKind> {
    let mut out: Vec<ChipKind> = Vec::new();
    for chip in chips {
        let members = match chip {
            ChipKind::Own(name) => own_group(name, groups).map(|g| g.members.clone()).unwrap_or_default(),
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

/// The switched-on chips.
fn switched_on(chips: &[Chip]) -> Vec<ChipKind> {
    chips.iter().filter(|c| c.on).map(|c| c.kind.clone()).collect()
}

/// Each extension and folder the chips stand for, in order (groups
/// expanded, lists left aside – see [`lists`]).
fn each_filter(chips: &[ChipKind], groups: &[OwnGroup], mut add: impl FnMut(ExclusionKind, String)) {
    for kind in expand(chips, groups) {
        match kind {
            ChipKind::Extension(ext) => add(ExclusionKind::Extension, ext),
            ChipKind::Folder(name) => add(ExclusionKind::Folder, name),
            ChipKind::Group(key) => {
                for ext in type_group(key).unwrap_or_default() {
                    add(ExclusionKind::Extension, ext.to_string());
                }
            }
            ChipKind::Own(_) => {} // expanded above
            ChipKind::List(_) => {} // see `lists`
        }
    }
}

/// The extensions and folders the switched-on chips stand for.
pub fn filters(chips: &[Chip], groups: &[OwnGroup]) -> (Vec<String>, Vec<String>) {
    let (mut extensions, mut folders) = (Vec::new(), Vec::new());
    each_filter(&switched_on(chips), groups, |kind, value| match kind {
        ExclusionKind::Folder => folders.push(value),
        _ => extensions.push(value),
    });
    (extensions, folders)
}

/// Adds what the chips stand for to `exclusions`: the extensions and
/// folders, groups with what they hold. Lists add nothing – their files
/// are found by the app (see [`lists`]).
pub fn into_exclusions(chips: &[ChipKind], groups: &[OwnGroup], exclusions: &mut Exclusions) {
    each_filter(chips, groups, |kind, value| exclusions.add(kind, value));
}

/// The lists the switched-on chips ask for (also within groups).
pub fn lists(chips: &[Chip], groups: &[OwnGroup]) -> Vec<String> {
    expand(&switched_on(chips), groups)
        .into_iter()
        .filter_map(|kind| match kind {
            ChipKind::List(name) => Some(name),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Chip, ChipKind, OwnGroup, expand, filters, into_exclusions, lists, parse, pasted_parts, take_chips};
    use crate::search::{ExclusionKind, Exclusions};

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

    #[test]
    fn only_clear_forms_become_chips() {
        let parse = |word| parse(word, &[]);
        assert_eq!(parse("*.PDF"), Some(ChipKind::Extension("pdf".into())));
        assert_eq!(parse(".md"), Some(ChipKind::Extension("md".into())));
        assert_eq!(parse("*.tar.gz"), Some(ChipKind::Extension("tar.gz".into())));
        assert_eq!(parse("*.c*"), Some(ChipKind::Extension("c*".into())));
        assert_eq!(parse("Projekte/"), Some(ChipKind::Folder("Projekte".into())));
        assert_eq!(parse("src\\"), Some(ChipKind::Folder("src".into())));
        assert_eq!(parse("@code"), Some(ChipKind::Group("code")));
        // Short codes, any case; the earlier long ones still count.
        assert_eq!(parse("@IMG"), Some(ChipKind::Group("img")));
        assert_eq!(parse("@documents"), Some(ChipKind::Group("doc")));
        for text in ["rechnung", "foto.jpg", "IMG_2023", "@nothing", "a/b/", ".", "*."] {
            assert_eq!(parse(text), None, "{text}");
        }
    }

    /// The search field and the exclusions read typed words by different
    /// rules: the search takes only clear forms as chips (everything else
    /// is search text), the exclusions guess (see `Exclusions::classify`).
    /// Where they part, pinned here.
    #[test]
    fn search_chips_and_exclusions_read_words_differently() {
        let both = |word| (parse(word, &[]), Exclusions::classify(word));
        // A pattern after `*.`: an extension pattern in the search, a file
        // name pattern in the exclusions.
        assert_eq!(both("*.c*"), (Some(ChipKind::Extension("c*".into())), Some((ExclusionKind::File, "*.c*".into()))));
        // A dot and a name: an extension in both.
        assert_eq!(both(".foo"), (Some(ChipKind::Extension("foo".into())), Some((ExclusionKind::Extension, "foo".into()))));
        // A file name: search text in the search, a file in the exclusions.
        assert_eq!(both("name.txt"), (None, Some((ExclusionKind::File, "name.txt".into()))));
    }

    /// `&name`: the files on a list; in groups too.
    #[test]
    fn lists_as_chips() {
        assert_eq!(parse("&1", &[]), Some(ChipKind::List("1".into())));
        assert_eq!(parse("&favoriten", &[]), Some(ChipKind::List("favoriten".into())));
        for text in ["&", "&a/b"] {
            assert_eq!(parse(text, &[]), None, "{text}");
        }
        assert_eq!(ChipKind::List("^".into()).label(), "&^");
        let chips = [
            Chip { kind: ChipKind::List("1".into()), on: true },
            Chip { kind: ChipKind::List("2".into()), on: false },
            Chip { kind: ChipKind::Extension("jpg".into()), on: true },
        ];
        assert_eq!(lists(&chips, &[]), ["1"]);
        assert_eq!(filters(&chips, &[]).0, ["jpg"], "lists are no extensions");
        let groups = [OwnGroup { name: "Auswahl".into(), members: vec![ChipKind::List("3".into())] }];
        assert_eq!(lists(&[Chip { kind: ChipKind::Own("Auswahl".into()), on: true }], &groups), ["3"]);
    }

    #[test]
    fn finished_words_are_taken_out() {
        // Still typing: the last word stays text.
        assert_eq!(take_chips("rechnung *.pd", false, &[]), (vec![], "rechnung *.pd".into()));
        // Finished with a space.
        assert_eq!(take_chips("rechnung *.pdf ", false, &[]), (vec![ChipKind::Extension("pdf".into())], "rechnung ".into()));
        assert_eq!(take_chips("*.pdf rech", false, &[]), (vec![ChipKind::Extension("pdf".into())], "rech".into()));
        // Enter takes everything.
        assert_eq!(
            take_chips("src/ main @code", true, &[]),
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
        let (extensions, folders) = filters(&chips, &[]);
        assert!(extensions.contains(&"pdf".to_string()) && extensions.contains(&"mp3".to_string()));
        assert!(folders.is_empty());
    }

    /// Groups of one's own: found by name without spaces, any case (before
    /// a built-in group of that code); they stand for what they hold.
    #[test]
    fn own_groups_stand_for_what_they_hold() {
        let members = vec![ChipKind::Extension("h".into()), ChipKind::Folder("src".into()), ChipKind::Group("audio")];
        let groups = [OwnGroup { name: "Mein C++".into(), members: members.clone() }, OwnGroup { name: "Img".into(), members: vec![ChipKind::Extension("x".into())] }];
        let mine = ChipKind::Own("Mein C++".into());
        assert_eq!(parse("@meinc++", &groups), Some(mine.clone()));
        assert_eq!(parse("@img", &groups), Some(ChipKind::Own("Img".into())), "a name the user gave wins");
        assert_eq!(mine.label(), "@MeinC++");
        assert_eq!(mine.word(), "@Mein C++");
        assert_eq!(expand(&[mine.clone(), ChipKind::Extension("h".into())], &groups), members);
        assert!(expand(&[ChipKind::Own("Weg".into())], &groups).is_empty(), "a group no more holds nothing");
        let (extensions, folders) = filters(&[Chip { kind: mine.clone(), on: true }], &groups);
        assert!(extensions.contains(&"h".to_string()) && extensions.contains(&"mp3".to_string()));
        assert_eq!(folders, ["src"]);
    }

    /// As exclusions, chips leave out what they stand for, without
    /// duplicates; lists add nothing.
    #[test]
    fn chips_into_exclusions() {
        let groups = [OwnGroup { name: "Bau".into(), members: vec![ChipKind::Folder("build".into()), ChipKind::Extension("OBJ".into()), ChipKind::List("1".into())] }];
        let mut exclusions = Exclusions::default();
        into_exclusions(&[ChipKind::Own("Bau".into()), ChipKind::Extension("obj".into()), ChipKind::Group("zip"), ChipKind::List("2".into())], &groups, &mut exclusions);
        assert_eq!(exclusions.folders, ["build"]);
        assert_eq!(exclusions.extensions[0], "OBJ");
        assert!(exclusions.extensions.contains(&"7z".to_string()) && !exclusions.extensions.contains(&"obj".to_string()));
        assert!(exclusions.files.is_empty() && exclusions.nodes.is_empty());
    }
}
