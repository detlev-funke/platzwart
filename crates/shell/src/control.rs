//! Pausing and stopping long work from another thread – a file operation,
//! a search – and how far it is.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};

/// Shared between the thread that does the work and the one that steers
/// it (put it in an `Arc`). The work asks [`Control::stop_here`] where it
/// may stop – between files, between blocks of a large one: paused, it
/// waits there; cancelled, it stops.
#[derive(Debug)]
pub struct Control {
    paused: AtomicBool,
    cancelled: AtomicBool,
    done: AtomicU64,
    total: AtomicU64,
    /// Held while the flags change that paused work waits for.
    lock: Mutex<()>,
    wake: Condvar,
    /// Tests: [`Control::stop_here`] passes this many more times, then
    /// pauses by itself (`u64::MAX`: never).
    #[cfg(test)]
    pass: AtomicU64,
}

impl Default for Control {
    fn default() -> Self {
        Self::new()
    }
}

impl Control {
    /// Running, not cancelled, nothing counted.
    pub fn new() -> Self {
        Self {
            paused: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            lock: Mutex::new(()),
            wake: Condvar::new(),
            #[cfg(test)]
            pass: AtomicU64::new(u64::MAX),
        }
    }

    /// The work waits at its next stop until [`Control::resume`] or
    /// [`Control::cancel`].
    pub fn pause(&self) {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.paused.store(true, Ordering::SeqCst);
    }

    /// Paused work goes on.
    pub fn resume(&self) {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.paused.store(false, Ordering::SeqCst);
        self.wake.notify_all();
    }

    /// The work stops at its next stop – also where it waits, paused.
    pub fn cancel(&self) {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.cancelled.store(true, Ordering::SeqCst);
        self.wake.notify_all();
    }

    /// Paused (the work may still be on its way to its next stop).
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// Cancelled (the work may still be on its way to its next stop).
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// For the work: a place where it may stop. While paused this waits;
    /// `true` once cancelled – the work stops then.
    pub fn stop_here(&self) -> bool {
        // (One thread does the work: no race.)
        #[cfg(test)]
        match self.pass.load(Ordering::SeqCst) {
            u64::MAX => {}
            0 => {
                self.pass.store(u64::MAX, Ordering::SeqCst);
                self.pause();
            }
            n => self.pass.store(n - 1, Ordering::SeqCst),
        }
        if self.is_paused() && !self.is_cancelled() {
            let mut guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
            while self.is_paused() && !self.is_cancelled() {
                guard = self.wake.wait(guard).unwrap_or_else(PoisonError::into_inner);
            }
        }
        self.is_cancelled()
    }

    /// Tests: [`Control::stop_here`] lets the work pass `stops` more times,
    /// then pauses – the work waits right there.
    #[cfg(test)]
    pub(crate) fn pause_after(&self, stops: u64) {
        self.pass.store(stops, Ordering::SeqCst);
    }

    /// More to do (bytes, files – one unit for one operation).
    pub fn add_total(&self, units: u64) {
        self.total.fetch_add(units, Ordering::Relaxed);
    }

    /// Done some more of it.
    pub fn add_done(&self, units: u64) {
        self.done.fetch_add(units, Ordering::Relaxed);
    }

    /// How far, where the work tells both at once.
    pub fn set_progress(&self, done: u64, total: u64) {
        self.total.store(total, Ordering::Relaxed);
        self.done.store(done, Ordering::Relaxed);
    }

    /// Done and in all, so far.
    pub fn progress(&self) -> (u64, u64) {
        (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed))
    }

    /// How far, 0.0 to 1.0; `None` while there is nothing counted.
    pub fn fraction(&self) -> Option<f32> {
        let (done, total) = self.progress();
        (total > 0).then(|| (done as f64 / total as f64).clamp(0.0, 1.0) as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::Control;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    /// Work that counts its steps, asking at each whether to stop.
    fn work(control: Arc<Control>, steps: Arc<AtomicU64>) -> std::thread::JoinHandle<bool> {
        std::thread::spawn(move || {
            for _ in 0..1000 {
                if control.stop_here() {
                    return false;
                }
                steps.fetch_add(1, Ordering::SeqCst);
            }
            true
        })
    }

    /// Paused, the work waits at its stop and goes on when resumed; not
    /// paused it runs through (the other side of the same check).
    #[test]
    fn paused_work_waits_and_goes_on() {
        let control = Arc::new(Control::new());
        control.pause();
        let steps = Arc::new(AtomicU64::new(0));
        let worker = work(control.clone(), steps.clone());
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(steps.load(Ordering::SeqCst), 0, "waits while paused");
        assert!(!worker.is_finished());
        control.resume();
        assert!(worker.join().unwrap(), "ran through");
        assert_eq!(steps.load(Ordering::SeqCst), 1000);

        let running = Arc::new(Control::new());
        let steps = Arc::new(AtomicU64::new(0));
        assert!(work(running, steps.clone()).join().unwrap());
        assert_eq!(steps.load(Ordering::SeqCst), 1000);
    }

    /// Cancelled, also while paused: the work stops at once.
    #[test]
    fn cancel_wakes_paused_work() {
        let control = Arc::new(Control::new());
        control.pause_after(10);
        let steps = Arc::new(AtomicU64::new(0));
        let worker = work(control.clone(), steps.clone());
        while !control.is_paused() {
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(steps.load(Ordering::SeqCst), 10, "paused by itself after ten stops");
        control.cancel();
        assert!(!worker.join().unwrap(), "stopped");
        assert_eq!(steps.load(Ordering::SeqCst), 10);
    }

    #[test]
    fn progress() {
        let control = Control::new();
        assert_eq!(control.fraction(), None);
        control.add_total(200);
        control.add_done(50);
        assert_eq!(control.fraction(), Some(0.25));
        control.set_progress(300, 200);
        assert_eq!(control.fraction(), Some(1.0), "never past the end");
    }
}
