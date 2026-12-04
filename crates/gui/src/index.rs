//! The index of all drives: one per process, shared by all its windows.
//! It holds the tree and the scans filling it; each window sees the tree
//! through a lens of its own (what its exclusions leave out).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::*;
use platzwart_core::browse::{self, DriveInfo};
use platzwart_core::{ALL, FsTree, LensId, NodeId, Scanner, scan};

use crate::model::SharedTree;

/// How often scan results are put into the tree.
const TICK: Duration = Duration::from_millis(150);
/// How long one tick may spend on that (the scanners run ahead in the
/// background; the rest comes next tick).
const APPLY_BUDGET: Duration = Duration::from_millis(30);

pub struct Index {
    tree: Rc<RefCell<FsTree>>,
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
    _ticker: Task<()>,
}

/// A new tree (all drives read anew): the windows start over on it.
pub struct NewTree;

impl EventEmitter<NewTree> for Index {}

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
                if this.update(cx, |this, _| this.drain()).is_err() {
                    break;
                }
            }
        });
        let mut index = Self {
            tree: Rc::new(RefCell::new(FsTree::new([]))),
            main_scan: None,
            rescans: Vec::new(),
            drives: Vec::new(),
            scanned_drives: 0,
            scan_time: None,
            scan_cancelled: false,
            last_lens: ALL,
            _ticker: ticker,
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
        self.tree.borrow_mut().drop_lens(lens);
    }

    /// The tree as the window with `lens` sees it.
    pub fn tree(&self, lens: LensId) -> SharedTree {
        SharedTree::of(self.tree.clone(), lens)
    }

    /// Whether `tree` is this index's current tree (not one replaced since).
    fn holds(&self, tree: &SharedTree) -> bool {
        tree.key().0 == Rc::as_ptr(&self.tree) as usize
    }

    /// Reads all drives anew, into a new tree.
    pub fn start_scan(&mut self, cx: &mut Context<Self>) {
        if let Some(scanner) = self.main_scan.take() {
            scanner.cancel();
        }
        self.drives = browse::drives();
        let (roots, excluded) = browse::scan_roots();
        self.scanned_drives = roots.len();
        let (tree, scanner) = scan::start(roots, excluded);
        self.replace(tree, cx);
        self.main_scan = Some(scanner);
    }

    /// Takes `tree` instead of the one there was; the windows follow.
    pub fn replace(&mut self, tree: FsTree, cx: &mut Context<Self>) {
        self.tree = Rc::new(RefCell::new(tree));
        self.rescans.clear();
        self.scan_time = None;
        self.scan_cancelled = false;
        // Lists edited elsewhere meanwhile are read again.
        crate::marks::forget();
        cx.emit(NewTree);
        cx.notify();
    }

    pub fn cancel_scan(&mut self) {
        if let Some(scanner) = self.main_scan.take() {
            scanner.cancel();
            self.scan_time = Some(scanner.elapsed());
            self.scan_cancelled = true;
        }
    }

    /// Reads these folders of `tree` again – if it still is the tree.
    pub fn rescan(&mut self, tree: &SharedTree, dirs: &[NodeId]) {
        if self.holds(tree)
            && let Some(scanner) = scan::rescan(&mut self.tree.borrow_mut(), dirs)
        {
            self.rescans.push(scanner);
        }
    }

    /// Lists `dirs` again, their own entries only: something changed there
    /// outside the app (see `scan::relist`).
    pub fn relist(&mut self, tree: &SharedTree, dirs: &[NodeId]) {
        if self.holds(tree)
            && let Some(scanner) = scan::relist(&mut self.tree.borrow_mut(), dirs)
        {
            self.rescans.push(scanner);
        }
    }

    /// Puts what the scans found meanwhile into the tree.
    fn drain(&mut self) {
        let tree = self.tree.clone();
        if let Some(scanner) = &mut self.main_scan
            && scanner.drain_into(&mut tree.borrow_mut(), APPLY_BUDGET)
        {
            self.scan_time = Some(scanner.elapsed());
            self.main_scan = None;
            // The file lists there are, for the suggestions.
            crate::marks::learn_from_tree(&tree.borrow().view(ALL));
        }
        self.rescans.retain_mut(|scanner| !scanner.drain_into(&mut tree.borrow_mut(), APPLY_BUDGET));
    }

    /// Scans running (also of single folders).
    pub fn busy(&self) -> bool {
        self.main_scan.is_some() || !self.rescans.is_empty()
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
