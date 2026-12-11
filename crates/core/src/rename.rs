//! Bulk renaming: a rule turns each name – or each path relative to the
//! entries' common folder – into a new one. [`plan`] previews the result
//! with conflicts; [`apply`] carries it out, moving entries into other
//! folders when the path changes and removing folders left empty.
//! [`undo`] puts everything back.
//!
//! Rules:
//! - [`Rule::Replace`]: every occurrence of a text.
//! - [`Rule::Regex`]: a regular expression, `$1` / `${name}` in the
//!   replacement.
//! - [`Rule::Template`]: simpler than a regular expression. `[A]` (any name
//!   in brackets) matches any text, `*` too (without a name), `?` one
//!   character; everything else must match as written. The replacement uses
//!   the names again: `[A]-[B]` with `[B] [A]` turns `x-y` into `y x`.
//!   `[#]` is a running number, `[###]` with leading zeros.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};

use regex::{Regex, RegexBuilder};

/// How a name is turned into a new one (see the module's text). In each,
/// `with` is the replacement and `case_sensitive` whether letters must match
/// in case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rule {
    /// Replace every occurrence of `find`.
    #[allow(missing_docs)]
    Replace { find: String, with: String, case_sensitive: bool },
    /// A regular expression; `$1` / `${name}` in `with`.
    #[allow(missing_docs)]
    Regex { pattern: String, with: String, case_sensitive: bool },
    /// A template: `[A]`, `*`, `?` and `[#]` (see the module's text).
    #[allow(missing_docs)]
    Template { pattern: String, with: String, case_sensitive: bool },
}

/// What [`plan`] does: the rule, and what it applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// How names are changed.
    pub rule: Rule,
    /// Apply the rule to the path relative to the common folder of all
    /// entries (`Fotos/2023/IMG_1.jpg`) instead of the name alone.
    pub with_path: bool,
}

/// What a rule cannot be built from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuleError {
    /// The regular expression does not compile; the message says why.
    Regex(String),
    /// A name used in the replacement that the template does not capture.
    UnknownName(String),
}

impl fmt::Display for RuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RuleError::Regex(err) => write!(f, "invalid regular expression: {err}"),
            RuleError::UnknownName(name) => write!(f, "[{name}] does not appear in the pattern"),
        }
    }
}

/// What will happen to one entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// The rule leaves the entry as it is (or does not match it).
    Unchanged,
    /// It gets the new name.
    Rename,
    /// Two entries would get the same name, or the name exists already.
    Conflict,
    /// Not a valid name (forbidden characters, empty, …).
    Invalid,
}

/// One entry of a [`plan`]: where it is, where it would go, and whether it can.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Planned {
    /// Where the entry is now.
    pub from: PathBuf,
    /// Where it would go; the same place if unchanged.
    pub to: PathBuf,
    /// What the rule saw: the name or the relative path.
    pub old_text: String,
    /// What the rule made of it.
    pub new_text: String,
    /// Whether it can be renamed, and if not, why.
    pub status: Status,
}

/// The common folder of `paths`: the deepest folder containing all of them.
pub fn common_root(paths: &[PathBuf]) -> PathBuf {
    let mut root: Option<PathBuf> = None;
    for path in paths {
        let parent = path.parent().unwrap_or(path).to_path_buf();
        root = Some(match root {
            None => parent,
            Some(root) => {
                let common: PathBuf = root.components().zip(parent.components()).take_while(|(a, b)| a == b).map(|(a, _)| a).collect();
                common
            }
        });
    }
    root.unwrap_or_default()
}

/// What the path of `from` counts from with the path included: the common
/// folder `root` – or, for entries on different drives, which have none,
/// the drive `from` is on. (An empty `root` taken as the base would make
/// the target relative: into the current folder.)
fn path_base(from: &Path, root: &Path) -> PathBuf {
    if !root.as_os_str().is_empty() && from.starts_with(root) {
        return root.to_path_buf();
    }
    from.ancestors().last().unwrap_or(from).to_path_buf()
}

/// The new names of `paths` under `options`, with conflicts marked.
pub fn plan(paths: &[PathBuf], options: &Options) -> Result<Vec<Planned>, RuleError> {
    let rule = Compiled::new(&options.rule)?;
    let root = common_root(paths);
    let mut planned: Vec<Planned> = paths
        .iter()
        .enumerate()
        .map(|(ix, from)| {
            let base = if options.with_path { path_base(from, &root) } else { from.parent().map(Path::to_path_buf).unwrap_or_default() };
            let old_text = text_of(from, &base, options.with_path);
            let new_text = rule.apply(&old_text, ix + 1).unwrap_or_else(|| old_text.clone());
            let to = base.join(new_text.replace('\\', "/").split('/').filter(|p| !p.is_empty()).collect::<PathBuf>());
            let status = if new_text == old_text {
                Status::Unchanged
            } else if !valid(&new_text) {
                Status::Invalid
            } else {
                Status::Rename
            };
            Planned { from: from.clone(), to, old_text, new_text, status }
        })
        .collect();

    // Conflicts: the same target twice, or a target that exists and is not
    // itself renamed away (a change of case only is fine).
    let key = |p: &Path| p.to_string_lossy().to_lowercase();
    let mut targets: HashMap<String, usize> = HashMap::new();
    for p in planned.iter().filter(|p| p.status != Status::Invalid) {
        *targets.entry(key(&p.to)).or_default() += 1;
    }
    let leaving: HashSet<String> = planned.iter().filter(|p| p.status == Status::Rename).map(|p| key(&p.from)).collect();
    for p in planned.iter_mut().filter(|p| p.status == Status::Rename) {
        let twice = targets.get(&key(&p.to)).copied().unwrap_or(0) > 1;
        let same_entry = key(&p.to) == key(&p.from);
        let taken = !same_entry && p.to.exists() && !leaving.contains(&key(&p.to));
        if twice || taken {
            p.status = Status::Conflict;
        }
    }
    Ok(planned)
}

/// What [`apply`] did, enough to [`undo`] it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// (from, to) of every entry moved or renamed.
    pub moved: Vec<(PathBuf, PathBuf)>,
    /// Folders created to hold moved entries.
    pub created_dirs: Vec<PathBuf>,
    /// Folders removed because they were left empty.
    pub removed_dirs: Vec<PathBuf>,
    /// Entries that could not be renamed, with the reason.
    pub errors: Vec<(PathBuf, String)>,
    /// Entries whose new name was taken (meanwhile – nothing is ever
    /// replaced): (where it still is, where it was to go). See
    /// [`unique_path`] for putting it there anyway, with a number.
    pub taken: Vec<(PathBuf, PathBuf)>,
    /// Entries to go to another drive, where no renaming takes them (when
    /// a move across drives is undone): (where each still is, where it was
    /// to go) – for a move that copies, the shell's.
    pub elsewhere: Vec<(PathBuf, PathBuf)>,
}

/// Renames every entry planned as [`Status::Rename`]. Swaps and chains
/// work: everything is first moved to a temporary name, then to its target.
pub fn apply(plan: &[Planned]) -> Applied {
    let pairs: Vec<(PathBuf, PathBuf)> =
        plan.iter().filter(|p| p.status == Status::Rename).map(|p| (p.from.clone(), p.to.clone())).collect();
    let mut applied = move_all(&pairs);
    let sources: Vec<PathBuf> = applied.moved.iter().filter_map(|(from, _)| from.parent().map(Path::to_path_buf)).collect();
    // Up to the common folder of everything planned (the folder the paths
    // were relative to), not beyond.
    let root = common_root(&plan.iter().map(|p| p.from.clone()).collect::<Vec<_>>());
    applied.removed_dirs = remove_empty_dirs(&sources, &root);
    applied
}

/// Moves everything back, recreates the folders that were removed and
/// removes the ones that were created (if empty).
pub fn undo(applied: &Applied) -> Applied {
    for dir in applied.removed_dirs.iter().rev() {
        let _ = std::fs::create_dir_all(dir);
    }
    let back: Vec<(PathBuf, PathBuf)> = applied.moved.iter().map(|(from, to)| (to.clone(), from.clone())).collect();
    let mut undone = move_all(&back);
    let mut created: Vec<&PathBuf> = applied.created_dirs.iter().collect();
    // Deepest first.
    created.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for dir in created {
        if std::fs::remove_dir(dir).is_ok() {
            undone.removed_dirs.push(dir.clone());
        }
    }
    undone
}

/// `path` if nothing is there, else the first free `name (2).ext`,
/// `name (3).ext` … beside it (a name without a dot, or starting with one,
/// gets the number at its end).
pub fn unique_path(path: &Path) -> PathBuf {
    if std::fs::symlink_metadata(path).is_err() {
        return path.to_path_buf();
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), format!(".{ext}")),
        _ => (name.clone(), String::new()),
    };
    (2..)
        .map(|n| path.with_file_name(format!("{stem} ({n}){ext}")))
        .find(|candidate| std::fs::symlink_metadata(candidate).is_err())
        .unwrap_or_else(|| path.to_path_buf())
}

/// Entries whose name was taken ([`Applied::taken`]: where each is, where
/// it was to go) put there anyway, each under the first free name with a
/// number ([`unique_path`]), still never replacing anything. Those that
/// went: (where each was, where it is now).
pub fn place_numbered(taken: &[(PathBuf, PathBuf)]) -> Vec<(PathBuf, PathBuf)> {
    taken
        .iter()
        .filter_map(|(at, wanted)| {
            let to = unique_path(wanted);
            platzwart_shell::rename_no_replace(at, &to).ok().map(|()| (at.clone(), to))
        })
        .collect()
}

/// Two phases, so `a → b, b → a` works: all to temporary names, then to
/// the targets. Nothing is ever replaced ([`platzwart_shell::rename_no_replace`]):
/// an entry whose target is taken by then goes back where it was and is
/// noted in [`Applied::taken`]; one whose second step fails otherwise goes
/// back too, as an error – or, if it is to go to another drive, as
/// [`Applied::elsewhere`].
fn move_all(pairs: &[(PathBuf, PathBuf)]) -> Applied {
    move_all_with(pairs, &platzwart_shell::rename_no_replace)
}

/// [`move_all`] with this way of renaming.
fn move_all_with(pairs: &[(PathBuf, PathBuf)], rename_no_replace: &dyn Fn(&Path, &Path) -> std::io::Result<()>) -> Applied {
    let mut applied = Applied::default();
    let mut parked: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::new();
    let stamp = std::process::id();
    for (ix, (from, to)) in pairs.iter().enumerate() {
        let name = from.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let temp = from.with_file_name(format!(".platzwart-{stamp}-{ix}-{name}"));
        match rename_no_replace(from, &temp) {
            Ok(()) => parked.push((from.clone(), temp, to.clone())),
            Err(err) => applied.errors.push((from.clone(), err.to_string())),
        }
    }
    for (from, temp, to) in parked {
        if let Some(parent) = to.parent()
            && !parent.exists()
        {
            let mut missing: Vec<PathBuf> = parent.ancestors().take_while(|a| !a.exists()).map(Path::to_path_buf).collect();
            missing.reverse();
            if let Err(err) = std::fs::create_dir_all(parent) {
                let _ = rename_no_replace(&temp, &from);
                applied.errors.push((from, err.to_string()));
                continue;
            }
            applied.created_dirs.extend(missing);
        }
        match rename_no_replace(&temp, &to) {
            Ok(()) => applied.moved.push((from, to)),
            Err(err) => {
                let _ = rename_no_replace(&temp, &from);
                match err.kind() {
                    std::io::ErrorKind::AlreadyExists => applied.taken.push((from, to)),
                    std::io::ErrorKind::CrossesDevices => applied.elsewhere.push((from, to)),
                    _ => applied.errors.push((from, err.to_string())),
                }
            }
        }
    }
    applied
}

/// Removes the folders in `dirs` (and their parents up to `root`, not
/// `root` itself) that are empty now. Returns them, parents last.
fn remove_empty_dirs(dirs: &[PathBuf], root: &Path) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        for ancestor in dir.ancestors() {
            if ancestor == root || !ancestor.starts_with(root) {
                break;
            }
            if !candidates.iter().any(|c| c == ancestor) {
                candidates.push(ancestor.to_path_buf());
            }
        }
    }
    candidates.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    candidates.into_iter().filter(|dir| std::fs::remove_dir(dir).is_ok()).collect()
}

/// What a rule sees of each of `paths`: the name, or with `with_path` the
/// path below their common folder (as [`plan`] uses it).
pub fn texts(paths: &[PathBuf], with_path: bool) -> Vec<String> {
    let root = common_root(paths);
    paths.iter().map(|from| text_of(from, &root, with_path)).collect()
}

fn text_of(from: &Path, root: &Path, with_path: bool) -> String {
    if with_path { relative(from, root) } else { from.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() }
}

/// The beginning all `texts` share, as the first one spells it; without
/// `case_sensitive` letters match regardless of case.
pub fn common_prefix(texts: &[String], case_sensitive: bool) -> String {
    let Some((first, rest)) = texts.split_first() else { return String::new() };
    let same = |a: char, b: char| a == b || (!case_sensitive && a.to_lowercase().eq(b.to_lowercase()));
    let mut len = first.len();
    for text in rest {
        let mut other = text.chars();
        let shared = first.char_indices().find(|&(_, a)| other.next().is_none_or(|b| !same(a, b))).map_or(first.len(), |(at, _)| at);
        len = len.min(shared);
    }
    first[..len].to_string()
}

fn relative(path: &Path, root: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .filter_map(|c| match c {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// A name for one entry, as Windows takes it (and so anywhere): not empty,
/// not `.` or `..`, no `/` or `\`, no `:` – `c:notiz.txt` is a file in
/// drive C's current folder, `a:b` a stream of the file `a` – nor any other
/// character Windows refuses, not ending in a space or a dot.
pub fn valid_name(name: &str) -> bool {
    !name.contains(['/', '\\']) && valid(name)
}

/// Every part of `text` (split at `/`) is a valid file name.
fn valid(text: &str) -> bool {
    let text = text.replace('\\', "/");
    text.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.ends_with(' ')
                && !part.ends_with('.')
                && !part.chars().any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || c.is_control())
        })
}

enum Compiled {
    Replace { find: String, with: String, case_sensitive: bool },
    Regex { regex: Regex, with: String },
    Template { regex: Regex, with: Vec<Piece> },
}

/// A part of a template's replacement.
enum Piece {
    Text(String),
    Capture(String),
    /// A running number with at least this many digits.
    Counter(usize),
}

impl Compiled {
    fn new(rule: &Rule) -> Result<Self, RuleError> {
        Ok(match rule {
            Rule::Replace { find, with, case_sensitive } => {
                Compiled::Replace { find: find.clone(), with: with.clone(), case_sensitive: *case_sensitive }
            }
            Rule::Regex { pattern, with, case_sensitive } => Compiled::Regex {
                regex: RegexBuilder::new(pattern)
                    .case_insensitive(!case_sensitive)
                    .build()
                    .map_err(|e| RuleError::Regex(e.to_string()))?,
                with: with.clone(),
            },
            Rule::Template { pattern, with, case_sensitive } => {
                let (source, names) = template_regex(pattern);
                let regex =
                    RegexBuilder::new(&source).case_insensitive(!case_sensitive).build().map_err(|e| RuleError::Regex(e.to_string()))?;
                let pieces = template_pieces(with);
                if let Some(Piece::Capture(name)) = pieces.iter().find(|p| matches!(p, Piece::Capture(n) if !names.contains(n))) {
                    return Err(RuleError::UnknownName(name.clone()));
                }
                Compiled::Template { regex, with: pieces }
            }
        })
    }

    /// The new text, or `None` if the rule does not match.
    fn apply(&self, text: &str, number: usize) -> Option<String> {
        match self {
            Compiled::Replace { find, .. } if find.is_empty() => None,
            Compiled::Replace { find, with, case_sensitive: true } => text.contains(find.as_str()).then(|| text.replace(find.as_str(), with)),
            Compiled::Replace { find, with, case_sensitive: false } => {
                let regex = RegexBuilder::new(&regex::escape(find)).case_insensitive(true).build().ok()?;
                regex.is_match(text).then(|| regex.replace_all(text, regex::NoExpand(with)).into_owned())
            }
            Compiled::Regex { regex, with } => regex.is_match(text).then(|| regex.replace_all(text, with.as_str()).into_owned()),
            Compiled::Template { regex, with } => {
                let captures = regex.captures(text)?;
                Some(
                    with.iter()
                        .map(|piece| match piece {
                            Piece::Text(t) => t.clone(),
                            Piece::Capture(name) => captures.name(&group_name(name)).map_or("", |m| m.as_str()).to_string(),
                            Piece::Counter(width) => format!("{number:0width$}"),
                        })
                        .collect(),
                )
            }
        }
    }
}

/// Regex group names must be identifiers; template names may be any text.
fn group_name(name: &str) -> String {
    format!("g{}", name.bytes().map(|b| format!("{b:02x}")).collect::<String>())
}

/// The anchored regular expression for a template, and its names.
fn template_regex(pattern: &str) -> (String, Vec<String>) {
    let mut source = String::from("^");
    let mut names = Vec::new();
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '[' => {
                let name: String = chars.by_ref().take_while(|&c| c != ']').collect();
                if names.contains(&name) {
                    // A name used twice: the second one matches any text
                    // (the regex crate has no back-references).
                    source.push_str("(?:.*?)");
                } else {
                    source.push_str(&format!("(?P<{}>.*?)", group_name(&name)));
                    names.push(name);
                }
            }
            '*' => source.push_str(".*?"),
            '?' => source.push('.'),
            c => source.push_str(&regex::escape(&c.to_string())),
        }
    }
    source.push('$');
    (source, names)
}

fn template_pieces(with: &str) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut text = String::new();
    let mut chars = with.chars();
    while let Some(c) = chars.next() {
        if c == '[' {
            let name: String = chars.by_ref().take_while(|&c| c != ']').collect();
            if !text.is_empty() {
                pieces.push(Piece::Text(std::mem::take(&mut text)));
            }
            if !name.is_empty() && name.chars().all(|c| c == '#') {
                pieces.push(Piece::Counter(name.len()));
            } else {
                pieces.push(Piece::Capture(name));
            }
        } else {
            text.push(c);
        }
    }
    if !text.is_empty() {
        pieces.push(Piece::Text(text));
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A target taken after planning is not replaced: the entry stays and
    /// is noted as taken; undo does the same when the old name is taken.
    #[test]
    fn a_name_taken_meanwhile_is_never_replaced() {
        let dir = std::env::temp_dir().join(format!("platzwart-taken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("alt.txt"), "alt").unwrap();
        std::fs::write(dir.join("zwei.txt"), "zwei").unwrap();
        let options = Options { rule: Rule::Replace { find: "alt".into(), with: "neu".into(), case_sensitive: true }, with_path: false };
        let plan = plan(&[dir.join("alt.txt"), dir.join("zwei.txt")], &options).unwrap();
        std::fs::write(dir.join("neu.txt"), "fremd").unwrap();
        let applied = apply(&plan);
        assert_eq!(applied.taken, [(dir.join("alt.txt"), dir.join("neu.txt"))]);
        assert!(applied.errors.is_empty() && applied.moved.is_empty());
        assert_eq!(std::fs::read_to_string(dir.join("neu.txt")).unwrap(), "fremd");
        assert_eq!(std::fs::read_to_string(dir.join("alt.txt")).unwrap(), "alt");

        // Renamed, then something new under the old name: undo leaves both.
        std::fs::remove_file(dir.join("neu.txt")).unwrap();
        let applied = apply(&plan);
        assert_eq!(applied.moved, [(dir.join("alt.txt"), dir.join("neu.txt"))]);
        std::fs::write(dir.join("alt.txt"), "neu da").unwrap();
        let undone = undo(&applied);
        assert_eq!(undone.taken, [(dir.join("neu.txt"), dir.join("alt.txt"))]);
        assert_eq!(std::fs::read_to_string(dir.join("alt.txt")).unwrap(), "neu da");
        assert_eq!(std::fs::read_to_string(dir.join("neu.txt")).unwrap(), "alt");
        // Put there anyway, with a number.
        assert_eq!(place_numbered(&undone.taken), [(dir.join("neu.txt"), dir.join("alt (2).txt"))]);
        assert_eq!(std::fs::read_to_string(dir.join("alt (2).txt")).unwrap(), "alt");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A taken name gets the first free number; a free one stays.
    #[test]
    fn unique_paths() {
        let dir = std::env::temp_dir().join(format!("platzwart-unique-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Ordner")).unwrap();
        std::fs::write(dir.join("bericht.zip"), "").unwrap();
        std::fs::write(dir.join("bericht (2).zip"), "").unwrap();
        assert_eq!(unique_path(&dir.join("frei.txt")), dir.join("frei.txt"));
        assert_eq!(unique_path(&dir.join("bericht.zip")), dir.join("bericht (3).zip"));
        assert_eq!(unique_path(&dir.join("Ordner")), dir.join("Ordner (2)"));
        std::fs::write(dir.join(".gitignore"), "").unwrap();
        assert_eq!(unique_path(&dir.join(".gitignore")), dir.join(".gitignore (2)"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn names(rule: Rule, names: &[&str]) -> Vec<String> {
        let paths: Vec<PathBuf> = names.iter().map(|n| PathBuf::from("/nowhere/dir").join(n)).collect();
        plan(&paths, &Options { rule, with_path: false }).unwrap().into_iter().map(|p| p.new_text).collect()
    }

    #[test]
    fn the_common_beginning() {
        let texts = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let urlaub = texts(&["Urlaub 2024 - 001.jpg", "urlaub 2024 - 002.jpg", "Urlaub 2024 - 010.jpg"]);
        assert_eq!(common_prefix(&urlaub, false), "Urlaub 2024 - 0", "as the first spells it");
        assert_eq!(common_prefix(&urlaub, true), "", "the case counts");
        assert_eq!(common_prefix(&texts(&["Äpfel-1", "äpfel-2"]), false), "Äpfel-");
        assert_eq!(common_prefix(&texts(&["abc", "ab"]), true), "ab", "the shorter one ends it");
        assert_eq!(common_prefix(&texts(&["nur.txt"]), true), "nur.txt");
        assert_eq!(common_prefix(&[], true), "");
        let paths = [PathBuf::from("/r/Fotos/a.jpg"), PathBuf::from("/r/Fotos/b.jpg"), PathBuf::from("/r/Filme/c.mp4")];
        assert_eq!(super::texts(&paths, true), ["Fotos/a.jpg", "Fotos/b.jpg", "Filme/c.mp4"]);
        assert_eq!(common_prefix(&super::texts(&paths, true), true), "F");
        assert_eq!(super::texts(&paths, false), ["a.jpg", "b.jpg", "c.mp4"]);
    }

    #[test]
    fn replace_text() {
        let rule = Rule::Replace { find: "IMG".into(), with: "Foto".into(), case_sensitive: false };
        assert_eq!(names(rule, &["IMG_1.jpg", "img_2.jpg", "x.jpg"]), ["Foto_1.jpg", "Foto_2.jpg", "x.jpg"]);
    }

    #[test]
    fn template_swaps_parts() {
        let rule = Rule::Template { pattern: "[A] - [B].mp3".into(), with: "[B] - [A].mp3".into(), case_sensitive: false };
        assert_eq!(names(rule, &["Artist - Title.mp3", "nothing.txt"]), ["Title - Artist.mp3", "nothing.txt"]);
    }

    #[test]
    fn template_with_counter_and_wildcards() {
        let rule = Rule::Template { pattern: "IMG_*.[ext]".into(), with: "Urlaub [##].[ext]".into(), case_sensitive: true };
        assert_eq!(names(rule, &["IMG_4711.jpg", "IMG_4712.png"]), ["Urlaub 01.jpg", "Urlaub 02.png"]);
    }

    #[test]
    fn template_rejects_unknown_names() {
        let rule = Rule::Template { pattern: "[A]".into(), with: "[B]".into(), case_sensitive: true };
        let paths = [PathBuf::from("/x/a")];
        assert_eq!(plan(&paths, &Options { rule, with_path: false }), Err(RuleError::UnknownName("B".into())));
    }

    #[test]
    fn regex_groups() {
        let rule = Rule::Regex { pattern: r"(\d+)-(\d+)".into(), with: "$2-$1".into(), case_sensitive: true };
        assert_eq!(names(rule, &["12-34.txt"]), ["34-12.txt"]);
    }

    #[test]
    fn conflicts_and_invalid_names() {
        let rule = Rule::Replace { find: "a".into(), with: "b".into(), case_sensitive: true };
        let paths: Vec<PathBuf> = ["a.txt", "b.txt"].iter().map(|n| PathBuf::from("/nowhere").join(n)).collect();
        let planned = plan(&paths, &Options { rule, with_path: false }).unwrap();
        // a.txt → b.txt while b.txt stays: both targets are "b.txt".
        assert_eq!(planned[0].status, Status::Conflict);
        let rule = Rule::Replace { find: "a".into(), with: "?".into(), case_sensitive: true };
        let planned = plan(&paths[..1], &Options { rule, with_path: false }).unwrap();
        assert_eq!(planned[0].status, Status::Invalid);
    }

    /// Undoing a move across drives: no renaming takes the entry back, so
    /// it stays where it is – no temporary name left – and is left to a
    /// move that copies. Those on the same drive go back as ever.
    #[test]
    fn back_across_drives_is_left_to_a_move_that_copies() {
        // What Windows says to a rename across drives.
        #[cfg(windows)]
        assert_eq!(std::io::Error::from_raw_os_error(17).kind(), std::io::ErrorKind::CrossesDevices);
        let dir = sandbox("drives");
        let (c, d) = (dir.join("C"), dir.join("D"));
        std::fs::create_dir_all(&c).unwrap();
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.txt"), "a").unwrap();
        std::fs::write(d.join("b.txt"), "b").unwrap();
        // "D" is another drive: renaming in or out of it does not go.
        let rename = |from: &Path, to: &Path| {
            if from.starts_with(&d) == to.starts_with(&d) {
                platzwart_shell::rename_no_replace(from, to)
            } else {
                Err(std::io::Error::from(std::io::ErrorKind::CrossesDevices))
            }
        };
        let back = [(d.join("a.txt"), c.join("a.txt")), (d.join("b.txt"), d.join("alt/b.txt"))];
        let undone = move_all_with(&back, &rename);
        assert_eq!(undone.elsewhere, [back[0].clone()]);
        assert_eq!(undone.moved, [back[1].clone()]);
        assert!(undone.errors.is_empty() && undone.taken.is_empty());
        // Sorted: only NTFS lists by name.
        let mut names: Vec<_> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, ["a.txt", "alt"], "where it was, nothing else");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One entry's name: no drive, no stream, no folder, nothing Windows
    /// refuses.
    #[test]
    fn names_for_one_entry() {
        for good in ["notiz.txt", "Bericht 2024 (final).docx", ".gitignore", "ü€"] {
            assert!(super::valid_name(good), "{good}");
        }
        for bad in ["", ".", "..", "c:notiz.txt", "a:b", "a/b", r"a\b", "a?", "a.", "a ", "a\tb"] {
            assert!(!super::valid_name(bad), "{bad:?}");
        }
    }

    /// A fresh folder for a test that touches the disk.
    fn sandbox(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("platzwart-rename-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Entries on two drives have no common folder: with the path, each
    /// counts from its own drive and stays on it – never a target relative
    /// to the current folder.
    #[cfg(windows)]
    #[test]
    fn with_the_path_across_drives() {
        let paths = vec![PathBuf::from(r"C:\Users\A\alt.txt"), PathBuf::from(r"D:\Daten\alt\b.txt")];
        assert_eq!(common_root(&paths), PathBuf::new());
        let rule = Rule::Replace { find: "alt".into(), with: "neu".into(), case_sensitive: true };
        let planned = plan(&paths, &Options { rule, with_path: true }).unwrap();
        assert_eq!(planned[0].old_text, "Users/A/alt.txt");
        assert_eq!(planned[0].to, PathBuf::from(r"C:\Users\A\neu.txt"));
        assert_eq!(planned[1].old_text, "Daten/alt/b.txt");
        assert_eq!(planned[1].to, PathBuf::from(r"D:\Daten\neu\b.txt"));
        assert!(planned.iter().all(|p| p.to.is_absolute()));

        // Shares of one server are different drives too.
        let shares = vec![PathBuf::from(r"\\nas\a\alt.txt"), PathBuf::from(r"\\nas\b\alt.txt")];
        let rule = Rule::Replace { find: "alt".into(), with: "neu".into(), case_sensitive: true };
        let planned = plan(&shares, &Options { rule, with_path: true }).unwrap();
        assert_eq!(planned[0].to, PathBuf::from(r"\\nas\a\neu.txt"));
        assert_eq!(planned[1].to, PathBuf::from(r"\\nas\b\neu.txt"));
    }

    #[test]
    fn swap_move_into_folders_clean_up_and_undo() {
        let dir = sandbox("apply");
        std::fs::create_dir_all(dir.join("Fotos/2023")).unwrap();
        std::fs::write(dir.join("Fotos/2023/a.jpg"), "a").unwrap();
        std::fs::write(dir.join("Fotos/b.jpg"), "b").unwrap();
        let paths = vec![dir.join("Fotos/2023/a.jpg"), dir.join("Fotos/b.jpg")];

        // With the path: "2023/a.jpg" → "2023-a.jpg" moves it up and empties 2023.
        let rule = Rule::Template { pattern: "[Y]/[N]".into(), with: "[Y]-[N]".into(), case_sensitive: true };
        let planned = plan(&paths, &Options { rule, with_path: true }).unwrap();
        assert_eq!(planned[0].new_text, "2023-a.jpg");
        assert_eq!(planned[1].status, Status::Unchanged);
        let applied = apply(&planned);
        assert!(applied.errors.is_empty(), "{:?}", applied.errors);
        assert!(dir.join("Fotos/2023-a.jpg").exists());
        assert!(!dir.join("Fotos/2023").exists(), "the empty folder is removed");
        assert_eq!(applied.removed_dirs, [dir.join("Fotos/2023")]);

        let undone = undo(&applied);
        assert!(undone.errors.is_empty(), "{:?}", undone.errors);
        assert_eq!(std::fs::read_to_string(dir.join("Fotos/2023/a.jpg")).unwrap(), "a");

        // A swap of two names.
        std::fs::write(dir.join("x.txt"), "x").unwrap();
        std::fs::write(dir.join("y.txt"), "y").unwrap();
        let swap = vec![
            Planned { from: dir.join("x.txt"), to: dir.join("y.txt"), old_text: String::new(), new_text: String::new(), status: Status::Rename },
            Planned { from: dir.join("y.txt"), to: dir.join("x.txt"), old_text: String::new(), new_text: String::new(), status: Status::Rename },
        ];
        let applied = apply(&swap);
        assert!(applied.errors.is_empty());
        assert_eq!(std::fs::read_to_string(dir.join("x.txt")).unwrap(), "y");

        // Into a new folder, undone again.
        let rule = Rule::Template { pattern: "[N].txt".into(), with: "neu/[N].txt".into(), case_sensitive: true };
        let planned = plan(&[dir.join("x.txt")], &Options { rule, with_path: false }).unwrap();
        let applied = apply(&planned);
        assert!(dir.join("neu/x.txt").exists());
        assert_eq!(applied.created_dirs, [dir.join("neu")]);
        undo(&applied);
        assert!(dir.join("x.txt").exists() && !dir.join("neu").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
