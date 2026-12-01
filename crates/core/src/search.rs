//! Search by name (in the scanned tree, instant) and by content (reads the
//! files, in the background), with exclusions.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use rayon::prelude::*;
use regex::{Regex, RegexBuilder, bytes};

use crate::tree::{FsTree, NodeId, NodeKind};

/// What the user asked for.
#[derive(Clone, Debug, Default)]
pub struct SearchOptions {
    /// Search terms; an entry matches if any term matches. Empty lines are ignored.
    pub terms: Vec<String>,
    /// Terms are regular expressions. Otherwise they are plain text, and in
    /// name searches `*` and `?` are wildcards over the whole name.
    pub regex: bool,
    pub case_sensitive: bool,
    /// Terms only match at word boundaries.
    pub whole_word: bool,
    /// Search file contents instead of names.
    pub contents: bool,
}

/// What to leave out, for search as well as for archiving.
#[derive(Clone, Debug, Default)]
pub struct Exclusions {
    /// File extensions without dot, lower case (`tmp`, `log`).
    pub extensions: Vec<String>,
    /// File or folder names, `*` and `?` allowed (`node_modules`, `.git`, `*.bak`).
    pub names: Vec<String>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
}

impl Exclusions {
    pub fn is_empty(&self) -> bool {
        self.extensions.is_empty() && self.names.is_empty() && self.min_size.is_none() && self.max_size.is_none()
    }

    /// Whether to leave this entry out. Size limits apply to files only; an
    /// excluded folder is skipped with everything below it.
    pub fn excludes(&self, name: &str, is_dir: bool, size: u64) -> bool {
        let lower = name.to_lowercase();
        let lower_chars: Vec<char> = lower.chars().collect();
        if self.names.iter().any(|pattern| {
            let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
            glob_match(&pattern, &lower_chars)
        }) {
            return true;
        }
        if is_dir {
            return false;
        }
        if let Some((stem, ext)) = lower.rsplit_once('.')
            && !stem.is_empty()
            && self.extensions.iter().any(|e| e == ext)
        {
            return true;
        }
        self.min_size.is_some_and(|min| size < min) || self.max_size.is_some_and(|max| size > max)
    }

    /// Parse a comma or space separated list of extensions (`.tmp, log *.bak`).
    pub fn parse_extensions(text: &str) -> Vec<String> {
        split_list(text)
            .map(|e| e.trim_start_matches('*').trim_start_matches('.').to_lowercase())
            .filter(|e| !e.is_empty())
            .collect()
    }

    /// Parse a comma separated list of names.
    pub fn parse_names(text: &str) -> Vec<String> {
        text.split([',', ';', '\n']).map(str::trim).filter(|n| !n.is_empty()).map(String::from).collect()
    }
}

fn split_list(text: &str) -> impl Iterator<Item = &str> {
    text.split([',', ';', ' ', '\n']).map(str::trim).filter(|s| !s.is_empty())
}

/// Compiled [`SearchOptions`].
#[derive(Clone, Debug)]
pub struct Query {
    names: Regex,
    contents: bytes::Regex,
    pub options: SearchOptions,
}

impl Query {
    /// Returns a readable message if a regular expression is invalid, or
    /// `Ok(None)` if there is nothing to search for.
    pub fn new(options: &SearchOptions) -> Result<Option<Self>, String> {
        let terms: Vec<&str> = options.terms.iter().map(|t| t.trim()).filter(|t| !t.is_empty()).collect();
        if terms.is_empty() {
            return Ok(None);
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
        Ok(Some(Self { names, contents, options: options.clone() }))
    }

    pub fn matches_name(&self, name: &str) -> bool {
        self.names.is_match(name)
    }

    pub fn matches_bytes(&self, bytes: &[u8]) -> bool {
        self.contents.is_match(bytes)
    }
}

fn word(pattern: String, options: &SearchOptions) -> String {
    if options.whole_word { format!(r"\b(?:{pattern})\b") } else { pattern }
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
    tree: &FsTree,
    under: NodeId,
    query: &Query,
    exclusions: &Exclusions,
    limit: usize,
) -> Vec<NodeId> {
    let mut hits = Vec::new();
    let mut stack: Vec<NodeId> = tree.live_children(under).collect();
    stack.reverse();
    while let Some(id) = stack.pop() {
        let node = tree.node(id);
        let name = tree.name(id);
        if exclusions.excludes(name, node.is_dir(), node.size) {
            continue;
        }
        if query.matches_name(name) {
            hits.push(id);
            if hits.len() >= limit {
                break;
            }
        }
        if node.is_dir() {
            let start = stack.len();
            stack.extend(tree.live_children(id));
            stack[start..].reverse();
        }
    }
    hits
}

/// Files below `under`, with their paths, minus exclusions. Input for
/// [`search_contents`] and for archiving.
pub fn files_below(tree: &FsTree, under: NodeId, exclusions: &Exclusions) -> Vec<(NodeId, PathBuf)> {
    let mut files = Vec::new();
    let mut stack = vec![(under, tree.path(under))];
    while let Some((id, path)) = stack.pop() {
        for child in tree.live_children(id) {
            let node = tree.node(child);
            let name = tree.name(child);
            if exclusions.excludes(name, node.is_dir(), node.size) {
                continue;
            }
            let child_path = path.join(name);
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
pub fn with_ancestors(tree: &FsTree, hits: &[NodeId]) -> std::collections::HashSet<NodeId> {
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

/// Files larger than this are not searched.
pub const MAX_CONTENT_SIZE: u64 = 64 * 1024 * 1024;

/// A running content search. Dropping it stops the search.
pub struct ContentSearch {
    hits: Receiver<NodeId>,
    cancelled: Arc<AtomicBool>,
    searched: Arc<AtomicU64>,
    total: usize,
    done: bool,
}

impl ContentSearch {
    /// Files read so far, and files to read in total.
    pub fn progress(&self) -> (u64, usize) {
        (self.searched.load(Ordering::Relaxed), self.total)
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
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// Search the given files' contents. Binary files (a NUL byte in the first
/// 8 KiB) and files over [`MAX_CONTENT_SIZE`] are skipped.
pub fn search_contents(files: Vec<(NodeId, PathBuf)>, query: &Query) -> ContentSearch {
    let (tx, rx) = mpsc::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let searched = Arc::new(AtomicU64::new(0));
    let total = files.len();
    let query = query.clone();

    let (stop, count) = (cancelled.clone(), searched.clone());
    std::thread::Builder::new()
        .name("platzwart-search".into())
        .spawn(move || {
            let threads = std::thread::available_parallelism().map_or(8, |n| n.get());
            let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(threads).build() else {
                return;
            };
            pool.install(|| {
                files.into_par_iter().for_each(|(id, path)| {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    if file_contains(&path, &query) {
                        tx.send(id).ok();
                    }
                    count.fetch_add(1, Ordering::Relaxed);
                });
            });
        })
        .expect("search thread");

    ContentSearch { hits: rx, cancelled, searched, total, done: false }
}

fn file_contains(path: &std::path::Path, query: &Query) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else { return false };
    if metadata.len() > MAX_CONTENT_SIZE {
        return false;
    }
    let Ok(bytes) = std::fs::read(path) else { return false };
    let head = &bytes[..bytes.len().min(8192)];
    if head.contains(&0) {
        return false;
    }
    query.matches_bytes(&bytes)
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

    #[test]
    fn exclusions() {
        let ex = Exclusions {
            extensions: Exclusions::parse_extensions(".tmp, *.LOG bak"),
            names: Exclusions::parse_names("node_modules, *.old"),
            min_size: None,
            max_size: Some(1000),
        };
        assert_eq!(ex.extensions, ["tmp", "log", "bak"]);
        assert!(ex.excludes("x.TMP", false, 1));
        assert!(ex.excludes("node_modules", true, 0));
        assert!(ex.excludes("a.old", false, 1));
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
        let skip = Exclusions { names: vec!["skip".into()], ..Default::default() };

        let hits = find_by_name(&tree, top, &query(&["notes"], |_| {}), &skip, 10);
        assert_eq!(hits.len(), 2);
        let visible = with_ancestors(&tree, &hits);
        assert!(visible.contains(&top) && visible.contains(&tree.root()));
        assert!(hits.iter().all(|h| visible.contains(h)));

        let files = files_below(&tree, top, &skip);
        assert_eq!(files.len(), 3);
        let mut search = search_contents(files, &query(&["MONTAG"], |o| o.contents = true));
        let mut found = Vec::new();
        while !search.drain(&mut found) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        fs::remove_dir_all(&root).unwrap();

        let names: Vec<_> = found.iter().map(|&id| tree.name(id)).collect();
        assert_eq!(names, ["notes.txt"]); // data.bin is binary, skip/ is excluded
    }
}
