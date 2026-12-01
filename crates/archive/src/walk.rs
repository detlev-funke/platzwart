//! Scan phase: resolves the selected entries against the base folder and walks them.

use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::paths::{name_key, path_eq, relative_components};
use crate::{ArchiveError, Filter, Progress};

/// A selected entry with its archive name (relative to the base, `/`-separated, empty for the
/// base itself).
#[derive(Debug)]
pub(crate) struct Root {
    path: PathBuf,
    name: String,
    /// False when a component below the base is not valid Unicode.
    valid_name: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Dir,
    File,
}

/// Something to put into the archive.
#[derive(Debug)]
pub(crate) struct Item {
    pub path: PathBuf,
    /// Archive name: relative, `/`-separated, without a trailing slash.
    pub name: String,
    pub kind: Kind,
    /// Size at scan time (0 for directories).
    pub size: u64,
    pub mtime: Option<SystemTime>,
    pub readonly: bool,
    /// Unix permission bits (`st_mode & 0o7777`), on Unix only.
    pub unix_mode: Option<u32>,
    /// Windows file attributes, on Windows only.
    pub win_attributes: Option<u32>,
}

impl Item {
    fn new(path: PathBuf, name: String, kind: Kind, meta: &Metadata) -> Self {
        Self {
            path,
            name,
            kind,
            size: if kind == Kind::File { meta.len() } else { 0 },
            mtime: meta.modified().ok(),
            readonly: meta.permissions().readonly(),
            unix_mode: unix_mode(meta),
            win_attributes: win_attributes(meta),
        }
    }
}

#[cfg(unix)]
fn unix_mode(meta: &Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(meta.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn unix_mode(_meta: &Metadata) -> Option<u32> {
    None
}

#[cfg(windows)]
fn win_attributes(meta: &Metadata) -> Option<u32> {
    use std::os::windows::fs::MetadataExt;
    Some(meta.file_attributes())
}

#[cfg(not(windows))]
fn win_attributes(_meta: &Metadata) -> Option<u32> {
    None
}

pub(crate) struct Scan {
    pub items: Vec<Item>,
    pub skipped: Vec<(PathBuf, String)>,
}

/// Checks that every entry lies below `base`, computes the archive names and drops entries that
/// are duplicates of or contained in other entries. The result is sorted by archive name.
pub(crate) fn resolve_entries(base: &Path, entries: &[PathBuf]) -> Result<Vec<Root>, ArchiveError> {
    let mut roots = Vec::with_capacity(entries.len());
    for entry in entries {
        let components = relative_components(entry, base)
            .ok_or_else(|| ArchiveError::InvalidBase(entry.clone()))?;
        // Non-UTF-8 names cannot be stored portably; the scan reports them as skipped.
        let valid_name = components.iter().all(|c| c.to_str().is_some());
        let name = components
            .iter()
            .map(|c| c.to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        roots.push(Root {
            path: entry.clone(),
            name,
            valid_name,
        });
    }

    let keys: HashSet<String> = roots.iter().map(|r| name_key(&r.name)).collect();
    let mut seen = HashSet::new();
    roots.retain(|root| {
        let key = name_key(&root.name);
        if !seen.insert(key.clone()) {
            return false;
        }
        // Drop the entry when an ancestor (the base itself included) is also selected.
        if key.is_empty() {
            return true;
        }
        let covered = keys.contains("")
            || key
                .match_indices('/')
                .any(|(i, _)| keys.contains(&key[..i]));
        !covered
    });
    roots.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(roots)
}

/// Walks the roots, applying `filter`, and fills the totals in `progress`.
pub(crate) fn scan(
    roots: &[Root],
    output: &Path,
    filter: Option<&Filter>,
    progress: &Progress,
) -> Result<Scan, ArchiveError> {
    let mut walker = Walker {
        output,
        filter,
        progress,
        items: Vec::new(),
        skipped: Vec::new(),
    };
    for root in roots {
        progress.check_cancel()?;
        walker.root(root)?;
    }
    Ok(Scan {
        items: walker.items,
        skipped: walker.skipped,
    })
}

struct Walker<'a> {
    output: &'a Path,
    filter: Option<&'a Filter>,
    progress: &'a Progress,
    items: Vec<Item>,
    skipped: Vec<(PathBuf, String)>,
}

/// A directory whose children are still to be visited.
struct Pending {
    path: PathBuf,
    name: String,
}

impl Walker<'_> {
    fn root(&mut self, root: &Root) -> Result<(), ArchiveError> {
        if path_eq(&root.path, self.output) {
            return Ok(());
        }
        if !root.valid_name {
            self.skip(
                &root.path,
                "Der Name ist kein gültiges Unicode und wird übersprungen",
            );
            return Ok(());
        }
        // Selected entries are resolved through symbolic links.
        let meta = match fs::metadata(&root.path) {
            Ok(meta) => meta,
            Err(err) => {
                self.skip(&root.path, err.to_string());
                return Ok(());
            }
        };
        if !self.accept(&root.path, &meta) {
            return Ok(());
        }
        if meta.is_dir() {
            if !root.name.is_empty() {
                self.push(root.path.clone(), root.name.clone(), Kind::Dir, &meta);
            }
            self.walk_dir(Pending {
                path: root.path.clone(),
                name: root.name.clone(),
            })
        } else if meta.is_file() {
            if root.name.is_empty() {
                return Err(ArchiveError::InvalidBase(root.path.clone()));
            }
            self.push(root.path.clone(), root.name.clone(), Kind::File, &meta);
            Ok(())
        } else {
            self.skip(&root.path, "Keine reguläre Datei und kein Ordner");
            Ok(())
        }
    }

    /// Depth-first, pre-order walk with an explicit stack; children are visited sorted by name.
    fn walk_dir(&mut self, start: Pending) -> Result<(), ArchiveError> {
        let mut stack = vec![start];
        while let Some(dir) = stack.pop() {
            self.progress.check_cancel()?;
            self.progress.set_current(dir.path.display().to_string());
            let read = match fs::read_dir(&dir.path) {
                Ok(read) => read,
                Err(err) => {
                    self.skip(
                        &dir.path,
                        format!("Ordner kann nicht gelesen werden: {err}"),
                    );
                    continue;
                }
            };
            let mut children = Vec::new();
            for entry in read {
                match entry {
                    Ok(entry) => children.push(entry),
                    Err(err) => {
                        self.skip(
                            &dir.path,
                            format!("Ordner kann nicht gelesen werden: {err}"),
                        );
                        break;
                    }
                }
            }
            children.sort_by_cached_key(|e| e.file_name());

            let mut subdirs = Vec::new();
            for child in children {
                self.progress.check_cancel()?;
                let path = child.path();
                let file_name = child.file_name();
                let Some(file_name) = file_name.to_str() else {
                    self.skip(
                        &path,
                        "Der Name ist kein gültiges Unicode und wird übersprungen",
                    );
                    continue;
                };
                if path_eq(&path, self.output) {
                    continue;
                }
                let name = if dir.name.is_empty() {
                    file_name.to_owned()
                } else {
                    format!("{}/{file_name}", dir.name)
                };
                let file_type = match child.file_type() {
                    Ok(t) => t,
                    Err(err) => {
                        self.skip(&path, err.to_string());
                        continue;
                    }
                };
                let meta = if file_type.is_symlink() {
                    // Links to files are archived with the target's content. Links to folders
                    // (and junctions) are not followed: that avoids cycles and duplicates.
                    match fs::metadata(&path) {
                        Ok(meta) if meta.is_dir() => {
                            self.skip(&path, "Verknüpfung auf einen Ordner wird nicht verfolgt");
                            continue;
                        }
                        Ok(meta) => meta,
                        Err(err) => {
                            self.skip(&path, format!("Verknüpfungsziel nicht lesbar: {err}"));
                            continue;
                        }
                    }
                } else {
                    match child.metadata() {
                        Ok(meta) => meta,
                        Err(err) => {
                            self.skip(&path, err.to_string());
                            continue;
                        }
                    }
                };
                if !self.accept(&path, &meta) {
                    continue;
                }
                if meta.is_dir() {
                    self.push(path.clone(), name.clone(), Kind::Dir, &meta);
                    subdirs.push(Pending { path, name });
                } else if meta.is_file() {
                    self.push(path, name, Kind::File, &meta);
                } else {
                    self.skip(&path, "Keine reguläre Datei und kein Ordner");
                }
            }
            // Reverse so that the stack pops the subfolders in name order. Their own entries
            // were already pushed, their contents follow after this folder's files.
            stack.extend(subdirs.into_iter().rev());
        }
        Ok(())
    }

    fn accept(&self, path: &Path, meta: &Metadata) -> bool {
        self.filter.is_none_or(|f| f(path, meta))
    }

    fn push(&mut self, path: PathBuf, name: String, kind: Kind, meta: &Metadata) {
        let item = Item::new(path, name, kind, meta);
        if kind == Kind::File {
            self.progress.add_total(1, item.size);
        }
        self.items.push(item);
    }

    fn skip(&mut self, path: &Path, reason: impl Into<String>) {
        self.skipped.push((path.to_owned(), reason.into()));
    }
}
