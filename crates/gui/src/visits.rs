//! The folders visited: offered as "Zuletzt besucht" and "Häufig besucht"
//! in the address field's list. Remembered between runs.

use std::path::{Path, PathBuf};

use platzwart_core::browse;

/// How many folders are remembered.
const KEEP: usize = 300;

#[derive(Clone, Debug, PartialEq)]
pub struct Visit {
    pub path: PathBuf,
    pub count: u32,
    /// Seconds since 1970 of the last visit.
    pub last: u64,
}

#[derive(Default)]
pub struct Visits {
    entries: Vec<Visit>,
}

impl Visits {
    /// The remembered visits (empty if there are none).
    pub fn load() -> Self {
        let text = file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
        Self::parse(&text)
    }

    pub fn record(&mut self, path: &Path, now: u64) {
        match self.entries.iter_mut().find(|v| v.path == path) {
            Some(visit) => {
                visit.count += 1;
                visit.last = now;
            }
            None => self.entries.push(Visit { path: path.to_path_buf(), count: 1, last: now }),
        }
        if self.entries.len() > KEEP {
            self.entries.sort_by_key(|v| std::cmp::Reverse(v.last));
            self.entries.truncate(KEEP);
        }
    }

    /// The last visited folders, newest first, without those in `shown`.
    pub fn recent(&self, n: usize, shown: &[&Visit]) -> Vec<&Visit> {
        let mut visits: Vec<&Visit> = self.entries.iter().filter(|v| !shown.iter().any(|s| s.path == v.path)).collect();
        visits.sort_by_key(|v| std::cmp::Reverse(v.last));
        visits.truncate(n);
        visits
    }

    /// The most visited folders (at least twice).
    pub fn frequent(&self, n: usize) -> Vec<&Visit> {
        let mut visits: Vec<&Visit> = self.entries.iter().filter(|v| v.count >= 2).collect();
        visits.sort_by_key(|v| (std::cmp::Reverse(v.count), std::cmp::Reverse(v.last)));
        visits.truncate(n);
        visits
    }

    pub fn forget(&mut self, path: &Path) {
        self.entries.retain(|v| v.path != path);
    }

    pub fn save(&self) {
        // Tests must not touch the real settings.
        if let Some(file) = file().filter(|_| !cfg!(test)) {
            if let Some(dir) = file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(file, self.to_text());
        }
    }

    fn parse(text: &str) -> Self {
        let entries = text
            .lines()
            .filter_map(|line| {
                let mut parts = line.splitn(3, '\t');
                let count = parts.next()?.parse().ok()?;
                let last = parts.next()?.parse().ok()?;
                let path = PathBuf::from(parts.next()?);
                Some(Visit { path, count, last })
            })
            .collect();
        Self { entries }
    }

    fn to_text(&self) -> String {
        self.entries.iter().map(|v| format!("{}\t{}\t{}\n", v.count, v.last, v.path.display())).collect()
    }
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn file() -> Option<PathBuf> {
    browse::config_dir().map(|d| d.join("besucht.txt"))
}

#[cfg(test)]
mod tests {
    use super::Visits;
    use std::path::Path;

    #[test]
    fn recent_and_frequent() {
        let mut visits = Visits::default();
        for (path, at) in [("C:/a", 1), ("C:/b", 2), ("C:/a", 3), ("C:/c", 4), ("C:/a", 5), ("C:/b", 6)] {
            visits.record(Path::new(path), at);
        }
        let frequent = visits.frequent(4);
        assert_eq!(frequent.iter().map(|v| v.path.to_str().unwrap()).collect::<Vec<_>>(), ["C:/a", "C:/b"]);
        // Recent leaves out what is listed as frequent already.
        let recent = visits.recent(4, &frequent);
        assert_eq!(recent.iter().map(|v| v.path.to_str().unwrap()).collect::<Vec<_>>(), ["C:/c"]);
        visits.forget(Path::new("C:/a"));
        assert_eq!(visits.frequent(4).len(), 1);
    }

    #[test]
    fn survives_a_round_trip() {
        let mut visits = Visits::default();
        visits.record(Path::new("C:\\Users\\me\\Documents"), 42);
        visits.record(Path::new("C:\\Users\\me\\Documents"), 43);
        let again = Visits::parse(&visits.to_text());
        assert_eq!(again.entries, visits.entries);
    }
}
