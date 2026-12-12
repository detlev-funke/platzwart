//! The index of all drives: one per process, shared by all its windows.
//! It holds the tree and the scans filling it; each window sees the tree
//! through a lens of its own (what its exclusions leave out).
//!
//! Network drives and the network are read only when opened (see
//! [`Index::open`] and [`network`]). What other programs change on disk is
//! followed (see [`follow`]); what of it concerns files is counted, as
//! it is reported, in the [`Activity`] (see `changes`).

mod follow;
pub mod network;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::*;
use platzwart_core::activity::{self, Activity, Filter};
use platzwart_core::browse::{self, DriveInfo};
use platzwart_core::network::UncPath;
use platzwart_core::{ALL, FsTree, LensId, NodeId, Scanner, SharedFsTree, scan};

use crate::model::SharedTree;
use follow::Follow;
use network::{Network, Search, Trouble};

/// How often scan results are put into the tree.
const TICK: Duration = Duration::from_millis(150);
/// How long one tick may spend on that (the scanners run ahead in the
/// background; the rest comes next tick).
const APPLY_BUDGET: Duration = Duration::from_millis(30);
/// The windows hear of what changed on disk at most this often (see
/// [`ActivityChanged`]).
const ACTIVITY_EVERY: Duration = Duration::from_secs(1);

pub struct Index {
    tree: SharedFsTree,
    /// Reading all drives.
    main_scan: Option<Scanner>,
    /// Reading single folders again.
    rescans: Vec<Scanner>,
    drives: Vec<DriveInfo>,
    scanned_drives: usize,
    /// How long the last scan of all drives took (until cancelled, if so).
    scan_time: Option<Duration>,
    scan_cancelled: bool,
    /// The last lens handed out.
    last_lens: LensId,
    /// The computers and shares of the network, found in the background.
    network: Network,
    /// Following what other programs change on disk; `None` where the
    /// system offers no watching.
    follow: Option<Follow>,
    /// What changed on disk lately, file by file: fed by the watcher's
    /// thread (see `Activity::tap`).
    activity: activity::Shared,
    /// What the windows were told last: the activity's generation, whether
    /// changes came per second then, and when.
    activity_told: (u64, bool, Instant),
    /// Shared with each [`Paused`] there is.
    paused: Arc<()>,
    /// A thread taking note of the file lists in the tree read.
    learning: Option<Task<()>>,
    _ticker: Task<()>,
    /// Asking the drives before the scan of all of them.
    asking: Option<Task<()>>,
}

/// While it lives, what scans and other programs bring waits (see
/// [`Index::pause`]).
pub struct Paused {
    _held: Arc<()>,
}

/// A new tree (all drives read anew): the windows start over on it.
pub struct NewTree;

/// The [`Activity`] changed – told at most every [`ACTIVITY_EVERY`], and
/// once more when changes stop coming (the changes per second fall to
/// none).
pub struct ActivityChanged;

impl EventEmitter<ActivityChanged> for Index {}

impl EventEmitter<NewTree> for Index {}

/// A place in the network that cannot be reached (see
/// [`Index::reach`]); the windows that wanted it say so.
impl EventEmitter<Trouble> for Index {}

/// A login to a place in the network went through (see [`Index::log_in`]):
/// `\\server` or `\\server\share`.
pub struct LoggedIn(pub std::path::PathBuf);

impl EventEmitter<LoggedIn> for Index {}

struct Shared(Entity<Index>);

impl Global for Shared {}

impl Index {
    /// The index of this process; the first window makes it, which starts
    /// the scan of all drives.
    pub fn shared(cx: &mut App) -> Entity<Index> {
        if let Some(shared) = cx.try_global::<Shared>() {
            return shared.0.clone();
        }
        let index = cx.new(Index::new);
        cx.set_global(Shared(index.clone()));
        index
    }

    fn new(cx: &mut Context<Self>) -> Self {
        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |this, cx| this.drain(cx)).is_err() {
                    break;
                }
            }
        });
        // Filtered as the options say once a window is there (see `changes`).
        let activity = Activity::shared(Filter::default());
        let mut index = Self {
            tree: SharedFsTree::new(FsTree::new([])),
            main_scan: None,
            rescans: Vec::new(),
            paused: Arc::new(()),
            learning: None,
            drives: Vec::new(),
            scanned_drives: 0,
            scan_time: None,
            scan_cancelled: false,
            last_lens: ALL,
            network: Network::new(),
            follow: Follow::new(Some(Activity::tap(&activity))),
            activity,
            activity_told: (0, false, Instant::now()),
            _ticker: ticker,
            asking: None,
        };
        // Tests give a tree of their own (see `replace`).
        if !cfg!(test) {
            index.start_scan(cx);
        }
        index
    }

    /// A lens for a new window.
    pub fn new_lens(&mut self) -> LensId {
        self.last_lens += 1;
        self.last_lens
    }

    /// A window is gone: so is its lens (and the room it took).
    pub fn release(&mut self, lens: LensId) {
        self.tree.write().drop_lens(lens);
        if let Some(follow) = &mut self.follow {
            follow.forget(lens);
        }
    }

    /// The window with `lens` shows `dirs`: what other programs change
    /// there is followed at once – where the drive is not watched whole, a
    /// folder newly opened is compared with the disk, with everything below
    /// it.
    pub fn show(&mut self, lens: LensId, dirs: Vec<PathBuf>) {
        if let Some(follow) = &mut self.follow {
            follow.show(lens, dirs, &self.tree);
        }
    }

    /// What changed on disk lately, file by file.
    pub fn activity(&self) -> &activity::Shared {
        &self.activity
    }

    /// Tells the windows the activity changed: at most every
    /// [`ACTIVITY_EVERY`], and once more when changes stop coming.
    fn tell_activity(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let (told, coming, at) = self.activity_told;
        if now.duration_since(at) < ACTIVITY_EVERY {
            return;
        }
        let (generation, rate) = {
            let activity = Activity::lock(&self.activity);
            (activity.generation(), activity.rate(now))
        };
        if generation != told || coming {
            self.activity_told = (generation, rate > 0.0, now);
            cx.emit(ActivityChanged);
        }
    }

    /// Still comparing a folder opened with the disk.
    #[cfg(test)]
    pub fn comparing(&self) -> bool {
        self.follow.as_ref().is_some_and(Follow::comparing)
    }

    /// Follows what other programs change on these drives (or folders):
    /// `whole` watched with everything below them; on those `checked` a
    /// folder opened is compared with the disk, with everything below it;
    /// nothing of what `excluded` holds.
    pub(crate) fn follow_whole(&mut self, whole: Vec<PathBuf>, checked: Vec<PathBuf>, excluded: Vec<PathBuf>) {
        if let Some(follow) = &mut self.follow {
            follow.follow_whole(whole, checked, excluded);
        }
    }

    /// The tree as the window with `lens` sees it.
    pub fn tree(&self, lens: LensId) -> SharedTree {
        SharedTree::of(self.tree.clone(), lens)
    }

    /// Keeps what scans and other programs bring out of the tree while the
    /// guard lives: a thread works out something the window puts into the
    /// tree then, which only fits the tree as it was (see
    /// `Platzwart::count_exclusions`).
    pub fn pause(&self) -> Paused {
        Paused { _held: self.paused.clone() }
    }

    #[cfg(test)]
    pub fn is_paused(&self) -> bool {
        Arc::strong_count(&self.paused) > 1
    }

    /// Reads `root` alone, into a new tree, as the scan of all drives.
    #[cfg(test)]
    pub fn scan_only(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let (tree, scanner) = scan::start_with(vec![scan::ScanRoot { path: root, label: String::new() }], Vec::new(), Vec::new());
        self.replace(tree, cx);
        self.main_scan = Some(scanner);
    }

    /// Whether `tree` is this index's current tree (not one replaced since).
    fn holds(&self, tree: &SharedTree) -> bool {
        tree.key().0 == self.tree.key()
    }

    /// Reads all drives anew, into a new tree.
    pub fn start_scan(&mut self, cx: &mut Context<Self>) {
        self.start_scan_with(Drives::ask, cx);
    }

    /// What the drives are is asked on a thread (`ask`) – each one, a
    /// network drive that is not there perhaps for seconds –; the scan
    /// starts once they answered, the tree there was stays meanwhile.
    fn start_scan_with(&mut self, ask: impl FnOnce() -> Drives + Send + 'static, cx: &mut Context<Self>) {
        if let Some(scanner) = self.main_scan.take() {
            scanner.cancel();
        }
        let asked = cx.background_executor().spawn(async move { ask() });
        self.asking = Some(cx.spawn(async move |this, cx| {
            let drives = asked.await;
            this.update(cx, |index, cx| {
                index.asking = None;
                index.scan(drives, cx);
            })
            .ok();
        }));
    }

    /// Reads the drives as they answered, into a new tree.
    fn scan(&mut self, drives: Drives, cx: &mut Context<Self>) {
        let Drives { all, roots, excluded, on_demand, whole, checked } = drives;
        self.drives = all;
        self.scanned_drives = roots.len();
        let (tree, scanner) = scan::start_with(roots, on_demand, excluded.clone());
        self.replace(tree, cx);
        self.main_scan = Some(scanner);
        // From the start: what changes in what is read already is followed,
        // the rest is read as it is then.
        self.follow_whole(whole, checked, excluded);
    }

    /// Takes `tree` instead of the one there was; the windows follow.
    pub fn replace(&mut self, tree: FsTree, cx: &mut Context<Self>) {
        self.tree = SharedFsTree::new(tree);
        self.network = Network::new();
        self.rescans.clear();
        self.scan_time = None;
        self.scan_cancelled = false;
        if let Some(follow) = &mut self.follow {
            follow.restart();
        }
        // Lists edited elsewhere meanwhile are read again.
        crate::marks::forget();
        cx.emit(NewTree);
        cx.notify();
    }

    pub fn cancel_scan(&mut self) {
        self.asking = None;
        if let Some(scanner) = self.main_scan.take() {
            scanner.cancel();
            self.scan_time = Some(scanner.elapsed());
            self.scan_cancelled = true;
        }
    }

    /// Reads these folders of `tree` again – if it still is the tree. In the
    /// network, the network itself looks for computers again and a
    /// computer for its shares; a folder not read yet is read now.
    pub fn rescan(&mut self, tree: &SharedTree, dirs: &[NodeId]) {
        if !self.holds(tree) {
            return;
        }
        let mut whole = self.tree.write();
        let mut rest = Vec::new();
        for &dir in dirs {
            if self.network.refresh(&whole, dir) {
                continue;
            }
            if whole.node(dir).on_demand {
                self.rescans.extend(self.network.open(&mut whole, dir));
            } else {
                rest.push(dir);
            }
        }
        self.rescans.extend(scan::rescan(&mut whole, &rest));
    }

    /// `node` of `tree` was opened (or unfolded): a network drive or a
    /// folder in the network is read now if it waits for that, the network
    /// looks for its computers, a computer for its shares.
    pub fn open(&mut self, tree: &SharedTree, node: NodeId) {
        if self.holds(tree) {
            let scanner = self.network.open(&mut self.tree.write(), node);
            self.rescans.extend(scanner);
        }
    }

    /// Goes to `path` in the network: what is missing on the way is looked
    /// for (a window waits for the folder to show up in the tree). What
    /// cannot be reached comes as a [`Trouble`].
    pub fn reach(&mut self, tree: &SharedTree, path: UncPath, cx: &mut Context<Self>) {
        if self.holds(tree) {
            let (scanners, troubles) = self.network.reach(&mut self.tree.write(), path);
            self.rescans.extend(scanners);
            for trouble in troubles {
                cx.emit(trouble);
            }
        }
    }

    /// Asks this network from now on (tests: a fake one).
    #[cfg(test)]
    pub fn use_network(&mut self, network: Network) {
        self.network = network;
    }

    /// Logs in to the share `share` of `server` (or the computer) as
    /// `login`, then goes on to `then`. Whether it went through comes as
    /// [`LoggedIn`] or a [`Trouble`].
    pub fn log_in(&mut self, tree: &SharedTree, server: String, share: Option<String>, login: network::Login, then: Option<UncPath>) {
        if self.holds(tree) {
            self.network.log_in(server, share, login, then);
        }
    }

    /// How far the search for the network's computers is (in this process).
    pub fn network_search(cx: &App) -> Search {
        cx.try_global::<Shared>().map_or(Search::NotYet, |shared| shared.0.read(cx).network.search())
    }

    /// Lists `dirs` again, their own entries only: something changed there
    /// outside the app (see `scan::relist`).
    pub fn relist(&mut self, tree: &SharedTree, dirs: &[NodeId]) {
        if self.holds(tree)
            && let Some(scanner) = scan::relist(&mut self.tree.write(), dirs)
        {
            self.rescans.push(scanner);
        }
    }

    /// Puts what the scans and the network found meanwhile into the tree,
    /// and what other programs changed.
    fn drain(&mut self, cx: &mut Context<Self>) {
        // Heard on the watcher's thread: told also while the tree waits.
        self.tell_activity(cx);
        let shared = self.tree.clone();
        // While a thread reads the tree – or works out something for it –,
        // nothing is waited for: what came stays with the scanners and the
        // watcher until a later tick.
        if Arc::strong_count(&self.paused) > 1 {
            return;
        }
        let Some(mut tree) = shared.try_write() else { return };
        if let Some(follow) = &mut self.follow {
            let dirs = follow.take(&mut tree, &shared);
            // Only these folders' own entries: what lies below known folders
            // stays, so it works for folders of any size and while the scan
            // still runs.
            if !dirs.is_empty()
                && let Some(scanner) = scan::relist(&mut tree, &dirs)
            {
                self.rescans.push(scanner);
            }
        }
        let (scanners, troubles) = self.network.apply(&mut tree);
        let logged_in = self.network.take_logged_in();
        self.rescans.extend(scanners);
        let mut finished = false;
        if let Some(scanner) = &mut self.main_scan
            && scanner.drain_into(&mut tree, APPLY_BUDGET)
        {
            self.scan_time = Some(scanner.elapsed());
            self.main_scan = None;
            finished = true;
        }
        self.rescans.retain_mut(|scanner| !scanner.drain_into(&mut tree, APPLY_BUDGET));
        // Let go before anyone hears of it: they may read the tree.
        drop(tree);
        for trouble in troubles {
            cx.emit(trouble);
        }
        for place in logged_in {
            cx.emit(LoggedIn(place));
        }
        if finished {
            // The file lists there are, for the suggestions: found on a
            // thread (it goes through the whole tree), the windows drawn
            // again then.
            let learning = cx.background_executor().spawn(async move { crate::marks::learn_from_tree(&shared.read().view(ALL)) });
            self.learning = Some(cx.spawn(async move |_, cx| {
                learning.await;
                cx.update(|cx| cx.refresh_windows());
            }));
        }
    }

    /// Takes in what came, now (else every [`TICK`]).
    #[cfg(test)]
    pub fn drain_now(&mut self, cx: &mut Context<Self>) {
        self.drain(cx);
    }

    /// Scans running (also of single folders; the drives asked before).
    pub fn busy(&self) -> bool {
        self.main_scan.is_some() || self.asking.is_some() || !self.rescans.is_empty() || self.network.busy()
    }

    /// How long the scan of all drives has been running, while it does.
    pub fn scanning(&self) -> Option<Duration> {
        self.main_scan.as_ref().map(Scanner::elapsed)
    }

    /// How long the last scan of all drives took, and whether it was
    /// cancelled.
    pub fn scanned(&self) -> Option<(Duration, bool)> {
        self.scan_time.map(|time| (time, self.scan_cancelled))
    }

    pub fn scanned_drives(&self) -> usize {
        self.scanned_drives
    }

    pub fn drives(&self) -> &[DriveInfo] {
        &self.drives
    }
}

/// What the drives told: all of them, those scanned (and what the scan
/// leaves out), those read when opened (network drives, the network), and
/// of those scanned which are watched whole and which compared.
struct Drives {
    all: Vec<DriveInfo>,
    roots: Vec<scan::ScanRoot>,
    excluded: Vec<PathBuf>,
    on_demand: Vec<scan::OnDemandRoot>,
    whole: Vec<PathBuf>,
    checked: Vec<PathBuf>,
}

impl Drives {
    /// Asks the system, each drive once.
    fn ask() -> Self {
        let all = browse::drives();
        let (roots, excluded) = browse::scan_roots_of(&all);
        let on_demand = browse::on_demand_roots(&all);
        let (whole, checked) = roots.iter().map(|root| root.path.clone()).partition(|root| browse::watch_whole(root));
        Self { all, roots, excluded, on_demand, whole, checked }
    }
}

#[cfg(test)]
mod tests {
    use super::{Drives, Index};
    use platzwart_core::scan::ScanRoot;

    /// What the drives are is asked on a thread: the scan of all drives
    /// starts once they answered, the tree there was stays meanwhile.
    #[gpui_kit::test]
    fn the_drives_are_asked_on_a_thread(cx: &mut gpui_kit::TestAppContext) {
        let root = std::env::temp_dir().join(format!("platzwart-drives-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a")).unwrap();
        let index = cx.update(Index::shared);
        let before = index.read_with(cx, |index, _| index.tree.key());
        let ask = {
            let root = root.clone();
            move || Drives {
                all: Vec::new(),
                roots: vec![ScanRoot { path: root, label: "Test".into() }],
                excluded: Vec::new(),
                on_demand: Vec::new(),
                whole: Vec::new(),
                checked: Vec::new(),
            }
        };
        index.update(cx, |index, cx| index.start_scan_with(ask, cx));
        assert_eq!(index.read_with(cx, |index, _| index.tree.key()), before, "not yet: asked on a thread");
        assert!(index.read_with(cx, |index, _| index.busy()), "busy meanwhile");
        cx.run_until_parked();
        assert_ne!(index.read_with(cx, |index, _| index.tree.key()), before, "then a new tree");
        assert_eq!(index.read_with(cx, |index, _| index.scanned_drives()), 1);
        index.update(cx, |index, _| index.cancel_scan());
        let _ = std::fs::remove_dir_all(&root);
    }
}
