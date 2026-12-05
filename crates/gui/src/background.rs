//! Reading in the background for the views – the photos' EXIF (`photos`),
//! the tiles' pictures (`tiles`): a few threads of their own work through
//! a line of wishes, and what they deliver is taken in on the app's thread
//! every [`POLL`] while some is coming, the views that asked drawn again.
//!
//! Which wish comes next – and which are given up – is the line's rule, a
//! [`Line`] of each reader's own; the threads, their stopping and the
//! taking in are the same for all.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::{Context, EntityId, Task};

/// While results are coming, they are taken in this often.
pub const POLL: Duration = Duration::from_millis(25);

/// The rule of a line of wishes.
pub trait Line: Default + Send + 'static {
    /// What a thread works on (a path, a path and a size …).
    type Wish: Send + 'static;

    /// The next wish to work on, and those given up meanwhile.
    fn next(&mut self, now: Instant) -> (Option<Self::Wish>, Vec<Self::Wish>);

    /// The work on `wish` is done (before its result is sent).
    fn done(&mut self, _wish: &Self::Wish) {}

    /// With nothing to do, the threads look again after this long (wishes
    /// may go stale); `None`: only when woken.
    fn idle(&self) -> Option<Duration> {
        None
    }
}

/// What a thread delivers.
pub enum Outcome<W, V> {
    /// Worked on: its result.
    Done(W, V),
    /// Given up by the line's rule.
    GivenUp(W),
}

struct State<L> {
    line: L,
    stopped: bool,
}

/// The reading threads; they end when this is dropped.
pub struct Readers<L: Line> {
    state: Arc<(Mutex<State<L>>, Condvar)>,
}

impl<L: Line> Readers<L> {
    /// `threads` threads named `name-0` …, each doing `work` on the next wish
    /// again and again; what they deliver comes out of the receiver.
    pub fn start<V: Send + 'static>(
        threads: usize,
        name: &str,
        work: impl Fn(&L::Wish) -> V + Send + Sync + 'static,
    ) -> (Self, async_channel::Receiver<Outcome<L::Wish, V>>) {
        let state = Arc::new((Mutex::new(State { line: L::default(), stopped: false }), Condvar::new()));
        let (sender, results) = async_channel::unbounded();
        let work = Arc::new(work);
        for n in 0..threads {
            let (state, sender, work) = (state.clone(), sender.clone(), work.clone());
            let _ = std::thread::Builder::new().name(format!("{name}-{n}")).spawn(move || run(&state, &sender, &*work));
        }
        (Readers { state }, results)
    }

    /// Changes the line (a wish more, say) and wakes a thread.
    pub fn want(&self, change: impl FnOnce(&mut L, Instant)) {
        let (lock, ready) = &*self.state;
        if let Ok(mut state) = lock.lock() {
            change(&mut state.line, Instant::now());
            ready.notify_one();
        }
    }
}

impl<L: Line> Drop for Readers<L> {
    fn drop(&mut self) {
        let (lock, ready) = &*self.state;
        if let Ok(mut state) = lock.lock() {
            state.stopped = true;
        }
        ready.notify_all();
    }
}

/// One thread: the next wish, again and again, until stopped or nobody
/// takes the results any more.
fn run<L: Line, V>(
    state: &(Mutex<State<L>>, Condvar),
    results: &async_channel::Sender<Outcome<L::Wish, V>>,
    work: &dyn Fn(&L::Wish) -> V,
) {
    let (lock, ready) = state;
    loop {
        let (next, given_up) = {
            let Ok(mut state) = lock.lock() else { return };
            loop {
                if state.stopped {
                    return;
                }
                let (next, given_up) = state.line.next(Instant::now());
                if next.is_some() || !given_up.is_empty() {
                    break (next, given_up);
                }
                state = match state.line.idle() {
                    Some(idle) => match ready.wait_timeout(state, idle) {
                        Ok((state, _)) => state,
                        Err(_) => return,
                    },
                    None => match ready.wait(state) {
                        Ok(state) => state,
                        Err(_) => return,
                    },
                };
            }
        };
        for wish in given_up {
            if results.send_blocking(Outcome::GivenUp(wish)).is_err() {
                return;
            }
        }
        if let Some(wish) = next {
            let value = work(&wish);
            if let Ok(mut state) = lock.lock() {
                state.line.done(&wish);
            }
            if results.send_blocking(Outcome::Done(wish, value)).is_err() {
                return;
            }
        }
    }
}

/// What [`take_in`]'s caller did with a round of results.
pub struct TakenIn {
    /// The views to draw again.
    pub notify: Vec<EntityId>,
    /// Nothing more is coming: the taking in ends.
    pub done: bool,
}

/// Takes in what the threads deliver, every [`POLL`] (the threads do not
/// wake the app): `take` gets each round's results – perhaps none – on the
/// app's thread, and says which views to draw again and whether more is
/// coming; `None` ends it too (the store is gone).
pub fn take_in<T: 'static, M: 'static>(
    results: async_channel::Receiver<M>,
    cx: &mut Context<T>,
    mut take: impl FnMut(Vec<M>) -> Option<TakenIn> + 'static,
) -> Task<()> {
    cx.spawn(async move |_, cx| {
        loop {
            cx.background_executor().timer(POLL).await;
            let mut arrived = Vec::new();
            while let Ok(message) = results.try_recv() {
                arrived.push(message);
            }
            let Some(taken) = take(arrived) else { return };
            cx.update(|cx| {
                for view in taken.notify {
                    cx.notify(view);
                }
            });
            if taken.done {
                return;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{Line, Outcome, Readers};
    use std::time::{Duration, Instant};

    /// Numbers, the one wanted last first; odd ones are given up.
    #[derive(Default)]
    struct Numbers(Vec<u32>);

    impl Line for Numbers {
        type Wish = u32;
        fn next(&mut self, _: Instant) -> (Option<u32>, Vec<u32>) {
            let given_up: Vec<u32> = self.0.iter().copied().filter(|n| n % 2 == 1).collect();
            self.0.retain(|n| n % 2 == 0);
            (self.0.pop(), given_up)
        }
    }

    /// The threads work through the line by its rule and deliver results
    /// and what was given up; dropped, they stop.
    #[test]
    fn readers_follow_the_line() {
        let (readers, results) = Readers::<Numbers>::start(2, "test-readers", |n| n * 10);
        readers.want(|line, _| line.0.extend([2, 3, 4]));
        let mut done = Vec::new();
        let mut given_up = Vec::new();
        let until = Instant::now() + Duration::from_secs(10);
        while done.len() + given_up.len() < 3 && Instant::now() < until {
            match results.recv_blocking() {
                Ok(Outcome::Done(n, v)) => done.push((n, v)),
                Ok(Outcome::GivenUp(n)) => given_up.push(n),
                Err(_) => break,
            }
        }
        done.sort();
        assert_eq!(done, [(2, 20), (4, 40)]);
        assert_eq!(given_up, [3]);
        drop(readers);
    }
}
