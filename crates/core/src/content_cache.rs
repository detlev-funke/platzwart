//! File contents kept compressed in memory (zstd), so that a following
//! content search need not read the disk again. Bounded by a budget of
//! compressed bytes; the least recently used files go first. An entry only
//! counts while the file's size and modification time are unchanged.
//! Binary files are remembered as such (without contents), so they are not
//! read again either.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// Bookkeeping per entry on top of the data (path, map slot).
const OVERHEAD: u64 = 96;

/// What the cache knows about a file.
pub enum Cached {
    /// A binary file: no text to search.
    Binary,
    /// The contents, unpacked.
    Text(Vec<u8>),
}

/// How full the cache is, for the status bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// The most compressed bytes the cache may hold (0: off).
    pub budget: u64,
    /// Compressed bytes held (with bookkeeping).
    pub used: u64,
    /// What the held files take unpacked.
    pub unpacked: u64,
    /// Files held, binary ones included.
    pub files: usize,
    /// Lookups answered from memory.
    pub hits: u64,
    /// Lookups that had to read the disk.
    pub misses: u64,
}

/// File contents kept compressed for the next content search; see the module's text.
pub struct ContentCache {
    inner: Mutex<Inner>,
    hits: AtomicU64,
    misses: AtomicU64,
}

#[derive(Default)]
struct Inner {
    budget: u64,
    used: u64,
    unpacked: u64,
    clock: u64,
    entries: HashMap<PathBuf, Entry>,
}

struct Entry {
    len: u64,
    modified: Option<SystemTime>,
    /// `None` for a binary file.
    packed: Option<Arc<[u8]>>,
    last_used: u64,
    cost: u64,
}

impl ContentCache {
    /// A cache holding at most `budget` compressed bytes (0: off).
    pub fn new(budget: u64) -> Self {
        Self { inner: Mutex::new(Inner { budget, ..Default::default() }), hits: AtomicU64::new(0), misses: AtomicU64::new(0) }
    }

    /// The most compressed bytes it may hold (0: off).
    pub fn budget(&self) -> u64 {
        self.inner.lock().map(|i| i.budget).unwrap_or(0)
    }

    /// Changes the budget; a smaller one drops files right away.
    pub fn set_budget(&self, budget: u64) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.budget = budget;
            inner.shrink_to(budget);
        }
    }

    /// Forget every file; the budget stays.
    pub fn clear(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            let budget = inner.budget;
            *inner = Inner { budget, ..Default::default() };
        }
    }

    /// How full it is, for the status bar.
    pub fn stats(&self) -> CacheStats {
        let (budget, used, unpacked, files) =
            self.inner.lock().map(|i| (i.budget, i.used, i.unpacked, i.entries.len())).unwrap_or_default();
        CacheStats {
            budget,
            used,
            unpacked,
            files,
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
        }
    }

    /// The file's contents if they are held and the file is unchanged
    /// (same size and modification time).
    pub fn get(&self, path: &Path, len: u64, modified: Option<SystemTime>) -> Option<Cached> {
        let packed = {
            let mut inner = self.inner.lock().ok()?;
            if inner.budget == 0 {
                return None;
            }
            inner.clock += 1;
            let clock = inner.clock;
            let fresh = match inner.entries.get_mut(path) {
                Some(entry) if entry.len == len && entry.modified == modified => {
                    entry.last_used = clock;
                    Some(entry.packed.clone())
                }
                _ => None,
            };
            if fresh.is_none() {
                self.misses.fetch_add(1, Ordering::Relaxed);
                return None;
            }
            fresh?
        };
        // Unpacked outside the lock: other threads keep going meanwhile.
        let cached = match packed {
            None => Some(Cached::Binary),
            Some(packed) => zstd::bulk::decompress(&packed, len as usize).ok().map(Cached::Text),
        };
        match &cached {
            Some(_) => self.hits.fetch_add(1, Ordering::Relaxed),
            None => self.misses.fetch_add(1, Ordering::Relaxed),
        };
        cached
    }

    /// Keeps the file's contents (`None`: a binary file). Files larger than
    /// an eighth of the budget are not kept, so one cannot push out all others.
    pub fn put(&self, path: &Path, len: u64, modified: Option<SystemTime>, contents: Option<&[u8]>) {
        let budget = self.budget();
        if budget == 0 || len > budget / 8 {
            return;
        }
        let packed: Option<Arc<[u8]>> = match contents {
            Some(bytes) => match zstd::bulk::compress(bytes, 1) {
                Ok(packed) => Some(packed.into()),
                Err(_) => return,
            },
            None => None,
        };
        let cost = OVERHEAD + path.as_os_str().len() as u64 + packed.as_ref().map_or(0, |p| p.len() as u64);
        let Ok(mut inner) = self.inner.lock() else { return };
        inner.clock += 1;
        let entry = Entry { len, modified, packed, last_used: inner.clock, cost };
        let unpacked = if entry.packed.is_some() { len } else { 0 };
        if let Some(old) = inner.entries.insert(path.to_path_buf(), entry) {
            inner.used -= old.cost;
            inner.unpacked -= if old.packed.is_some() { old.len } else { 0 };
        }
        inner.used += cost;
        inner.unpacked += unpacked;
        if inner.used > inner.budget {
            // Make room for a while, not just for this one file.
            let target = inner.budget / 10 * 9;
            inner.shrink_to(target);
        }
    }
}

impl Inner {
    /// Drops the least recently used entries until at most `target` bytes are used.
    fn shrink_to(&mut self, target: u64) {
        if self.used <= target {
            return;
        }
        let mut by_age: Vec<(u64, PathBuf)> = self.entries.iter().map(|(p, e)| (e.last_used, p.clone())).collect();
        by_age.sort_unstable_by_key(|(age, _)| *age);
        for (_, path) in by_age {
            if self.used <= target {
                break;
            }
            if let Some(old) = self.entries.remove(&path) {
                self.used -= old.cost;
                self.unpacked -= if old.packed.is_some() { old.len } else { 0 };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Cached, ContentCache};
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    fn text(cache: &ContentCache, path: &str, len: u64, modified: Option<SystemTime>) -> Option<Vec<u8>> {
        match cache.get(Path::new(path), len, modified)? {
            Cached::Text(bytes) => Some(bytes),
            Cached::Binary => None,
        }
    }

    #[test]
    fn keeps_unchanged_files_and_forgets_old_ones() {
        let cache = ContentCache::new(64 * 1024);
        let t0 = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1000));
        let contents = "Das Treffen ist am Montag. ".repeat(100);
        let len = contents.len() as u64;
        cache.put(Path::new("a.txt"), len, t0, Some(contents.as_bytes()));
        assert_eq!(text(&cache, "a.txt", len, t0).unwrap(), contents.as_bytes());
        // Changed on disk: not from the cache.
        assert!(cache.get(Path::new("a.txt"), len + 1, t0).is_none());
        assert!(cache.get(Path::new("a.txt"), len, Some(SystemTime::UNIX_EPOCH)).is_none());
        // Compressed: repeated text takes far less than it holds.
        let stats = cache.stats();
        assert_eq!((stats.files, stats.unpacked), (1, len));
        assert!(stats.used < len / 4, "{stats:?}");
        assert_eq!((stats.hits, stats.misses), (1, 2));

        // Binary files are remembered without contents.
        cache.put(Path::new("b.bin"), 10, t0, None);
        assert!(matches!(cache.get(Path::new("b.bin"), 10, t0), Some(Cached::Binary)));

        // Over the budget the least recently used go first.
        // Incompressible: xorshift noise.
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let noise: Vec<u8> = (0..4000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 32) as u8
            })
            .collect();
        for ix in 0..40 {
            cache.put(Path::new(&format!("n{ix}")), noise.len() as u64, t0, Some(&noise));
            text(&cache, "a.txt", len, t0); // kept in use
        }
        let stats = cache.stats();
        assert!(stats.used <= stats.budget, "{stats:?}");
        assert!(text(&cache, "a.txt", len, t0).is_some());
        assert!(cache.get(Path::new("n0"), noise.len() as u64, t0).is_none());
        assert!(cache.get(Path::new("n39"), noise.len() as u64, t0).is_some());

        // Off: nothing kept.
        cache.set_budget(0);
        assert_eq!(cache.stats().files, 0);
        cache.put(Path::new("a.txt"), len, t0, Some(contents.as_bytes()));
        assert!(cache.get(Path::new("a.txt"), len, t0).is_none());
    }
}
