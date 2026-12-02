//! Chips in the search field: they narrow the search to file types and
//! folders, independent of the text searched for (names or contents).
//!
//! Only clear forms become chips when a word is finished (space, comma,
//! Enter); everything else stays search text:
//! - `*.pdf` or `.pdf` – an extension (`*` and `?` allowed: `*.c*`),
//! - `Projekte/` (or `Projekte\`) – everything somewhere inside folders of
//!   that name,
//! - `@code` – a group of types (also from the "File types" menu).
//!
//! Extensions and groups widen each other (any of them), folders too; the
//! two kinds narrow each other. A chip clicked is switched off (and on
//! again), × removes it.

use platzwart_core::search::{TYPE_GROUPS, type_group};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChipKind {
    Extension(String),
    Folder(String),
    Group(&'static str),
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
            let group = group.to_lowercase();
            return TYPE_GROUPS
                .iter()
                .map(|(key, _)| *key)
                .find(|key| *key == group || group_label(key).to_lowercase() == group)
                .map(ChipKind::Group);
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

    /// As shown on the chip.
    pub fn label(&self) -> String {
        match self {
            ChipKind::Extension(ext) => format!("*.{ext}"),
            ChipKind::Folder(name) => format!("{name}/"),
            ChipKind::Group(key) => group_label(key).to_string(),
        }
    }

    /// What the chip stands for, for its tooltip.
    pub fn explain(&self) -> String {
        match self {
            ChipKind::Extension(ext) => tr!("Files ending in .{ext}", ext = ext),
            ChipKind::Folder(name) => tr!("Everything inside folders named “{name}”", name = name),
            ChipKind::Group(key) => {
                let extensions: Vec<String> = type_group(key).unwrap_or_default().iter().map(|e| format!("*.{e}")).collect();
                extensions.join(", ")
            }
        }
    }
}

/// The name of a built-in type group, in the UI language.
pub fn group_label(key: &str) -> &'static str {
    match key {
        "code" => tr!("Source code"),
        "documents" => tr!("Documents"),
        "spreadsheets" => tr!("Spreadsheets"),
        "images" => tr!("Images"),
        "videos" => tr!("Videos"),
        "music" => tr!("Music"),
        "archives" => tr!("Archives"),
        "programs" => tr!("Programs"),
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

/// The extensions and folders the switched-on chips stand for.
pub fn filters(chips: &[Chip]) -> (Vec<String>, Vec<String>) {
    let (mut extensions, mut folders) = (Vec::new(), Vec::new());
    for chip in chips.iter().filter(|c| c.on) {
        match &chip.kind {
            ChipKind::Extension(ext) => extensions.push(ext.clone()),
            ChipKind::Folder(name) => folders.push(name.clone()),
            ChipKind::Group(key) => extensions.extend(type_group(key).unwrap_or_default().iter().map(|e| e.to_string())),
        }
    }
    (extensions, folders)
}

#[cfg(test)]
mod tests {
    use super::{Chip, ChipKind, filters, take_chips};

    #[test]
    fn only_clear_forms_become_chips() {
        assert_eq!(ChipKind::parse("*.PDF"), Some(ChipKind::Extension("pdf".into())));
        assert_eq!(ChipKind::parse(".md"), Some(ChipKind::Extension("md".into())));
        assert_eq!(ChipKind::parse("*.tar.gz"), Some(ChipKind::Extension("tar.gz".into())));
        assert_eq!(ChipKind::parse("*.c*"), Some(ChipKind::Extension("c*".into())));
        assert_eq!(ChipKind::parse("Projekte/"), Some(ChipKind::Folder("Projekte".into())));
        assert_eq!(ChipKind::parse("src\\"), Some(ChipKind::Folder("src".into())));
        assert_eq!(ChipKind::parse("@code"), Some(ChipKind::Group("code")));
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

    #[test]
    fn switched_off_chips_do_not_filter() {
        let chips = [
            Chip { kind: ChipKind::Extension("pdf".into()), on: true },
            Chip { kind: ChipKind::Folder("tmp".into()), on: false },
            Chip { kind: ChipKind::Group("music"), on: true },
        ];
        let (extensions, folders) = filters(&chips);
        assert!(extensions.contains(&"pdf".to_string()) && extensions.contains(&"mp3".to_string()));
        assert!(folders.is_empty());
    }
}
