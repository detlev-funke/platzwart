//! The folders visited: offered as "Recent folders" in the folder tree.
//! Remembered between runs.

use std::path::{Path, PathBuf};

use platzwart_core::settings;

/// How many folders are remembered.
const KEEP: usize = 300;

#[derive(Clone, Debug, PartialEq)]
pub struct Visit {
    pub path: PathBuf,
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
        let text = settings::read(FILE).unwrap_or_default();
        Self::parse(&text)
    }

    pub fn record(&mut self, path: &Path, now: u64) {
        match self.entries.iter_mut().find(|v| v.path == path) {
            Some(visit) => visit.last = now,
            None => self.entries.push(Visit { path: path.to_path_buf(), last: now }),
        }
        if self.entries.len() > KEEP {
            self.entries.sort_by_key(|v| std::cmp::Reverse(v.last));
            self.entries.truncate(KEEP);
        }
    }

    /// The last visited folders, newest first.
    pub fn recent(&self, n: usize) -> Vec<&Visit> {
        let mut visits: Vec<&Visit> = self.entries.iter().collect();
        visits.sort_by_key(|v| std::cmp::Reverse(v.last));
        visits.truncate(n);
        visits
    }

    pub fn forget(&mut self, path: &Path) {
        self.entries.retain(|v| v.path != path);
    }

    pub fn save(&self) {
        let _ = settings::write(FILE, &self.to_text());
    }

    /// `last<TAB>path` lines; older versions wrote `count<TAB>last<TAB>path`
    /// (the count was for "Frequent folders").
    fn parse(text: &str) -> Self {
        let entries = text
            .lines()
            .filter_map(|line| {
                let (first, rest) = line.split_once('\t')?;
                let first: u64 = first.parse().ok()?;
                // A path starts with a drive or "/", never with a number.
                let older = rest.split_once('\t').and_then(|(last, path)| Some((last.parse().ok()?, path)));
                let (last, path) = older.unwrap_or((first, rest));
                Some(Visit { path: PathBuf::from(path), last })
            })
            .collect();
        Self { entries }
    }

    fn to_text(&self) -> String {
        self.entries.iter().map(|v| format!("{}\t{}\n", v.last, v.path.display())).collect()
    }
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

const FILE: &str = "besucht.txt";

#[cfg(test)]
mod tests {
    use super::{Visit, Visits};
    use std::path::Path;

    fn paths(visits: &[&Visit]) -> Vec<String> {
        visits.iter().map(|v| v.path.display().to_string()).collect()
    }

    /// The last visited first, each folder once, however often it was
    /// visited.
    #[test]
    fn recent_folders() {
        let mut visits = Visits::default();
        for (path, at) in [("C:/a", 1), ("C:/b", 2), ("C:/a", 3), ("C:/c", 4), ("C:/a", 5), ("C:/b", 6)] {
            visits.record(Path::new(path), at);
        }
        assert_eq!(paths(&visits.recent(4)), ["C:/b", "C:/a", "C:/c"]);
        assert_eq!(paths(&visits.recent(2)), ["C:/b", "C:/a"]);
        visits.forget(Path::new("C:/a"));
        assert_eq!(paths(&visits.recent(4)), ["C:/b", "C:/c"]);
    }

    #[test]
    fn survives_a_round_trip() {
        let mut visits = Visits::default();
        visits.record(Path::new("C:\\Users\\me\\Documents"), 42);
        visits.record(Path::new("C:\\Users\\me\\Documents"), 43);
        visits.record(Path::new("/Users/me/a\tb"), 44);
        assert_eq!(visits.to_text(), "43\tC:\\Users\\me\\Documents\n44\t/Users/me/a\tb\n");
        let again = Visits::parse(&visits.to_text());
        assert_eq!(again.entries, visits.entries);
    }

    /// What older versions wrote, with how often a folder was visited, is
    /// still read: only when it was visited last counts.
    #[test]
    fn reads_what_older_versions_wrote() {
        let visits = Visits::parse("3\t100\tC:\\a\n1\t200\t/Users/me/b\n");
        assert_eq!(paths(&visits.recent(4)), ["/Users/me/b", "C:\\a"]);
        assert_eq!(visits.entries.iter().map(|v| v.last).collect::<Vec<_>>(), [100, 200]);
    }
}
