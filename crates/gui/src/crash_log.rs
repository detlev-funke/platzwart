//! A panic ends Platzwart without a word: release builds have no console.
//! What it said is kept in `absturz.txt` in the settings folder – the
//! newest at the end, the file kept small – to be looked up afterwards.

use std::io::Write as _;
use std::path::Path;

/// The most the file keeps; past that it starts over.
const MAX_BYTES: u64 = 256 * 1024;

/// From now on every panic is written down, too (and still printed).
pub fn install() {
    let Some(file) = platzwart_core::browse::config_dir().map(|d| d.join("absturz.txt")) else { return };
    let elevated = cfg!(windows) && !crate::shell::can_elevate();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let time = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let thread = std::thread::current();
        append(&file, &entry(&time, thread.name().unwrap_or("?"), elevated, &info.to_string()));
        previous(info);
    }));
}

/// One panic, as written down: when, which Platzwart and thread, what.
fn entry(time: &str, thread: &str, elevated: bool, what: &str) -> String {
    let rights = if elevated { " · administrator" } else { "" };
    format!("{time} · Platzwart {} · thread {thread}{rights}\n{what}\n\n", crate::version::VERSION)
}

fn append(file: &Path, text: &str) {
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let full = std::fs::metadata(file).is_ok_and(|m| m.len() + text.len() as u64 > MAX_BYTES);
    let mut options = std::fs::OpenOptions::new();
    if full {
        options.write(true).truncate(true);
    } else {
        options.append(true);
    }
    if let Ok(mut opened) = options.create(true).open(file) {
        let _ = opened.write_all(text.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_BYTES, append, entry};

    /// Entries go to the end; once the file would grow past its limit, it
    /// starts over with the newest. (A file of its own in the temporary
    /// folder, never the settings folder.)
    #[test]
    fn writing_panics_down() {
        let line = entry("2026-12-03 17:50:01", "main", true, "panicked at src/app.rs:1:2:\nboom");
        assert_eq!(line, format!("2026-12-03 17:50:01 · Platzwart {} · thread main · administrator\npanicked at src/app.rs:1:2:\nboom\n\n", crate::version::VERSION));
        assert!(!entry("t", "scan", false, "x").contains("administrator"));

        let dir = std::env::temp_dir().join(format!("platzwart-crash-log-{}", std::process::id()));
        let file = dir.join("absturz.txt");
        let _ = std::fs::remove_dir_all(&dir);
        append(&file, "eins\n");
        append(&file, "zwei\n");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "eins\nzwei\n");
        std::fs::write(&file, vec![b'x'; MAX_BYTES as usize - 2]).unwrap();
        append(&file, "drei\n");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "drei\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
