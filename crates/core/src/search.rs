//! Search by name (in the scanned tree, instant) and by content (reads the
//! files, in the background), with exclusions. [`chips`] reads what the
//! search field takes as more than text (`*.pdf`, `src/`, `@code`, `&1`).

pub mod chips;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use rayon::prelude::*;
use regex::{Regex, RegexBuilder, bytes};

use crate::content_cache::{Cached, ContentCache};
use crate::tree::{Change, NodeId, NodeKind, TreeView};

/// What the user asked for.
#[derive(Clone, Debug, Default)]
pub struct SearchOptions {
    /// Search terms; an entry matches if any term matches. Empty lines are ignored.
    pub terms: Vec<String>,
    /// Terms are regular expressions. Otherwise they are plain text, and in
    /// name searches `*` and `?` are wildcards over the whole name.
    pub regex: bool,
    /// Letters must match in case.
    pub case_sensitive: bool,
    /// Terms only match at word boundaries.
    pub whole_word: bool,
    /// Search file contents instead of names.
    pub contents: bool,
    /// Only files with one of these extensions (without the dot; `*` and `?`
    /// allowed). Empty: any. Works with or without terms.
    pub extensions: Vec<String>,
    /// Only entries somewhere inside a folder of one of these names (`*` and
    /// `?` allowed). Empty: anywhere.
    pub folders: Vec<String>,
}

/// Built-in groups of file types for the search: a short code (typed as
/// `@code`) and the extensions.
pub const TYPE_GROUPS: &[(&str, &[&str])] = &[
    (
        "code",
        &[
            "h", "hh", "hpp", "hxx", "c", "cc", "cpp", "cxx", "cs", "js", "mjs", "cjs", "jsx", "ts", "tsx", "py", "rs", "java",
            "kt", "kts", "go", "rb", "php", "swift", "m", "mm", "lua", "sh", "ps1", "sql", "scala", "dart", "vue", "svelte",
        ],
    ),
    ("doc", &["pdf", "doc", "docx", "odt", "rtf", "txt", "md"]),
    ("sheet", &["xls", "xlsx", "ods", "csv"]),
    ("img", &["jpg", "jpeg", "png", "gif", "bmp", "webp", "svg", "heic", "tif", "tiff", "ico", "raw", "cr2", "nef", "dng"]),
    ("video", &["mp4", "mkv", "mov", "avi", "wmv", "webm", "m4v", "mpg", "mpeg"]),
    ("audio", &["mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "wma"]),
    ("zip", &["zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "zst"]),
    ("exe", &["exe", "msi", "dll", "bat", "cmd", "com"]),
];

/// Earlier, longer codes, still understood (saved groups and exclusions
/// may hold them).
const OLD_GROUP_CODES: &[(&str, &str)] = &[
    ("documents", "doc"),
    ("spreadsheets", "sheet"),
    ("images", "img"),
    ("videos", "video"),
    ("music", "audio"),
    ("archives", "zip"),
    ("programs", "exe"),
];

/// The built-in group with this code (or an earlier one), any case.
pub fn type_group_code(code: &str) -> Option<&'static str> {
    let code = code.to_lowercase();
    let old = OLD_GROUP_CODES.iter().find(|(old, _)| *old == code).map(|(_, new)| *new);
    TYPE_GROUPS.iter().map(|(key, _)| *key).find(|key| *key == code || Some(*key) == old)
}

/// The extensions of the built-in group `key`.
pub fn type_group(key: &str) -> Option<&'static [&'static str]> {
    TYPE_GROUPS.iter().find(|(k, _)| *k == key).map(|(_, extensions)| *extensions)
}

/// What to leave out of the views, the search and archives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Exclusions {
    /// Folder names, `*` and `?` allowed (`node_modules`, `.git`, `build*`).
    /// An excluded folder hides everything below it.
    pub folders: Vec<String>,
    /// File names, `*` and `?` allowed (`Thumbs.db`, `*.bak`, `~$*`).
    pub files: Vec<String>,
    /// File extensions without dot (`tmp`, `log`).
    pub extensions: Vec<String>,
    /// Files smaller than this are left out.
    pub min_size: Option<u64>,
    /// Files larger than this are left out.
    pub max_size: Option<u64>,
    /// Entries left out one by one (the files on lists): by node, so valid
    /// for the tree they were found in only.
    pub nodes: Arc<BTreeSet<NodeId>>,
}

/// The kind of a typed exclusion, see [`Exclusions::classify`].
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExclusionKind {
    Folder,
    File,
    Extension,
}

/// Folder names everyone recognizes; typed without a trailing slash they
/// still mean the folder.
const KNOWN_FOLDERS: &[&str] = &[
    "node_modules", ".git", ".svn", ".hg", ".vs", ".vscode", ".idea", ".cache", "target", "bin",
    "obj", "build", "dist", "__pycache__", ".venv", "venv", ".gradle", ".next",
];

impl Exclusions {
    /// Leaves nothing out.
    pub fn is_empty(&self) -> bool {
        self.folders.is_empty()
            && self.files.is_empty()
            && self.extensions.is_empty()
            && self.min_size.is_none()
            && self.max_size.is_none()
            && self.nodes.is_empty()
    }

    /// Guess what typed text means and normalize it:
    /// `name/` is a folder, `*.log` or `.log` an extension, `name.txt` or a
    /// pattern a file, a well-known folder name (`node_modules`, `.git`) a
    /// folder, any other plain name a folder. A whole path (`C:\Daten\Cache`)
    /// is one folder or file, as its last part says.
    pub fn classify(text: &str) -> Option<(ExclusionKind, String)> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        if let Some(folder) = text.strip_suffix(['/', '\\']) {
            let folder = folder.trim_end_matches(['/', '\\']);
            return (!folder.is_empty()).then(|| (ExclusionKind::Folder, folder.to_string()));
        }
        // A whole path: its last part says what it is.
        let name = if is_path(text) { text.rsplit(['/', '\\']).next().unwrap_or(text) } else { text };
        if KNOWN_FOLDERS.contains(&name.to_lowercase().as_str()) {
            return Some((ExclusionKind::Folder, text.to_string()));
        }
        let ext = text.strip_prefix("*.").or_else(|| text.strip_prefix('.')).filter(|_| !is_path(text));
        if let Some(ext) = ext
            && !ext.is_empty()
            && !ext.contains(['.', '*', '?'])
        {
            return Some((ExclusionKind::Extension, ext.to_lowercase()));
        }
        if name.contains(['.', '*', '?']) {
            return Some((ExclusionKind::File, text.to_string()));
        }
        Some((ExclusionKind::Folder, text.to_string()))
    }

    /// Add a classified entry, ignoring duplicates.
    pub fn add(&mut self, kind: ExclusionKind, value: String) {
        let list = match kind {
            ExclusionKind::Folder => &mut self.folders,
            ExclusionKind::File => &mut self.files,
            ExclusionKind::Extension => &mut self.extensions,
        };
        if !list.iter().any(|v| v.eq_ignore_ascii_case(&value)) {
            list.push(value);
        }
    }

    /// Whether to leave this entry out. For many checks, use
    /// [`Self::matcher`] once instead.
    pub fn excludes(&self, name: &str, is_dir: bool, size: u64) -> bool {
        self.matcher().excludes(name, is_dir, size)
    }

    /// The same for an entry of the tree: also those left out one by one.
    pub fn excludes_node(&self, id: NodeId, name: &str, is_dir: bool, size: u64) -> bool {
        self.nodes.contains(&id) || self.excludes(name, is_dir, size)
    }

    /// The exclusions prepared for checking many entries quickly.
    pub fn matcher(&self) -> ExclusionMatcher {
        // A folder or file given by its whole path: only that one (see
        // `ExclusionMatcher::excludes_file_path`).
        let (folder_paths, folders): (Vec<String>, Vec<String>) = self.folders.iter().cloned().partition(|f| is_path(f));
        let (file_paths, files): (Vec<String>, Vec<String>) = self.files.iter().cloned().partition(|f| is_path(f));
        let slashed = |paths: Vec<String>| paths.iter().map(|p| slashed(p).trim_end_matches('/').to_string()).collect::<Vec<_>>();
        let (folder_paths, file_paths) = (NamePatterns::new(&slashed(folder_paths)), NamePatterns::new(&slashed(file_paths)));
        ExclusionMatcher {
            folders: NamePatterns::new(&folders),
            files: NamePatterns::new(&files),
            folder_tails: folder_paths.tails(),
            file_tails: file_paths.tails(),
            folder_paths,
            file_paths,
            extensions: self.extensions.iter().map(|e| e.to_lowercase()).collect(),
            min_size: self.min_size,
            max_size: self.max_size,
            nodes: self.nodes.clone(),
        }
    }
}

/// Names compared without case; exact ones without allocating.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct NamePatterns {
    exact: Vec<String>,
    globs: Vec<Vec<char>>,
}

impl NamePatterns {
    fn new(patterns: &[String]) -> Self {
        let mut this = Self::default();
        for pattern in patterns {
            let lower = pattern.to_lowercase();
            if lower.contains(['*', '?']) {
                this.globs.push(lower.chars().collect());
            } else {
                this.exact.push(lower);
            }
        }
        this
    }

    fn is_empty(&self) -> bool {
        self.exact.is_empty() && self.globs.is_empty()
    }

    fn matches(&self, name: &str) -> bool {
        if self.exact.iter().any(|n| eq_ignore_case(n, name)) {
            return true;
        }
        if self.globs.is_empty() {
            return false;
        }
        let lower: Vec<char> = name.chars().flat_map(char::to_lowercase).collect();
        self.globs.iter().any(|pattern| glob_match(pattern, &lower))
    }

    /// The same for whole paths (`/` between the parts): a wildcard stands
    /// for a part or some of it, never for several.
    fn matches_path(&self, path: &str) -> bool {
        if self.exact.iter().any(|n| eq_ignore_case(n, path)) {
            return true;
        }
        if self.globs.is_empty() {
            return false;
        }
        let lower: Vec<char> = path.chars().flat_map(char::to_lowercase).collect();
        self.globs.iter().any(|pattern| {
            let (mut wanted, mut parts) = (pattern.split(|&c| c == '/'), lower.split(|&c| c == '/'));
            loop {
                match (wanted.next(), parts.next()) {
                    (Some(wanted), Some(part)) if glob_match(wanted, part) => {}
                    (None, None) => return true,
                    _ => return false,
                }
            }
        })
    }

    /// The last part of each path: an entry named otherwise is none of them.
    fn tails(&self) -> Self {
        let tail = |path: &[char]| path[path.iter().rposition(|&c| c == '/').map_or(0, |i| i + 1)..].to_vec();
        Self {
            exact: self.exact.iter().map(|path| path.rsplit('/').next().unwrap_or(path).to_string()).collect(),
            globs: self.globs.iter().map(|path| tail(path)).collect(),
        }
    }
}

/// [`Exclusions`] prepared for checking millions of entries: no allocation
/// per entry unless a wildcard pattern or a non-ASCII name needs it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExclusionMatcher {
    folders: NamePatterns,
    files: NamePatterns,
    /// Folders and files given by their whole paths (`/` between the parts).
    folder_paths: NamePatterns,
    file_paths: NamePatterns,
    /// The last parts of those paths: only an entry named so needs its path.
    folder_tails: NamePatterns,
    file_tails: NamePatterns,
    extensions: Vec<String>,
    min_size: Option<u64>,
    max_size: Option<u64>,
    nodes: Arc<BTreeSet<NodeId>>,
}

impl ExclusionMatcher {
    /// Leaves nothing out.
    pub fn is_empty(&self) -> bool {
        self.folders.is_empty()
            && self.files.is_empty()
            && self.folder_paths.is_empty()
            && self.file_paths.is_empty()
            && self.extensions.is_empty()
            && self.min_size.is_none()
            && self.max_size.is_none()
            && self.nodes.is_empty()
    }

    /// [`Self::excludes`] for an entry of the tree: also those left out one by one.
    pub fn excludes_node(&self, id: NodeId, name: &str, is_dir: bool, size: u64) -> bool {
        (!self.nodes.is_empty() && self.nodes.contains(&id)) || self.excludes(name, is_dir, size)
    }

    /// Whether to leave this entry out: folders by folder name, files by
    /// file name, extension and size.
    pub fn excludes(&self, name: &str, is_dir: bool, size: u64) -> bool {
        if is_dir {
            return self.folders.matches(name);
        }
        self.excludes_file_name(name) || self.excludes_size(size)
    }

    /// [`Self::excludes`], and by the whole path where folders or files are
    /// given so: `path` is asked for only where the entry's name is the
    /// last part of one of them (rarely, so a tree's many entries need no
    /// path each).
    pub fn excludes_at(&self, name: &str, is_dir: bool, size: u64, path: impl FnOnce() -> std::path::PathBuf) -> bool {
        self.excludes(name, is_dir, size) || (self.wants_path(name, is_dir) && self.excludes_path(&path(), is_dir))
    }

    /// [`Self::excludes_at`] for an entry of the tree: also those left out
    /// one by one.
    pub fn excludes_node_at(&self, id: NodeId, name: &str, is_dir: bool, size: u64, path: impl FnOnce() -> std::path::PathBuf) -> bool {
        (!self.nodes.is_empty() && self.nodes.contains(&id)) || self.excludes_at(name, is_dir, size, path)
    }

    /// Folders or files are given by their whole paths.
    pub fn has_paths(&self) -> bool {
        !self.folder_paths.is_empty() || !self.file_paths.is_empty()
    }

    /// Whether an entry named `name` may be one given by its whole path:
    /// only then does [`Self::excludes_at`] need its path.
    pub fn wants_path(&self, name: &str, is_dir: bool) -> bool {
        let tails = if is_dir { &self.folder_tails } else { &self.file_tails };
        !tails.is_empty() && tails.matches(name)
    }

    /// The folder or file at `path` is one given by its whole path.
    fn excludes_path(&self, path: &std::path::Path, is_dir: bool) -> bool {
        let paths = if is_dir { &self.folder_paths } else { &self.file_paths };
        paths.matches_path(slashed(&path.to_string_lossy()).trim_end_matches('/'))
    }

    /// Whether to leave out the file at `path`: by the folders on the way
    /// to it (their names, or their paths where given so), by its name
    /// and extension (or its path), and by its size where it is known.
    /// Paths compare without case, `\` and `/` alike.
    pub fn excludes_file_path(&self, path: &std::path::Path, size: Option<u64>) -> bool {
        let mut names = path.components().filter_map(|part| match part {
            std::path::Component::Normal(name) => Some(name.to_string_lossy()),
            _ => None,
        });
        let Some(name) = names.next_back() else { return false };
        (!self.folders.is_empty() && names.any(|folder| self.folders.matches(&folder)))
            || self.excludes_file_name(&name)
            || size.is_some_and(|size| self.excludes_size(size))
            || (!self.file_paths.is_empty() && self.excludes_path(path, false))
            || (!self.folder_paths.is_empty() && path.ancestors().skip(1).any(|folder| self.excludes_path(folder, true)))
    }

    /// A file left out by its name or extension.
    fn excludes_file_name(&self, name: &str) -> bool {
        if self.files.matches(name) {
            return true;
        }
        !self.extensions.is_empty()
            && name.rsplit_once('.').is_some_and(|(stem, ext)| !stem.is_empty() && self.extensions.iter().any(|e| eq_ignore_case(e, ext)))
    }

    /// A file left out by its size.
    fn excludes_size(&self, size: u64) -> bool {
        self.min_size.is_some_and(|min| size < min) || self.max_size.is_some_and(|max| size > max)
    }
}

/// Whether an exclusion is a whole path rather than a name.
fn is_path(text: &str) -> bool {
    text.contains(['/', '\\'])
}

/// A path with `/` between its parts.
fn slashed(path: &str) -> String {
    path.replace('\\', "/")
}

/// `lower` (already lower case) equals `text` ignoring case.
fn eq_ignore_case(lower: &str, text: &str) -> bool {
    if text.is_ascii() {
        lower.len() == text.len() && lower.eq_ignore_ascii_case(text)
    } else {
        text.to_lowercase() == lower
    }
}

/// Compiled [`SearchOptions`].
#[derive(Clone, Debug)]
pub struct Query {
    /// `None` without terms: every name matches.
    names: Option<Regex>,
    contents: Option<bytes::Regex>,
    extensions: NamePatterns,
    folders: NamePatterns,
    /// What it was compiled from.
    pub options: SearchOptions,
}

impl Query {
    /// Returns a readable message if a regular expression is invalid, or
    /// `Ok(None)` if there is nothing to search for.
    pub fn new(options: &SearchOptions) -> Result<Option<Self>, String> {
        let terms: Vec<&str> = options.terms.iter().map(|t| t.trim()).filter(|t| !t.is_empty()).collect();
        let extensions = NamePatterns::new(&options.extensions);
        let folders = NamePatterns::new(&options.folders);
        if terms.is_empty() {
            if extensions.is_empty() && folders.is_empty() {
                return Ok(None);
            }
            return Ok(Some(Self { names: None, contents: None, extensions, folders, options: options.clone() }));
        }
        let name_terms: Vec<String> = terms.iter().map(|t| name_term(t, options)).collect();
        let content_terms: Vec<String> = terms.iter().map(|t| content_term(t, options)).collect();
        let names = RegexBuilder::new(&format!("(?:{})", name_terms.join(")|(?:")))
            .case_insensitive(!options.case_sensitive)
            .build()
            .map_err(|e| e.to_string())?;
        let contents = bytes::RegexBuilder::new(&format!("(?:{})", content_terms.join(")|(?:")))
            .case_insensitive(!options.case_sensitive)
            .unicode(true)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Some(Self { names: Some(names), contents: Some(contents), extensions, folders, options: options.clone() }))
    }

    /// Whether there are terms (else only extensions and folders filter).
    pub fn has_terms(&self) -> bool {
        self.names.is_some()
    }

    /// Whether `name` matches a term; without terms every name does.
    pub fn matches_name(&self, name: &str) -> bool {
        self.names.as_ref().is_none_or(|names| names.is_match(name))
    }

    /// Whether `bytes` contain a match of a term; without terms any do.
    pub fn matches_bytes(&self, bytes: &[u8]) -> bool {
        self.contents.as_ref().is_none_or(|contents| contents.is_match(bytes))
    }

    /// The extension filter: with one, only files with a listed extension –
    /// of one part or more (`tar.gz` for `Fotos.tar.gz`), with a name
    /// before it.
    fn type_ok(&self, name: &str, is_dir: bool) -> bool {
        if self.extensions.is_empty() {
            return true;
        }
        !is_dir && name.match_indices('.').any(|(at, _)| at > 0 && self.extensions.matches(&name[at + 1..]))
    }

    /// Whether a folder of this name lets what is inside it through.
    fn opens(&self, folder: &str) -> bool {
        self.folders.matches(folder)
    }

    /// For content searches: whether a file at `path` passes the extension
    /// and folder filters.
    pub fn accepts_path(&self, path: &std::path::Path) -> bool {
        let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
        self.type_ok(&name, false)
            && (self.folders.is_empty()
                || path.parent().is_some_and(|p| p.components().any(|c| self.opens(&c.as_os_str().to_string_lossy()))))
    }
}

/// As a whole word: no letter or digit right before or after it. (`\b`
/// would want one inside: `C#`, `C++` and `.NET` never matched.)
fn word(pattern: String, options: &SearchOptions) -> String {
    if options.whole_word { format!(r"\b{{start-half}}(?:{pattern})\b{{end-half}}") } else { pattern }
}

fn name_term(term: &str, options: &SearchOptions) -> String {
    if options.regex {
        return word(term.to_string(), options);
    }
    if term.contains(['*', '?']) {
        // Wildcards match the whole name.
        let mut pattern = String::from("^");
        for c in term.chars() {
            match c {
                '*' => pattern.push_str(".*"),
                '?' => pattern.push('.'),
                c => pattern.push_str(&regex::escape(&c.to_string())),
            }
        }
        pattern.push('$');
        return pattern;
    }
    word(regex::escape(term), options)
}

fn content_term(term: &str, options: &SearchOptions) -> String {
    if options.regex { word(term.to_string(), options) } else { word(regex::escape(term), options) }
}

/// Wildcard match over whole strings: `*` any run, `?` one character.
fn glob_match(pattern: &[char], text: &[char]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((sp, st)) = star {
            p = sp + 1;
            t = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// Entries below `under` whose name matches, in tree order, at most `limit`.
/// Excluded entries (and everything below excluded folders) are skipped.
pub fn find_by_name(
    tree: &TreeView,
    under: NodeId,
    query: &Query,
    exclusions: &Exclusions,
    limit: usize,
) -> Vec<NodeId> {
    find_with(tree, under, query, &exclusions.matcher(), limit)
}

/// [`find_by_name`] with the exclusions prepared.
fn find_with(tree: &TreeView, under: NodeId, query: &Query, exclusions: &ExclusionMatcher, limit: usize) -> Vec<NodeId> {
    let mut hits = Vec::new();
    // Inside a folder the folder filter lets through (or there is none)?
    let inside_at_start =
        query.folders.is_empty() || tree.ancestors_and_self(under).any(|a| query.opens(tree.name(a)));
    let mut stack: Vec<(NodeId, bool)> = tree.live_children(under).map(|c| (c, inside_at_start)).collect();
    stack.reverse();
    while let Some((id, inside)) = stack.pop() {
        let node = tree.node(id);
        let name = tree.name(id);
        if exclusions.excludes_node_at(id, name, node.is_dir(), node.size, || tree.path(id)) {
            continue;
        }
        // Without terms only files are matches (all PDFs, everything in "src").
        let wanted = if query.has_terms() { query.matches_name(name) } else { !node.is_dir() };
        if inside && wanted && query.type_ok(name, node.is_dir()) {
            hits.push(id);
            if hits.len() >= limit {
                break;
            }
        }
        if node.is_dir() {
            let inside = inside || query.opens(name);
            let start = stack.len();
            stack.extend(tree.live_children(id).map(|c| (c, inside)));
            stack[start..].reverse();
        }
    }
    hits
}

/// [`find_by_name`] kept up to date: `hits` were found below `under`
/// before `changes` (see [`TreeView::changes_since`]); what the changes did
/// to them is put right without looking at the rest of the tree. The same
/// matches as finding them anew, sorted by node.
pub fn update_by_name(
    tree: &TreeView,
    under: NodeId,
    query: &Query,
    exclusions: &Exclusions,
    hits: &[NodeId],
    changes: &[Change],
) -> Vec<NodeId> {
    use std::collections::HashSet;
    let exclusions = &exclusions.matcher();
    // Moved to a new row with its folder listed again: what lies below it follows.
    let under = tree.moved(under).unwrap_or(under);
    let below_under = |id: NodeId| id != under && tree.ancestors_and_self(id).any(|a| a == under);
    // Folders whose entries changed, entries renamed (still there, below
    // `under`).
    let mut changed: HashSet<NodeId> = HashSet::new();
    let mut renamed: HashSet<NodeId> = HashSet::new();
    for &change in changes {
        // Where it is now: it may have moved since, with its folder.
        match change {
            Change::Entries(dir) => {
                let dir = tree.moved(dir).unwrap_or(dir);
                if dir == under || below_under(dir) {
                    changed.insert(dir);
                }
            }
            Change::Renamed(id) => {
                let id = tree.moved(id).unwrap_or(id);
                if below_under(id) {
                    renamed.insert(id);
                }
            }
        }
    }
    let renamed_dirs: HashSet<NodeId> = renamed.iter().copied().filter(|&r| tree.node(r).is_dir()).collect();
    // What is still there and not looked at again below. (Entries move to
    // new rows only with their folder listed again: they are looked at
    // with it.)
    let mut found: Vec<NodeId> = hits
        .iter()
        .copied()
        .filter(|&h| {
            let node = tree.node(h);
            !changed.contains(&node.parent)
                && !renamed.contains(&h)
                && tree.ancestors_and_self(h).all(|a| {
                    let a_node = tree.node(a);
                    !a_node.removed && !a_node.hidden && (a == h || !renamed_dirs.contains(&a))
                })
        })
        .collect();

    // Whether the way from `under` down to `id` is free of exclusions, and
    // whether the folder filter lets through what lies in `id`.
    let reachable = |id: NodeId| {
        tree.ancestors_and_self(id).take_while(|&a| a != under).all(|a| {
            let node = tree.node(a);
            !node.removed && !node.hidden && !exclusions.excludes_node_at(a, tree.name(a), node.is_dir(), node.size, || tree.path(a))
        })
    };
    let inside = |dir: NodeId| query.folders.is_empty() || tree.ancestors_and_self(dir).any(|a| query.opens(tree.name(a)));
    let matches = |id: NodeId, inside: bool| {
        let node = tree.node(id);
        let name = tree.name(id);
        let wanted = if query.has_terms() { query.matches_name(name) } else { !node.is_dir() };
        inside
            && wanted
            && query.type_ok(name, node.is_dir())
            && !exclusions.excludes_node_at(id, name, node.is_dir(), node.size, || tree.path(id))
    };
    // The entries of each folder that changed, looked at again.
    for &dir in &changed {
        if tree.node(dir).removed || !reachable(dir) {
            continue;
        }
        let inside = inside(dir);
        found.extend(tree.live_children(dir).filter(|&c| matches(c, inside)));
    }
    // Each entry renamed – a folder with all it holds: its name may let the
    // folder filter or the exclusions through differently now.
    for &id in &renamed {
        let parent = tree.node(id).parent;
        if changed.contains(&parent) || !reachable(id) {
            continue; // Looked at with its folder, or not there to find.
        }
        if matches(id, inside(parent)) {
            found.push(id);
        }
        if tree.node(id).is_dir() {
            found.extend(find_with(tree, id, query, exclusions, usize::MAX));
        }
    }
    found.sort_unstable();
    found.dedup();
    found
}

/// Files below `under`, with their paths, minus exclusions. Input for
/// [`search_contents`] and for archiving.
pub fn files_below(tree: &TreeView, under: NodeId, exclusions: &Exclusions) -> Vec<(NodeId, PathBuf)> {
    let exclusions = exclusions.matcher();
    let mut files = Vec::new();
    let mut stack = vec![(under, tree.path(under))];
    while let Some((id, path)) = stack.pop() {
        for child in tree.live_children(id) {
            let node = tree.node(child);
            let name = tree.name(child);
            let child_path = path.join(name);
            if exclusions.excludes_node_at(child, name, node.is_dir(), node.size, || child_path.clone()) {
                continue;
            }
            match node.kind {
                NodeKind::Dir => stack.push((child, child_path)),
                NodeKind::File => files.push((child, child_path)),
                NodeKind::Link => {}
            }
        }
    }
    files
}

/// Every hit plus all folders on the way to it: what a tree filtered to the
/// hits shows.
pub fn with_ancestors(tree: &TreeView, hits: &[NodeId]) -> std::collections::HashSet<NodeId> {
    let mut visible = std::collections::HashSet::with_capacity(hits.len() * 2);
    for &hit in hits {
        for ancestor in tree.ancestors_and_self(hit) {
            if !visible.insert(ancestor) {
                break; // The rest of the chain is already in.
            }
        }
    }
    visible
}

/// What of a folder's content is among the matches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Matched {
    /// Files of the matches below the folder.
    pub files: u64,
    /// What those files take, in bytes.
    pub bytes: u64,
    /// What they take on the drive.
    pub allocated: u64,
}

/// For each folder that holds matches (and each matching folder): how many
/// files and bytes of the matches lie below it. A matching folder counts
/// whole, with everything inside it.
pub fn matched_below(tree: &TreeView, hits: &[NodeId]) -> std::collections::HashMap<NodeId, Matched> {
    let folders: std::collections::HashSet<NodeId> = hits.iter().copied().filter(|&h| tree.node(h).is_dir()).collect();
    let mut matched: std::collections::HashMap<NodeId, Matched> = std::collections::HashMap::new();
    let whole = |id: NodeId| {
        let node = tree.node(id);
        match node.kind {
            NodeKind::Dir => Matched { files: node.files, bytes: node.size, allocated: node.allocated },
            NodeKind::File => Matched { files: 1, bytes: node.size, allocated: node.allocated },
            NodeKind::Link => Matched::default(),
        }
    };
    for &hit in hits {
        let chain: Vec<NodeId> = tree.ancestors_and_self(hit).collect();
        // Inside a matching folder: that one counted it, what lies between counts whole.
        if let Some(at) = chain.iter().skip(1).position(|a| folders.contains(a)) {
            for &id in &chain[..=at] {
                if tree.node(id).is_dir() {
                    matched.entry(id).or_insert_with(|| whole(id));
                }
            }
            continue;
        }
        let add = whole(hit);
        let start = usize::from(!tree.node(hit).is_dir());
        for &id in &chain[start..] {
            let entry = matched.entry(id).or_default();
            entry.files += add.files;
            entry.bytes += add.bytes;
            entry.allocated += add.allocated;
        }
    }
    matched
}

/// Files larger than this are not searched.
pub const MAX_CONTENT_SIZE: u64 = 64 * 1024 * 1024;

/// A running content search. Its [`Control`](platzwart_shell::Control) pauses
/// and stops it (between files); dropping it stops it too.
pub struct ContentSearch {
    hits: Receiver<NodeId>,
    control: Arc<platzwart_shell::Control>,
    searched: Arc<AtomicU64>,
    from_memory: Arc<AtomicU64>,
    total: usize,
    done: bool,
}

impl ContentSearch {
    /// Files read so far, and files to read in total.
    pub fn progress(&self) -> (u64, usize) {
        (self.searched.load(Ordering::Relaxed), self.total)
    }

    /// Pauses, resumes and stops the reading.
    pub fn control(&self) -> &Arc<platzwart_shell::Control> {
        &self.control
    }

    /// Files read from the content cache instead of the disk so far.
    pub fn from_memory(&self) -> u64 {
        self.from_memory.load(Ordering::Relaxed)
    }

    /// Move new hits into `out`. Returns true once the search is finished.
    pub fn drain(&mut self, out: &mut Vec<NodeId>) -> bool {
        loop {
            match self.hits.try_recv() {
                Ok(hit) => out.push(hit),
                Err(TryRecvError::Empty) => return self.done,
                Err(TryRecvError::Disconnected) => {
                    self.done = true;
                    return true;
                }
            }
        }
    }
}

impl Drop for ContentSearch {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

/// Search the given files' contents, many files at a time. Binary files (a
/// NUL byte in the first 8 KiB) and files over [`MAX_CONTENT_SIZE`] are
/// skipped. What is read goes into `cache`, and what the cache holds is not
/// read again.
pub fn search_contents(files: Vec<(NodeId, PathBuf)>, query: &Query, cache: Arc<ContentCache>) -> ContentSearch {
    search_steered(files, query, cache, Arc::new(platzwart_shell::Control::new()))
}

/// [`search_contents`], steered by `control` from the start.
fn search_steered(files: Vec<(NodeId, PathBuf)>, query: &Query, cache: Arc<ContentCache>, control: Arc<platzwart_shell::Control>) -> ContentSearch {
    let (tx, rx) = mpsc::channel();
    let searched = Arc::new(AtomicU64::new(0));
    let from_memory = Arc::new(AtomicU64::new(0));
    let total = files.len();
    let query = query.clone();

    let (stop, count, memory) = (control.clone(), searched.clone(), from_memory.clone());
    std::thread::Builder::new()
        .name("platzwart-search".into())
        .spawn(move || {
            // Reading mostly waits for the disk: more threads than cores keep
            // an SSD busy.
            let threads = std::thread::available_parallelism().map_or(8, |n| n.get() * 2).clamp(4, 64);
            let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(threads).build() else {
                return;
            };
            pool.install(|| {
                files.into_par_iter().for_each(|(id, path)| {
                    if stop.stop_here() {
                        return;
                    }
                    let (found, cached) = file_contains(&path, &query, &cache);
                    if found {
                        tx.send(id).ok();
                    }
                    if cached {
                        memory.fetch_add(1, Ordering::Relaxed);
                    }
                    count.fetch_add(1, Ordering::Relaxed);
                });
            });
        })
        .expect("search thread");

    ContentSearch { hits: rx, control, searched, from_memory, total, done: false }
}

/// Whether the file contains a term, and whether its contents came from the cache.
fn file_contains(path: &std::path::Path, query: &Query, cache: &ContentCache) -> (bool, bool) {
    let Ok(metadata) = std::fs::metadata(path) else { return (false, false) };
    let (len, modified) = (metadata.len(), metadata.modified().ok());
    if len > MAX_CONTENT_SIZE {
        return (false, false);
    }
    match cache.get(path, len, modified) {
        Some(Cached::Binary) => return (false, true),
        Some(Cached::Text(bytes)) => return (query.matches_bytes(&bytes), true),
        None => {}
    }
    let Ok(bytes) = std::fs::read(path) else { return (false, false) };
    // Text by the same rule as the preview's (UTF-16 too); what is kept is
    // the text as UTF-8.
    let Some(text) = crate::text::decode(&bytes) else {
        cache.put(path, len, modified, None);
        return (false, false);
    };
    let found = query.matches_bytes(text.as_bytes());
    // Only what was read whole and unchanged meanwhile.
    if bytes.len() as u64 == len {
        cache.put(path, len, modified, Some(text.as_bytes()));
    }
    (found, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::scan;
    use std::fs;

    fn query(terms: &[&str], f: impl FnOnce(&mut SearchOptions)) -> Query {
        let mut options = SearchOptions { terms: terms.iter().map(|t| t.to_string()).collect(), ..Default::default() };
        f(&mut options);
        Query::new(&options).unwrap().unwrap()
    }

    /// Kept up to date, the matches are always what finding them anew gives:
    /// after entries came and went, moved to new rows, were renamed (a
    /// folder too, whose name the folder filter and the exclusions look
    /// at), were deleted, and after a folder was read anew.
    #[test]
    fn matches_follow_the_changes() {
        use crate::tree::FsTree;
        use std::time::Duration;

        let root = std::env::temp_dir().join(format!("platzwart-update-by-name-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["docs", "src/lib", "fotos", "alt"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in ["docs/a.txt", "docs/b.pdf", "src/main.rs", "src/lib/util.rs", "src/lib/a.rs", "fotos/x.jpg", "alt/alt.txt"] {
            fs::write(root.join(file), "x").unwrap();
        }
        let mut tree = scan(&root).unwrap();
        let top = tree.find_path(&root).unwrap();
        let at = |tree: &FsTree, path: &str| tree.find_path(&root.join(path)).unwrap();
        // Reads these folders (`""`: the top) again – or anew – and takes it in.
        let take = |tree: &mut FsTree, paths: &[&str], anew: bool| {
            let dirs: Vec<NodeId> = paths.iter().map(|p| if p.is_empty() { top } else { tree.find_path(&root.join(p)).unwrap() }).collect();
            let scanner = if anew { crate::scan::rescan(tree, &dirs) } else { crate::scan::relist(tree, &dirs) };
            let mut scanner = scanner.expect("something to read");
            while !scanner.drain_into(tree, Duration::from_millis(50)) {
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let no_lib = Exclusions { folders: vec!["lib".into()], ..Default::default() };
        let no_src_lib = Exclusions { folders: vec![root.join("src").join("lib").to_string_lossy().into_owned()], ..Default::default() };
        // Below the top, and below "docs" – which moves to a new row once
        // the top is listed again with something new.
        let docs = at(&tree, "docs");
        let searches = [
            ("a", top, query(&["a"], |_| {}), Exclusions::default()),
            ("PDFs", top, query(&[], |o| o.extensions = vec!["pdf".into()]), Exclusions::default()),
            ("in src", top, query(&[], |o| o.folders = vec!["src".into()]), Exclusions::default()),
            ("a, no lib", top, query(&["a"], |_| {}), no_lib),
            ("a, no src/lib by its path", top, query(&["a"], |_| {}), no_src_lib),
            ("a in docs", docs, query(&["a"], |_| {}), Exclusions::default()),
        ];
        let anew = |tree: &FsTree, (_, under, query, exclusions): &(&str, NodeId, Query, Exclusions)| {
            let under = tree.moved(*under).unwrap_or(*under);
            let mut hits = find_by_name(&tree.view(crate::ALL), under, query, exclusions, usize::MAX);
            hits.sort_unstable();
            hits
        };
        let mut kept: Vec<Vec<NodeId>> = searches.iter().map(|s| anew(&tree, s)).collect();
        let mut mark = tree.view(crate::ALL).change_mark();
        let mut check = |tree: &FsTree, step: &str| {
            let view = tree.view(crate::ALL);
            let changes = view.changes_since(mark).expect("the changes are known");
            assert!(!changes.is_empty(), "{step}: something changed");
            for (search, hits) in searches.iter().zip(&mut kept) {
                let updated = update_by_name(&view, search.1, &search.2, &search.3, hits, &changes);
                let names = |hits: &[NodeId]| hits.iter().map(|&h| view.path(h)).collect::<Vec<_>>();
                assert_eq!(names(&updated), names(&anew(tree, search)), "{step}, search {}", search.0);
                *hits = updated;
            }
            mark = view.change_mark();
        };

        // New entries, one dir with something new: a new block of rows, the
        // others move there.
        fs::write(root.join("docs/neu_a.txt"), "x").unwrap();
        fs::write(root.join("docs/c.pdf"), "x").unwrap();
        take(&mut tree, &["docs"], false);
        check(&tree, "came");
        fs::remove_file(root.join("docs/a.txt")).unwrap();
        take(&mut tree, &["docs"], false);
        check(&tree, "went");
        // Spelled differently on disk: renamed in the tree.
        fs::rename(root.join("docs/b.pdf"), root.join("docs/B.pdf")).unwrap();
        take(&mut tree, &["docs"], false);
        check(&tree, "spelling");
        // A folder renamed: what lies in "src" or "lib" is not any more.
        let src = at(&tree, "src");
        tree.rename(src, "quelle");
        check(&tree, "folder renamed");
        tree.rename(src, "src");
        let lib = tree.find_path(&root.join("src/lib")).unwrap();
        tree.rename(lib, "bib");
        check(&tree, "excluded folder renamed");
        tree.rename(lib, "lib");
        check(&tree, "renamed back");
        // Deleted, and a folder read anew.
        tree.remove(at(&tree, "fotos"));
        check(&tree, "folder deleted");
        fs::write(root.join("src/lib/b.rs"), "x").unwrap();
        take(&mut tree, &["src"], true);
        check(&tree, "read anew");
        // A new folder with content, and many new entries at once.
        fs::create_dir_all(root.join("neu/src")).unwrap();
        fs::write(root.join("neu/src/a.pdf"), "x").unwrap();
        for i in 0..40 {
            fs::write(root.join(format!("alt/datei{i}.txt")), "x").unwrap();
        }
        take(&mut tree, &["", "alt"], false);
        check(&tree, "new folder, many entries");
        // A folder changed, then moved along with the folder above it.
        fs::write(root.join("docs/da.pdf"), "x").unwrap();
        take(&mut tree, &["docs"], false);
        fs::create_dir_all(root.join("noch_neu")).unwrap();
        for i in 0..40 {
            fs::create_dir_all(root.join(format!("ordner{i}"))).unwrap();
        }
        take(&mut tree, &[""], false);
        assert!(tree.moved(docs).is_some(), "docs moved to a new row");
        check(&tree, "changed, then moved");
        let _ = fs::remove_dir_all(&root);
    }

    /// What changed is known for a while; too long ago, or with other
    /// exclusions, it is not – then the matches are found anew.
    #[test]
    fn changes_known_for_a_while() {
        use crate::tree::{Change, FsTree};
        let mut tree = FsTree::new([(std::path::Path::new("C:\\"), "C:")]);
        let mark = tree.view(crate::ALL).change_mark();
        assert_eq!(tree.view(crate::ALL).changes_since(mark), Some(Vec::new()));
        tree.rename(1, "D:");
        assert_eq!(tree.view(crate::ALL).changes_since(mark), Some(vec![Change::Renamed(1)]));
        let later = tree.view(crate::ALL).change_mark();
        for _ in 0..10_000 {
            tree.rename(1, "E:");
        }
        assert_eq!(tree.view(crate::ALL).changes_since(mark), None, "too long ago");
        assert_eq!(tree.view(crate::ALL).changes_since(later), None, "too long ago");
        let now = tree.view(crate::ALL).change_mark();
        assert_eq!(tree.view(crate::ALL).changes_since(now), Some(Vec::new()));
        tree.set_exclusions(1, Some(&Exclusions { folders: vec!["tmp".into()], ..Default::default() }));
        assert_eq!(tree.view(1).changes_since(now), None, "other exclusions");
    }

    #[test]
    fn name_matching_options() {
        let q = query(&["Report"], |_| {});
        assert!(q.matches_name("annual-REPORT.pdf"));
        assert!(!q.matches_name("rep.pdf"));

        let q = query(&["*.PDF"], |_| {});
        assert!(q.matches_name("a.pdf"));
        assert!(!q.matches_name("a.pdf.bak"));

        let q = query(&["report"], |o| o.case_sensitive = true);
        assert!(!q.matches_name("Report.pdf"));
        assert!(q.matches_name("my report.pdf"));

        let q = query(&["port"], |o| o.whole_word = true);
        assert!(!q.matches_name("report.pdf"));
        assert!(q.matches_name("port 8080.txt"));
        // Words that begin or end in something else than a letter.
        for (term, hit, miss) in [("C#", "Kurs C# 2.pdf", "ABC#.txt"), ("C++", "C++ Buch.pdf", "C++11.txt"), (".NET", "Das .NET-Buch.pdf", "x.NETZ.txt")] {
            let q = query(&[term], |o| o.whole_word = true);
            assert!(q.matches_name(hit) && q.matches_bytes(hit.as_bytes()), "{term} in {hit}");
            assert!(!q.matches_name(miss) && !q.matches_bytes(miss.as_bytes()), "{term} in {miss}");
        }
        let q = query(&[r"C\+\+"], |o| (o.regex, o.whole_word) = (true, true));
        assert!(q.matches_name("C++ Buch.pdf"));

        let q = query(&[r"^\d{4}-\d\d"], |o| o.regex = true);
        assert!(q.matches_name("2024-05 Bericht.docx"));
        assert!(!q.matches_name("Bericht 2024-05.docx"));

        let q = query(&["foo", "", "bar"], |_| {});
        assert!(q.matches_name("xbarx") && q.matches_name("foo"));
        assert!(!q.matches_name("baz"));

        let q = query(&["größe"], |_| {});
        assert!(q.matches_name("Dateigröße.txt"));
        assert!(q.matches_name("DATEIGRÖSSE".replace("SS", "ß").as_str()));

        assert!(Query::new(&SearchOptions { terms: vec!["(".into()], regex: true, ..Default::default() }).is_err());
        assert!(Query::new(&SearchOptions { terms: vec!["  ".into()], ..Default::default() }).unwrap().is_none());
    }

    /// Extensions of more than one part (`*.tar.gz` typed: `tar.gz`), with
    /// a name before them; the last part alone still does.
    #[test]
    fn extensions_of_several_parts() {
        let filter = |extensions: &[&str]| {
            Query::new(&SearchOptions { extensions: extensions.iter().map(|e| e.to_string()).collect(), ..Default::default() }).unwrap().unwrap()
        };
        let accepts = |q: &Query, name: &str| q.accepts_path(std::path::Path::new(name));
        let q = filter(&["tar.gz"]);
        assert!(accepts(&q, "Fotos.tar.gz") && accepts(&q, "FOTOS.TAR.GZ") && accepts(&q, "a.b.tar.gz"));
        assert!(!accepts(&q, "Fotos.gz") && !accepts(&q, ".tar.gz") && !accepts(&q, "Fotos.tar.gz.part"));
        assert!(accepts(&filter(&["gz"]), "Fotos.tar.gz"));
        assert!(accepts(&filter(&["tar.*"]), "Fotos.tar.zst"));
        assert!(!accepts(&filter(&["txt"]), ".txt"), "a hidden file has no extension");
    }

    #[test]
    fn exclusions() {
        let mut ex = Exclusions { max_size: Some(1000), ..Default::default() };
        for typed in ["*.TMP", ".log", "node_modules", "build/", "*.old", "Thumbs.db", "~$*", "cache"] {
            let (kind, value) = Exclusions::classify(typed).unwrap();
            ex.add(kind, value);
        }
        assert_eq!(ex.extensions, ["tmp", "log", "old"]);
        assert_eq!(ex.folders, ["node_modules", "build", "cache"]);
        assert_eq!(ex.files, ["Thumbs.db", "~$*"]);
        assert_eq!(Exclusions::classify(".git"), Some((ExclusionKind::Folder, ".git".into())));
        assert_eq!(Exclusions::classify("  "), None);
        // Whole paths: their last part says what they are.
        let classify = |typed: &str| Exclusions::classify(typed).unwrap();
        assert_eq!(classify(r"C:\Daten\Cache/"), (ExclusionKind::Folder, r"C:\Daten\Cache".into()));
        assert_eq!(classify(r"C:\Da.ten\Cache"), (ExclusionKind::Folder, r"C:\Da.ten\Cache".into()), "a dot further up");
        assert_eq!(classify(r"C:\Daten\Notiz.txt"), (ExclusionKind::File, r"C:\Daten\Notiz.txt".into()));
        assert_eq!(classify("/home/jan/.cache"), (ExclusionKind::Folder, "/home/jan/.cache".into()));
        assert_eq!(classify("./log"), (ExclusionKind::Folder, "./log".into()), "no extension");

        assert!(ex.excludes("x.tmp", false, 1));
        assert!(ex.excludes("NODE_MODULES", true, 0));
        assert!(!ex.excludes("node_modules", false, 1)); // a file with that name stays
        assert!(!ex.excludes("backup.old", true, 0)); // extensions do not hide folders
        assert!(ex.excludes("~$Bericht.docx", false, 1));
        assert!(ex.excludes("a.old", false, 1));
        assert!(ex.excludes("thumbs.db", false, 1));
        assert!(ex.excludes("big.bin", false, 5000));
        assert!(!ex.excludes("big", true, 5000)); // size limits are for files
        assert!(!ex.excludes("ok.txt", false, 10));
        assert!(!ex.excludes(".tmp", false, 10)); // a dot-file, not an extension
    }

    #[test]
    fn finds_names_and_contents() {
        let root = std::env::temp_dir().join(format!("platzwart-search-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(root.join("skip")).unwrap();
        fs::write(root.join("notes.txt"), "Das Treffen ist am Montag").unwrap();
        fs::write(root.join("sub/Notes-old.txt"), "nichts hier").unwrap();
        fs::write(root.join("sub/data.bin"), b"montag\0binary").unwrap();
        fs::write(root.join("skip/notes.txt"), "Montag").unwrap();

        let tree = scan(&root).unwrap();
        let top = tree.node(tree.root()).first_child;
        let skip = Exclusions { folders: vec!["skip".into()], ..Default::default() };

        let hits = find_by_name(&tree.view(crate::tree::ALL), top, &query(&["notes"], |_| {}), &skip, 10);
        assert_eq!(hits.len(), 2);
        let visible = with_ancestors(&tree.view(crate::tree::ALL), &hits);
        assert!(visible.contains(&top) && visible.contains(&tree.root()));
        assert!(hits.iter().all(|h| visible.contains(h)));

        let files = files_below(&tree.view(crate::tree::ALL), top, &skip);
        assert_eq!(files.len(), 3);
        // The folder given by its whole path: the same; a path elsewhere
        // leaves nothing out.
        let by_path = |path: PathBuf| Exclusions { folders: vec![path.to_string_lossy().into_owned()], ..Default::default() };
        let (skip_path, elsewhere) = (by_path(root.join("skip")), by_path(root.join("sub").join("skip")));
        assert_eq!(find_by_name(&tree.view(crate::tree::ALL), top, &query(&["notes"], |_| {}), &skip_path, 10), hits);
        assert_eq!(files_below(&tree.view(crate::tree::ALL), top, &skip_path), files);
        assert_eq!(find_by_name(&tree.view(crate::tree::ALL), top, &query(&["notes"], |_| {}), &elsewhere, 10).len(), 3);
        assert_eq!(files_below(&tree.view(crate::tree::ALL), top, &elsewhere).len(), 4);
        let cache = Arc::new(ContentCache::new(1 << 20));
        let run = |files: Vec<(NodeId, PathBuf)>| {
            let mut search = search_contents(files, &query(&["MONTAG"], |o| o.contents = true), cache.clone());
            let mut found = Vec::new();
            while !search.drain(&mut found) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let names: Vec<_> = found.iter().map(|&id| tree.name(id)).collect();
            (names, search.from_memory())
        };
        let (names, from_memory) = run(files.clone());
        assert_eq!(names, ["notes.txt"]); // data.bin is binary, skip/ is excluded
        assert_eq!(from_memory, 0);
        // The second time everything comes from memory – binary files too.
        let (names, from_memory) = run(files);
        assert_eq!((names, from_memory), (vec!["notes.txt"], 3));
        assert_eq!(cache.stats().files, 3);
        fs::remove_dir_all(&root).unwrap();
    }

    /// Paused, a search through contents reads nothing; cancelled then, it
    /// ends with what it read – resumed instead, it reads everything.
    #[test]
    fn a_content_search_pauses_and_stops() {
        let root = std::env::temp_dir().join(format!("platzwart-search-pause-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        for i in 0..40 {
            fs::write(root.join(format!("{i}.txt")), "am Montag").unwrap();
        }
        let tree = scan(&root).unwrap();
        let top = tree.node(tree.root()).first_child;
        let files = files_below(&tree.view(crate::tree::ALL), top, &Exclusions::default());
        assert_eq!(files.len(), 40);
        let query = query(&["montag"], |o| o.contents = true);
        let wait = |search: &mut ContentSearch, found: &mut Vec<NodeId>| {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while !search.drain(found) && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        for resume in [false, true] {
            let control = Arc::new(platzwart_shell::Control::new());
            control.pause();
            let mut search = search_steered(files.clone(), &query, Arc::new(ContentCache::new(1 << 20)), control);
            std::thread::sleep(std::time::Duration::from_millis(200));
            let mut found = Vec::new();
            assert!(!search.drain(&mut found), "waits");
            assert_eq!((search.progress().0, found.len()), (0, 0), "nothing read while paused");
            if resume {
                search.control().resume();
            } else {
                search.control().cancel();
            }
            wait(&mut search, &mut found);
            assert!(search.drain(&mut found), "ended");
            let expected = if resume { 40 } else { 0 };
            assert_eq!((search.progress().0, found.len()), (expected, expected as usize));
        }
        fs::remove_dir_all(&root).unwrap();
    }

    /// UTF-16 with a byte order mark is text, as in the preview: found the
    /// first time and from memory the second.
    #[test]
    fn finds_in_utf16_files() {
        let dir = std::env::temp_dir().join(format!("platzwart-utf16-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("log.txt");
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend("Treffen am Montag".encode_utf16().flat_map(u16::to_le_bytes));
        fs::write(&path, bytes).unwrap();
        let cache = ContentCache::new(1 << 20);
        let query = query(&["montag"], |o| o.contents = true);
        assert_eq!(file_contains(&path, &query, &cache), (true, false));
        assert_eq!(file_contains(&path, &query, &cache), (true, true));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn extensions_and_folders_filter_without_terms() {
        let root = std::env::temp_dir().join(format!("platzwart-chips-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("Projekte/app/src")).unwrap();
        fs::create_dir_all(root.join("Privat")).unwrap();
        for file in ["Projekte/app/src/main.cpp", "Projekte/app/src/main.h", "Projekte/plan.pdf", "Privat/brief.pdf", "Privat/x.cpp"] {
            fs::write(root.join(file), "x").unwrap();
        }
        let tree = scan(&root).unwrap();
        let top = tree.node(tree.root()).first_child;
        let names = |hits: Vec<NodeId>| {
            let mut names: Vec<String> = hits.iter().map(|&h| tree.name(h).to_string()).collect();
            names.sort();
            names
        };
        let none = Exclusions::default();

        // Only extensions: every such file.
        let pdf = query(&[], |o| o.extensions = vec!["PDF".into()]);
        assert_eq!(names(find_by_name(&tree.view(crate::tree::ALL), top, &pdf, &none, usize::MAX)), ["brief.pdf", "plan.pdf"]);
        // A group, only inside "Projekte".
        let code = query(&[], |o| {
            o.extensions = type_group("code").unwrap().iter().map(|e| e.to_string()).collect();
            o.folders = vec!["projekte".into()];
        });
        assert_eq!(names(find_by_name(&tree.view(crate::tree::ALL), top, &code, &none, usize::MAX)), ["main.cpp", "main.h"]);
        // With a term on top.
        let main_h = query(&["main"], |o| o.extensions = vec!["h".into()]);
        assert_eq!(names(find_by_name(&tree.view(crate::tree::ALL), top, &main_h, &none, usize::MAX)), ["main.h"]);
        // Only a folder: all files somewhere below it.
        let privat = query(&[], |o| o.folders = vec!["Privat".into()]);
        assert_eq!(names(find_by_name(&tree.view(crate::tree::ALL), top, &privat, &none, usize::MAX)), ["brief.pdf", "x.cpp"]);
        // The same filters for content searches, on paths.
        assert!(code.accepts_path(&root.join("Projekte/app/src/main.cpp")));
        assert!(!code.accepts_path(&root.join("Privat/x.cpp")));
        // Nothing at all is no search.
        assert!(Query::new(&SearchOptions::default()).unwrap().is_none());
        fs::remove_dir_all(&root).unwrap();
    }

    /// What folders hold of the matches: the files' bytes add up the
    /// chain; a matching folder counts whole, its inside not twice.
    #[test]
    fn matches_add_up_per_folder() {
        let root = std::env::temp_dir().join(format!("platzwart-matched-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("Projekte/app/src")).unwrap();
        fs::create_dir_all(root.join("Privat")).unwrap();
        let files = [("Projekte/app/src/main.cpp", 100), ("Projekte/app/src/main.h", 10), ("Projekte/plan.pdf", 1000), ("Privat/brief.pdf", 5), ("Privat/x.cpp", 50)];
        for (file, size) in files {
            fs::write(root.join(file), vec![b'x'; size]).unwrap();
        }
        let tree = scan(&root).unwrap();
        let top = tree.node(tree.root()).first_child;
        let at = |path: &str| tree.find_path(&root.join(path)).unwrap();
        let m = |files: u64, bytes: u64| (files, bytes);
        let fb = |m: &Matched| (m.files, m.bytes);
        let none = Exclusions::default();

        let code = query(&[], |o| o.extensions = type_group("code").unwrap().iter().map(|e| e.to_string()).collect());
        let matched = matched_below(&tree.view(crate::tree::ALL), &find_by_name(&tree.view(crate::tree::ALL), top, &code, &none, usize::MAX));
        assert_eq!(fb(&matched[&at("Projekte/app/src")]), m(2, 110));
        assert_eq!(fb(&matched[&at("Projekte")]), m(2, 110), "plan.pdf is no match");
        assert_eq!(fb(&matched[&at("Privat")]), m(1, 50));
        assert_eq!(fb(&matched[&top]), m(3, 160));
        let allocated = |path: &str| tree.node(at(path)).allocated;
        assert_eq!(matched[&at("Projekte/app/src")].allocated, allocated("Projekte/app/src/main.cpp") + allocated("Projekte/app/src/main.h"));

        // "a" matches the folders "app" and "Privat" (whole) and files in and beside them.
        let a = query(&["a"], |_| {});
        let matched = matched_below(&tree.view(crate::tree::ALL), &find_by_name(&tree.view(crate::tree::ALL), top, &a, &none, usize::MAX));
        assert_eq!(fb(&matched[&at("Projekte/app")]), m(2, 110));
        assert_eq!(fb(&matched[&at("Projekte/app/src")]), m(2, 110), "inside a match: whole");
        assert_eq!(fb(&matched[&at("Projekte")]), m(3, 1110));
        assert_eq!(fb(&matched[&at("Privat")]), m(2, 55));
        assert_eq!(fb(&matched[&top]), m(5, 1165));
        fs::remove_dir_all(&root).unwrap();
    }

    /// A file by its path: left out by any folder on the way (by name), by
    /// its name or extension, and by its size only where that is known.
    #[test]
    fn a_file_by_its_path() {
        let mut exclusions = Exclusions { min_size: Some(10), ..Default::default() };
        exclusions.add(ExclusionKind::Folder, "node_modules".into());
        exclusions.add(ExclusionKind::Extension, "log".into());
        exclusions.add(ExclusionKind::File, "~$*".into());
        let matcher = exclusions.matcher();
        let p = std::path::Path::new;
        assert!(matcher.excludes_file_path(p("/a/node_modules/x/y.js"), Some(100)), "a folder on the way");
        assert!(matcher.excludes_file_path(p("/a/Node_Modules/y.js"), None), "without case");
        assert!(matcher.excludes_file_path(p("/a/b/server.LOG"), Some(100)));
        assert!(matcher.excludes_file_path(p("/a/b/~$Brief.docx"), Some(100)));
        assert!(matcher.excludes_file_path(p("/a/b/klein.txt"), Some(3)), "too small");
        assert!(!matcher.excludes_file_path(p("/a/b/klein.txt"), None), "size not known");
        assert!(!matcher.excludes_file_path(p("/a/b/brief.txt"), Some(100)));
        assert!(!matcher.excludes_file_path(p("/a/node_modules"), Some(100)), "a file of that name is no folder");
        assert!(!Exclusions::default().matcher().excludes_file_path(p("/a/b.log"), Some(1)), "nothing left out");

        // By their whole paths: that folder (all below it) and that file,
        // no others of the same names; `\\` and `/` alike, any case.
        let mut exclusions = Exclusions::default();
        exclusions.add(ExclusionKind::Folder, "/daten/Cache".into());
        exclusions.add(ExclusionKind::File, "\\daten\\notiz.txt".into());
        let matcher = exclusions.matcher();
        assert!(!matcher.is_empty());
        assert!(matcher.excludes_file_path(p("/daten/cache/x.bin"), None), "in that folder");
        assert!(matcher.excludes_file_path(p("/daten/cache/tief/x.bin"), None), "below it");
        assert!(!matcher.excludes_file_path(p("/anders/cache/x.bin"), None), "another folder of that name");
        assert!(!matcher.excludes_file_path(p("/daten/cachefremd/x.bin"), None), "a folder whose name begins so");
        assert!(!matcher.excludes_file_path(p("/daten/cache"), None), "a file where the folder was");
        assert!(matcher.excludes_file_path(p("/daten/Notiz.txt"), None), "that file");
        assert!(!matcher.excludes_file_path(p("/daten/unter/notiz.txt"), None), "another of that name");
        assert!(!matcher.excludes("Cache", true, 0) && !matcher.excludes("notiz.txt", false, 0), "paths are no names");

        // An entry of a tree: by name and path – the path asked for only
        // where the name is that of one given.
        let asked = std::cell::Cell::new(0);
        let count = &asked;
        let at = |path: &'static str| {
            move || {
                count.set(count.get() + 1);
                std::path::PathBuf::from(path)
            }
        };
        assert!(matcher.excludes_at("CACHE", true, 0, at("/daten/cache")), "that folder");
        assert!(!matcher.excludes_at("cache", true, 0, at("/anders/cache")), "another of that name");
        assert!(matcher.excludes_at("notiz.txt", false, 5, at("/Daten/NOTIZ.TXT")), "that file");
        assert_eq!(asked.get(), 3);
        assert!(!matcher.excludes_at("cache", false, 0, at("/daten/cache")), "a file where the folder was");
        assert!(!matcher.excludes_at("brief.txt", false, 5, at("/daten/brief.txt")));
        assert!(!matcher.excludes_at("daten", true, 0, at("/daten")), "the folder above");
        assert_eq!(asked.get(), 3, "no path asked for where the name is another");

        // A wildcard stands for one part, or some of it.
        let mut globs = Exclusions::default();
        globs.add(ExclusionKind::Folder, "/daten/*/cache".into());
        globs.add(ExclusionKind::File, "/daten/*.log".into());
        globs.add(ExclusionKind::Folder, "/bau*".into());
        let globs = globs.matcher();
        assert!(globs.excludes_file_path(p("/daten/a/cache/x.bin"), None), "one part");
        assert!(!globs.excludes_file_path(p("/daten/a/b/cache/x.bin"), None), "not two");
        assert!(globs.excludes_file_path(p("/Daten/Server.LOG"), None));
        assert!(!globs.excludes_file_path(p("/daten/unter/server.log"), None), "only in that folder");
        assert!(globs.excludes_file_path(p("/baustelle/x"), None) && !globs.excludes_file_path(p("/neu/baustelle/x"), None));
        assert!(globs.excludes_at("cache", true, 0, || "/daten/a/cache".into()));
        assert!(!globs.excludes_at("cache", true, 0, || "/daten/cache".into()));
        assert!(globs.excludes_at("Baustelle", true, 0, || "/Baustelle".into()));
    }
}

#[cfg(test)]
mod node_exclusion_tests {
    use super::{Exclusions, Query, SearchOptions, find_by_name};
    use crate::scan::scan;
    use std::collections::BTreeSet;
    use std::sync::Arc;

    /// Entries left out one by one (the files on a list) are hidden in the
    /// tree, count for nothing in the sizes, and are no matches.
    #[test]
    fn entries_left_out_one_by_one() {
        let root = std::env::temp_dir().join(format!("platzwart-node-excl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("weg.jpg"), vec![0u8; 1000]).unwrap();
        std::fs::write(root.join("bleibt.jpg"), vec![0u8; 10]).unwrap();
        let mut tree = scan(&root).unwrap();
        std::fs::remove_dir_all(&root).ok();
        let top = tree.node(tree.root()).first_child;
        let gone = tree.find_path(&root.join("weg.jpg")).unwrap();
        assert_eq!(tree.node(top).size, 1010);
        let exclusions = Exclusions { nodes: Arc::new(BTreeSet::from([gone])), ..Default::default() };
        assert!(!exclusions.is_empty() && exclusions.excludes_node(gone, "weg.jpg", false, 1000));
        tree.set_exclusions(1, Some(&exclusions));
        let view = tree.view(1);
        assert_eq!(view.node(top).size, 10, "it counts for nothing");
        assert!(view.node(gone).hidden && !tree.node(gone).hidden);
        let query = Query::new(&SearchOptions { extensions: vec!["jpg".into()], ..Default::default() }).unwrap().unwrap();
        let hits = find_by_name(&view, top, &query, &exclusions, usize::MAX);
        assert_eq!(hits.iter().map(|&h| tree.name(h)).collect::<Vec<_>>(), ["bleibt.jpg"]);
    }
}
