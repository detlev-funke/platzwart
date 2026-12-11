//! Shared progress, pausing and cancellation of one [`crate::create`] or [`crate::extract`] call.

use std::sync::{Condvar, Mutex, PoisonError};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

use crate::ArchiveError;

/// Where [`crate::create`] currently is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Phase {
    /// Walking the entries; the totals are still growing.
    Scanning,
    /// Writing the archive; the totals are final (apart from files that change meanwhile).
    Writing,
    /// The archive is complete.
    Finished,
}

/// Shared progress, pausing and cancellation state of one [`crate::create`] or
/// [`crate::extract`] call.
///
/// All methods take `&self`; share it with the UI thread (e.g. in an `Arc`).
#[derive(Debug, Default)]
pub struct Progress {
    total_files: AtomicU64,
    total_bytes: AtomicU64,
    files_done: AtomicU64,
    bytes_done: AtomicU64,
    cancelled: AtomicBool,
    paused: AtomicBool,
    /// How many threads of the work stand at a check, waiting while paused.
    held: AtomicU64,
    /// Held while the flags change that paused work waits for.
    pause_lock: Mutex<()>,
    wake: Condvar,
    phase: AtomicU8,
    current: Mutex<String>,
}

impl Progress {
    /// Nothing counted yet, not cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests cancellation. The call stops at the next check (between files and between
    /// chunks of a file) and returns `Err(Cancelled)`. [`crate::create`] deletes its partial
    /// archive; [`crate::extract`] removes only the file it was writing and keeps the rest.
    pub fn cancel(&self) {
        let _guard = self.pause_lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.cancelled.store(true, Ordering::SeqCst);
        self.wake.notify_all();
    }

    /// The call waits at its next check (between files and between chunks of a file) until
    /// [`Progress::resume`] or [`Progress::cancel`].
    pub fn pause(&self) {
        let _guard = self.pause_lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.paused.store(true, Ordering::SeqCst);
    }

    /// A paused call goes on.
    pub fn resume(&self) {
        let _guard = self.pause_lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.paused.store(false, Ordering::SeqCst);
        self.wake.notify_all();
    }

    /// Whether [`Progress::pause`] was called (and not resumed since).
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// Whether the call has reached a check since [`Progress::pause`] and waits there: from
    /// then on it reads and writes nothing until resumed or cancelled. Before, what was on its
    /// way when the pause came (a chunk being compressed) still arrives – pausing, not paused.
    pub fn is_held(&self) -> bool {
        self.held.load(Ordering::SeqCst) > 0
    }

    /// Whether [`Progress::cancel`] was called.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Where the call currently is.
    pub fn phase(&self) -> Phase {
        match self.phase.load(Ordering::Relaxed) {
            0 => Phase::Scanning,
            1 => Phase::Writing,
            _ => Phase::Finished,
        }
    }

    /// Number of files found by the scan (directories not counted).
    pub fn total_files(&self) -> u64 {
        self.total_files.load(Ordering::Relaxed)
    }

    /// Total size of the files found by the scan.
    pub fn total_bytes(&self) -> u64 {
        self.total_bytes.load(Ordering::Relaxed)
    }

    /// Files finished so far (stored or skipped).
    pub fn files_done(&self) -> u64 {
        self.files_done.load(Ordering::Relaxed)
    }

    /// Bytes finished so far (skipped files count with their full size).
    pub fn bytes_done(&self) -> u64 {
        self.bytes_done.load(Ordering::Relaxed)
    }

    /// While scanning, the folder being read; while writing, the archive path of the file being
    /// compressed. Empty when finished.
    pub fn current_file(&self) -> String {
        self.current.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// Completed fraction in `0.0..=1.0` (by bytes, or by files when all files are empty).
    /// 0 while scanning, at most 0.99 while writing, 1 when finished.
    ///
    /// Bytes count when the compressor takes them. Multithreaded compressors (7z LZMA2, zstd)
    /// buffer some chunks ahead, so for 7z with large files the last part of the work can
    /// happen after `bytes_done` reached `total_bytes`; the cap keeps a UI from showing 100 %
    /// during that time.
    pub fn fraction(&self) -> f64 {
        match self.phase() {
            Phase::Scanning => 0.0,
            Phase::Finished => 1.0,
            Phase::Writing => {
                let (done, total) = match self.total_bytes() {
                    0 => (self.files_done(), self.total_files()),
                    total => (self.bytes_done(), total),
                };
                if total == 0 {
                    0.0
                } else {
                    (done as f64 / total as f64).clamp(0.0, 0.99)
                }
            }
        }
    }

    pub(crate) fn set_phase(&self, phase: Phase) {
        let value = match phase {
            Phase::Scanning => 0,
            Phase::Writing => 1,
            Phase::Finished => 2,
        };
        self.phase.store(value, Ordering::Relaxed);
    }

    pub(crate) fn set_current(&self, current: String) {
        if let Ok(mut guard) = self.current.lock() {
            *guard = current;
        }
    }

    /// A check: waits while paused; `true` once cancelled.
    pub(crate) fn halt(&self) -> bool {
        if self.is_paused() && !self.is_cancelled() {
            let mut guard = self.pause_lock.lock().unwrap_or_else(PoisonError::into_inner);
            self.held.fetch_add(1, Ordering::SeqCst);
            while self.is_paused() && !self.is_cancelled() {
                guard = self.wake.wait(guard).unwrap_or_else(PoisonError::into_inner);
            }
            self.held.fetch_sub(1, Ordering::SeqCst);
        }
        self.is_cancelled()
    }

    pub(crate) fn check_cancel(&self) -> Result<(), ArchiveError> {
        if self.halt() {
            Err(ArchiveError::Cancelled)
        } else {
            Ok(())
        }
    }

    pub(crate) fn add_total(&self, files: u64, bytes: u64) {
        self.total_files.fetch_add(files, Ordering::Relaxed);
        self.total_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    pub(crate) fn add_bytes(&self, bytes: u64) {
        self.bytes_done.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Marks a file as done after `read` of its `expected` (scanned) bytes were counted with
    /// [`Self::add_bytes`]. Keeps `bytes_done <= total_bytes` when the file changed size.
    pub(crate) fn finish_file(&self, expected: u64, read: u64) {
        if read < expected {
            self.add_bytes(expected - read);
        } else if read > expected {
            self.total_bytes
                .fetch_add(read - expected, Ordering::Relaxed);
        }
        self.files_done.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;

    /// Held only while waiting at a check: not when merely paused, not after
    /// resuming.
    #[test]
    fn held_while_waiting_at_a_check() {
        let progress = Arc::new(Progress::new());
        progress.pause();
        assert!(!progress.is_held(), "paused, not yet at a check");
        let worker = {
            let progress = Arc::clone(&progress);
            thread::spawn(move || progress.halt())
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !progress.is_held() {
            assert!(Instant::now() < deadline, "reaches the check");
            thread::sleep(Duration::from_millis(1));
        }
        thread::sleep(Duration::from_millis(50));
        assert!(!worker.is_finished(), "waits there");
        progress.resume();
        assert!(!worker.join().unwrap(), "not cancelled");
        assert!(!progress.is_held(), "gone on");
    }
}
