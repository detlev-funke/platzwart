//! Quick access: pinned folders, stored as `label<TAB>path` lines in the
//! config folder. The first start seeds it with Desktop, Documents,
//! Downloads … (named in the UI language).

use std::path::{Path, PathBuf};

use platzwart_core::browse;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Favorite {
    pub label: String,
    pub path: PathBuf,
}

fn file() -> Option<PathBuf> {
    browse::config_dir().map(|d| d.join("schnellzugriff.txt"))
}

pub fn load() -> Vec<Favorite> {
    let stored = file().and_then(|f| std::fs::read_to_string(f).ok());
    match stored {
        Some(text) => text
            .lines()
            .filter_map(|line| {
                let (label, path) = line.split_once('\t')?;
                Some(Favorite { label: label.to_string(), path: PathBuf::from(path) })
            })
            .collect(),
        None => known_folders().into_iter().map(|(label, path)| Favorite { label, path }).collect(),
    }
}

/// The user's standard folders (see `browse::known_folders`), named in the
/// UI language.
pub fn known_folders() -> Vec<(String, PathBuf)> {
    browse::known_folders().into_iter().map(|(label, path)| (known_folder_name(&label).to_string(), path)).collect()
}

/// The UI name for one of the English names `browse::known_folders` gives.
fn known_folder_name(label: &str) -> &str {
    match label {
        "Desktop" => tr!("Desktop"),
        "Documents" => tr!("Documents"),
        "Downloads" => tr!("Downloads"),
        "Pictures" => tr!("Pictures"),
        "Music" => tr!("Music"),
        "Videos" => tr!("Videos"),
        "Movies" => tr!("Movies"),
        other => other,
    }
}

pub fn save(favorites: &[Favorite]) {
    let Some(file) = file() else { return };
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let text: String = favorites
        .iter()
        .map(|f| format!("{}\t{}\n", f.label, f.path.display()))
        .collect();
    let _ = std::fs::write(file, text);
}

/// A favorite for `path`, labelled with its folder name.
pub fn for_path(path: &Path) -> Favorite {
    let label = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    Favorite { label, path: path.to_path_buf() }
}
