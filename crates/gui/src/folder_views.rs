//! Per folder, the view chosen in it: details or tiles, the sort order and
//! the date groups – only what was set there, each on its own; a folder
//! without settings of its own shows details, sorted by name, ungrouped.
//!
//! Kept in Platzwart's settings folder, not in the folders themselves:
//! Explorer keeps its own view of a folder in the registry (and only the
//! folder's kind in `desktop.ini`), so sharing it is not possible, and a
//! `desktop.ini` of Platzwart's own would turn up in every folder (in git
//! repositories as a new file) and fail where the folder is read-only.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(not(test))]
use std::sync::{LazyLock, Mutex};

/// Folders remembered at most; the one changed longest ago goes first.
const MAX_FOLDERS: usize = 5000;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FolderView {
    pub tiles: Option<bool>,
    /// The column's stable id and whether the other way round.
    pub sort: Option<(String, bool)>,
    pub grouped: Option<bool>,
}

#[derive(Default)]
struct Store {
    /// By `key`: when changed (a counter), the folder, its view.
    folders: HashMap<String, (u64, PathBuf, FolderView)>,
    stamp: u64,
}

/// Paths are compared as the file system does: on Windows regardless of case.
fn key(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) { text.to_lowercase() } else { text.into_owned() }
}

impl Store {
    fn get(&self, path: &Path) -> FolderView {
        self.folders.get(&key(path)).map(|(_, _, view)| view.clone()).unwrap_or_default()
    }

    fn update(&mut self, path: &Path, change: impl FnOnce(&mut FolderView)) {
        self.stamp += 1;
        let key = key(path);
        let entry = self.folders.entry(key.clone()).or_default();
        *entry = (self.stamp, path.to_path_buf(), std::mem::take(&mut entry.2));
        change(&mut entry.2);
        if entry.2 == FolderView::default() {
            self.folders.remove(&key);
        }
        while self.folders.len() > MAX_FOLDERS {
            let Some(oldest) = self.folders.iter().min_by_key(|(_, (stamp, _, _))| *stamp).map(|(key, _)| key.clone()) else { break };
            self.folders.remove(&oldest);
        }
    }

    /// One line per folder, oldest first: the settings, a tab, the path
    /// (last, so it may hold anything but a line break).
    fn text(&self) -> String {
        let mut folders: Vec<_> = self.folders.values().collect();
        folders.sort_by_key(|(stamp, _, _)| *stamp);
        let yes = |on: bool| if on { "ja" } else { "nein" };
        let mut text = String::new();
        for (_, path, view) in folders {
            let path = path.to_string_lossy();
            if path.contains(['\n', '\r']) {
                continue;
            }
            let mut settings = Vec::new();
            if let Some(tiles) = view.tiles {
                settings.push(format!("ansicht={}", if tiles { "kacheln" } else { "details" }));
            }
            if let Some((col, descending)) = &view.sort {
                settings.push(format!("sortierung={col}"));
                settings.push(format!("absteigend={}", yes(*descending)));
            }
            if let Some(grouped) = view.grouped {
                settings.push(format!("datumsgruppen={}", yes(grouped)));
            }
            text.push_str(&format!("{}\t{path}\n", settings.join(";")));
        }
        text
    }

    fn parse(text: &str) -> Store {
        let mut store = Store::default();
        for line in text.lines() {
            let Some((settings, path)) = line.split_once('\t') else { continue };
            let mut view = FolderView::default();
            let mut descending = false;
            let mut col = None;
            for setting in settings.split(';') {
                match setting.split_once('=') {
                    Some(("ansicht", value)) => view.tiles = Some(value == "kacheln"),
                    Some(("sortierung", value)) if !value.is_empty() => col = Some(value.to_string()),
                    Some(("absteigend", value)) => descending = value == "ja",
                    Some(("datumsgruppen", value)) => view.grouped = Some(value == "ja"),
                    _ => {}
                }
            }
            view.sort = col.map(|col| (col, descending));
            if view != FolderView::default() {
                store.update(Path::new(path), |v| *v = view);
            }
        }
        store
    }
}

/// The folders' views, read from the settings at first use. In tests each
/// thread (each test) has its own, starting empty, and nothing is written.
#[cfg(not(test))]
fn with_store<R>(f: impl FnOnce(&mut Store) -> R) -> Option<R> {
    static STORE: LazyLock<Mutex<Store>> = LazyLock::new(|| {
        let text = settings_file().and_then(|f| std::fs::read_to_string(f).ok());
        Mutex::new(text.map(|t| Store::parse(&t)).unwrap_or_default())
    });
    STORE.lock().ok().map(|mut store| f(&mut store))
}

#[cfg(test)]
fn with_store<R>(f: impl FnOnce(&mut Store) -> R) -> Option<R> {
    thread_local! {
        static STORE: std::cell::RefCell<Store> = std::cell::RefCell::default();
    }
    STORE.with_borrow_mut(|store| Some(f(store)))
}

fn settings_file() -> Option<PathBuf> {
    platzwart_core::browse::config_dir().map(|d| d.join("ordneransichten.txt"))
}

/// What was set in the folder at `path` (nothing: as a folder starts).
pub fn get(path: &Path) -> FolderView {
    with_store(|store| store.get(path)).unwrap_or_default()
}

/// Something was set in the folder at `path`: remembered, also for the
/// next start.
pub fn update(path: &Path, change: impl FnOnce(&mut FolderView)) {
    let Some(text) = with_store(|store| {
        store.update(path, change);
        store.text()
    }) else {
        return;
    };
    let Some(file) = settings_file().filter(|_| !cfg!(test)) else { return };
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Written whole and then put in place: a crash never leaves half a file.
    let new = file.with_extension("neu");
    if std::fs::write(&new, text).is_ok() {
        let _ = std::fs::rename(&new, &file);
    }
}

#[cfg(test)]
mod tests {
    use super::{FolderView, MAX_FOLDERS, Store};
    use std::path::Path;

    /// Only what was set is kept, it comes back from the file the same, and
    /// on Windows a folder is the same however its name is written.
    #[test]
    fn kept_per_folder() {
        let mut store = Store::default();
        let photos = Path::new(if cfg!(windows) { r"C:\Bilder\Urlaub" } else { "/Bilder/Urlaub" });
        let code = Path::new(if cfg!(windows) { r"C:\Code\a;b=c" } else { "/Code/a;b=c\tx" });
        store.update(photos, |v| v.tiles = Some(true));
        store.update(photos, |v| v.sort = Some(("Taken".into(), true)));
        store.update(code, |v| v.grouped = Some(true));
        assert_eq!(store.get(photos), FolderView { tiles: Some(true), sort: Some(("Taken".into(), true)), grouped: None });
        assert_eq!(store.get(Path::new("/elsewhere")), FolderView::default());
        if cfg!(windows) {
            assert_eq!(store.get(Path::new(r"c:\bilder\URLAUB")).tiles, Some(true));
        }

        let again = Store::parse(&store.text());
        assert_eq!(again.get(photos), store.get(photos));
        assert_eq!(again.get(code), FolderView { grouped: Some(true), ..FolderView::default() });
        assert_eq!(again.text(), store.text(), "the order is kept too");

        // Everything taken back: nothing left to keep.
        store.update(code, |v| v.grouped = None);
        assert!(!store.text().contains("a;b=c"));
        assert!(Store::parse("kaputt\nansicht=kacheln\n\t\n").folders.is_empty());
    }

    /// Past the limit, the folder changed longest ago is forgotten.
    #[test]
    fn the_oldest_go_first() {
        let mut store = Store::default();
        for ix in 0..=MAX_FOLDERS {
            store.update(Path::new(&format!("/ordner/{ix}")), |v| v.tiles = Some(true));
            if ix == 10 {
                // Changed again: young again.
                store.update(Path::new("/ordner/0"), |v| v.grouped = Some(true));
            }
        }
        assert_eq!(store.folders.len(), MAX_FOLDERS);
        assert_eq!(store.get(Path::new("/ordner/1")), FolderView::default(), "the oldest is gone");
        assert_eq!(store.get(Path::new("/ordner/0")).tiles, Some(true));
        assert_eq!(store.get(Path::new(&format!("/ordner/{MAX_FOLDERS}"))).tiles, Some(true));
    }
}
