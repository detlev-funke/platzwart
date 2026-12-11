//! Deleting: what goes – only what is shown – and the question before it.
//!
//! An entry with nothing hidden in it goes whole. Of a folder that holds
//! something hidden – left out by the exclusions, or while searching not
//! among the matches – only what is shown goes: the folder stays, with what
//! is hidden in it. The question says so.
//!
//! Del moves to the Recycle Bin (Ctrl+Z brings it back) – the question
//! offers "Delete for good" too, on the left –, Shift+Del deletes for good.
//! The main action is marked at first; ← and → mark another button, Enter
//! (or Shift+Enter, Shift still held from Shift+Del) does the marked one,
//! Esc leaves everything as it is.

use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::{ActiveTheme as _, WindowExt as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::{NodeId, TreeView, format};

use crate::dialog_choices::{Choice, Choices, Kind, WithChoices as _};

/// Names listed at most; the rest is counted.
const NAMES_SHOWN: usize = 5;

/// What deleting takes, as the entries are shown now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    /// What goes, each whole: the entries selected, or of a folder holding
    /// something hidden the entries shown in it.
    pub entries: Vec<NodeId>,
    /// Files and bytes that go.
    pub files: u64,
    pub bytes: u64,
    /// Files and bytes that are hidden and stay.
    pub kept_files: u64,
    pub kept_bytes: u64,
    /// Every folder concerned is read completely (else the numbers are not
    /// shown).
    pub complete: bool,
}

/// Works out the plan.
struct Walk<'a> {
    tree: &'a TreeView<'a>,
    /// While searching: the matches (a matching folder counts whole).
    hits: Option<&'a HashSet<NodeId>>,
    /// Exclusions or a search are active: a folder not read completely may
    /// hold something hidden, so it never goes whole.
    filtering: bool,
    plan: Plan,
}

impl Walk<'_> {
    /// Hidden (`node` and everything in it): stays.
    fn keep(&mut self, node: NodeId) {
        let mut stack = vec![node];
        while let Some(id) = stack.pop() {
            let entry = self.tree.node(id);
            if entry.is_dir() {
                self.plan.complete &= entry.is_complete();
                stack.extend(entry.children().filter(|&c| !self.tree.node(c).removed));
            } else {
                self.plan.kept_files += 1;
                self.plan.kept_bytes += entry.size;
            }
        }
    }

    /// Takes what is shown of `node`; whether all of it goes (then it is
    /// one entry of the plan instead of its contents).
    fn take(&mut self, node: NodeId, in_match: bool) -> bool {
        let entry = self.tree.node(node);
        if entry.hidden {
            self.keep(node);
            return false;
        }
        let in_match = in_match || self.hits.is_none_or(|hits| hits.contains(&node));
        if !entry.is_dir() {
            if in_match {
                self.plan.entries.push(node);
                self.plan.files += 1;
                self.plan.bytes += entry.size;
            } else {
                self.plan.kept_files += 1;
                self.plan.kept_bytes += entry.size;
            }
            return in_match;
        }
        let complete = entry.is_complete();
        self.plan.complete &= complete;
        let start = self.plan.entries.len();
        let (mut all, mut any) = (true, false);
        for child in entry.children() {
            if self.tree.node(child).removed {
                continue;
            }
            any = true;
            // Every child is looked at (no short cut): what stays is counted.
            all &= self.take(child, in_match);
        }
        // A folder that is no match goes only with contents that all go; a
        // folder not read completely only where nothing can be hidden.
        let whole = all && (in_match || any) && (complete || !self.filtering);
        if whole {
            self.plan.entries.truncate(start);
            self.plan.entries.push(node);
        }
        whole
    }
}

/// What deleting `targets` takes as they are shown now: `hits` while
/// searching; `filtering` when exclusions or a search are active.
pub fn plan(tree: &TreeView, targets: &[NodeId], hits: Option<&HashSet<NodeId>>, filtering: bool) -> Plan {
    let mut walk = Walk { tree, hits, filtering, plan: Plan { complete: true, ..Plan::default() } };
    for &target in targets {
        if !tree.node(target).removed {
            walk.take(target, false);
        }
    }
    walk.plan
}

/// What the question tells.
#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub title: String,
    /// The entries and how much they are.
    pub lines: Vec<String>,
    /// What is hidden and stays.
    pub kept: Option<String>,
    /// How to get them back – or that there is no way back.
    pub note: Option<String>,
    /// For good (past the Recycle Bin).
    pub erase: bool,
}

/// The question before `targets` go as `plan` says – to the Recycle Bin,
/// or for good (`erase`).
pub fn question(tree: &TreeView, targets: &[NodeId], plan: &Plan, erase: bool) -> Question {
    let mut lines = Vec::new();
    let size = format::bytes(plan.bytes);
    let title = match targets {
        [one] => {
            let name = tree.name(*one).to_string();
            let whole = plan.entries == [*one];
            if !tree.node(*one).is_dir() {
                lines.push(size);
                match erase {
                    true => tr!("Delete “{name}” for good?", name = name).to_string(),
                    false if cfg!(windows) => tr!("Move “{name}” to the Recycle Bin?", name = name).to_string(),
                    false => tr!("Move “{name}” to the Trash?", name = name).to_string(),
                }
            } else {
                if plan.complete {
                    lines.push(trn!(plan.files, "{n} file · {size}", "{n} files · {size}", size = size));
                }
                match (whole, erase) {
                    (true, false) if cfg!(windows) => {
                        tr!("Move the folder “{name}” and everything in it to the Recycle Bin?", name = name).to_string()
                    }
                    (true, false) => tr!("Move the folder “{name}” and everything in it to the Trash?", name = name).to_string(),
                    (true, true) => tr!("Delete the folder “{name}” and everything in it for good?", name = name).to_string(),
                    (false, false) if cfg!(windows) => tr!("Move what is shown of “{name}” to the Recycle Bin?", name = name).to_string(),
                    (false, false) => tr!("Move what is shown of “{name}” to the Trash?", name = name).to_string(),
                    (false, true) => tr!("Delete what is shown of “{name}” for good?", name = name).to_string(),
                }
            }
        }
        many => {
            for &node in many.iter().take(NAMES_SHOWN) {
                let slash = if tree.node(node).is_dir() { "/" } else { "" };
                lines.push(format!("{}{slash}", tree.name(node)));
            }
            if many.len() > NAMES_SHOWN {
                let rest = many.len() - NAMES_SHOWN;
                lines.push(trn!(rest, "… and {n} more", "… and {n} more"));
            }
            if plan.complete {
                lines.push(tr!("Together {size}", size = size).to_string());
            }
            match erase {
                true => trn!(many.len(), "Delete {n} item for good?", "Delete {n} items for good?"),
                false if cfg!(windows) => trn!(many.len(), "Move {n} item to the Recycle Bin?", "Move {n} items to the Recycle Bin?"),
                false => trn!(many.len(), "Move {n} item to the Trash?", "Move {n} items to the Trash?"),
            }
        }
    };
    let kept = (plan.kept_files > 0).then(|| {
        trn!(
            plan.kept_files,
            "Only what is shown goes: {n} hidden file ({size}) stays, with the folders it is in.",
            "Only what is shown goes: {n} hidden files ({size}) stay, with the folders they are in.",
            size = format::bytes(plan.kept_bytes)
        )
    });
    let note = if erase {
        Some(past_the_bin().to_string())
    } else {
        // Undo takes them back out of the Recycle Bin.
        Some(tr!("Ctrl+Z brings it back.").to_string())
    };
    Question { title, lines, kept, note, erase }
}

/// The paths of `entries` now – the tree may be a new one when the answer
/// comes, its ids then mean other entries.
pub fn paths(tree: &TreeView, entries: &[NodeId]) -> Vec<PathBuf> {
    entries.iter().map(|&node| tree.path(node)).collect()
}

/// What "Delete for good" means: the bin as the system calls it – the
/// Recycle Bin on Windows, the Trash elsewhere.
fn past_the_bin() -> &'static str {
    if cfg!(windows) { tr!("Past the Recycle Bin – this cannot be undone.") } else { tr!("Past the Trash – this cannot be undone.") }
}

/// Asks `question`; on yes `go` runs – told whether for good. Asked about
/// the Recycle Bin, "Delete for good" (set apart on the left) goes past it
/// straight away. The main action is active at first (see `dialog_choices`).
pub fn ask(question: Question, window: &mut Window, cx: &mut App, go: impl Fn(bool, &mut Window, &mut App) + 'static) -> Rc<Choices> {
    let go = Rc::new(go);
    let action = |erase: bool| {
        let go = go.clone();
        move |window: &mut Window, cx: &mut App| go(erase, window, cx)
    };
    let for_good = Choice::new(tr!("Delete for good"), Kind::Danger, action(true));
    let cancel = Choice::cancel(tr!("Cancel"));
    let choices = if question.erase {
        Choices::new(vec![cancel, for_good], 1, cx)
    } else {
        let for_good = for_good.tooltip(past_the_bin()).apart();
        let to_bin = if cfg!(windows) { tr!("Move to Recycle Bin") } else { tr!("Move to Trash") };
        Choices::new(vec![for_good, cancel, Choice::new(to_bin, Kind::Danger, action(false))], 2, cx)
    };
    let buttons = choices.clone();
    window.open_alert_dialog(cx, move |alert, window, cx| {
        let (muted, warning) = (cx.theme().muted_foreground, cx.theme().warning);
        // "Delete for good" marked: "Ctrl+Z brings it back" no longer holds.
        let struck = !question.erase && buttons.active(window) == 0;
        let note = |note: String| {
            div()
                .debug_selector(move || if struck { "undo-note-struck" } else { "undo-note" }.into())
                .pt_2()
                .text_xs()
                .text_color(muted)
                .when(struck, |this| this.line_through())
                .child(note)
        };
        let body = v_flex()
            .gap_0p5()
            .text_sm()
            .children(question.lines.iter().map(|line| div().child(line.clone())))
            .when_some(question.kept.clone(), |this, kept| this.child(div().pt_2().text_color(warning).child(kept)))
            .when_some(question.note.clone(), |this, text| this.child(note(text)));
        alert.title(question.title.clone()).description(body).choices(&buttons, window, cx)
    });
    choices.focus_main(window, cx);
    choices
}

#[cfg(test)]
mod tests {
    use super::{Question, ask, plan, question};
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{
        AppContext as _, Bounds, Context, IntoElement, Render, Styled as _, TestAppContext, VisualTestContext, Window, WindowBounds,
        WindowOptions, div, point, px, size,
    };
    use platzwart_core::format::bytes;
    use platzwart_core::search::Exclusions;
    use std::cell::Cell;
    use std::collections::HashSet;
    use std::rc::Rc;

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    /// `text` as this system says it: the Recycle Bin on Windows, the Trash
    /// elsewhere.
    fn bin(text: &str) -> String {
        if cfg!(windows) { text.to_string() } else { text.replace("Recycle Bin", "Trash") }
    }

    /// fotos/a.jpg (1000), fotos/2024/b.jpg (24), fotos/2024/c.log (500),
    /// fotos/cache/x.log (300), 0.txt … 6.txt (1 each).
    fn sample_tree() -> (platzwart_core::FsTree, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("platzwart-delete-plan-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&root);
        for (file, size) in [("fotos/a.jpg", 1000), ("fotos/2024/b.jpg", 24), ("fotos/2024/c.log", 500), ("fotos/cache/x.log", 300)] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![0u8; size]).unwrap();
        }
        for ix in 0..7 {
            std::fs::write(root.join(format!("{ix}.txt")), "x").unwrap();
        }
        let tree = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        (tree, root)
    }

    /// Nothing hidden: what is selected goes whole, and the question says
    /// what is in it.
    #[test]
    fn what_goes_whole() {
        let (tree, root) = sample_tree();
        let at = |path: &str| tree.find_path(&root.join(path)).unwrap();

        let file = [at("fotos/a.jpg")];
        let q = question(&tree.view(1), &file, &plan(&tree.view(1), &file, None, false), false);
        assert_eq!(q.title, bin("Move “a.jpg” to the Recycle Bin?"));
        assert_eq!(q.lines, [bytes(1000)]);
        assert_eq!(q.kept, None);

        let folder = [at("fotos")];
        let whole = plan(&tree.view(1), &folder, None, false);
        assert_eq!(whole.entries, folder, "the folder as one");
        let q = question(&tree.view(1), &folder, &whole, false);
        assert_eq!(q.title, bin("Move the folder “fotos” and everything in it to the Recycle Bin?"));
        assert_eq!(q.lines, [format!("4 files · {}", bytes(1824))]);
        let q = question(&tree.view(1), &folder, &whole, true);
        assert_eq!(q.title, "Delete the folder “fotos” and everything in it for good?");
        assert_eq!(q.note, Some(bin("Past the Recycle Bin – this cannot be undone.")));
        assert!(q.erase);

        let mut many: Vec<_> = (0..7).map(|ix| at(&format!("{ix}.txt"))).collect();
        many.insert(0, at("fotos"));
        let all = question(&tree.view(1), &many, &plan(&tree.view(1), &many, None, false), false);
        assert_eq!(all.title, bin("Move 8 items to the Recycle Bin?"));
        assert_eq!(all.lines[0], "fotos/", "a folder with its slash");
        assert_eq!(all.lines.len(), 7, "five names, the rest counted, the total: {:?}", all.lines);
        assert_eq!(all.lines[5], "… and 3 more");
        assert_eq!(all.lines[6], format!("Together {}", bytes(1831)));
    }

    /// The exclusions hide *.log: of "fotos" only what is shown goes – a.jpg
    /// and b.jpg one by one; "fotos", "2024" and "cache" stay with the logs.
    #[test]
    fn hidden_entries_stay() {
        let (mut tree, root) = sample_tree();
        tree.set_exclusions(1, Some(&Exclusions { extensions: vec!["log".into()], ..Default::default() }));
        let at = |path: &str| tree.find_path(&root.join(path)).unwrap();
        let (folder, year, cache) = ([at("fotos")], [at("fotos/2024")], [at("fotos/cache")]);
        let partial = plan(&tree.view(1), &folder, None, true);
        let mut entries = partial.entries.clone();
        entries.sort();
        let mut expected = vec![at("fotos/a.jpg"), at("fotos/2024/b.jpg")];
        expected.sort();
        assert_eq!(entries, expected, "only the pictures shown");
        assert_eq!((partial.files, partial.bytes, partial.kept_files, partial.kept_bytes), (2, 1024, 2, 800));
        let q = question(&tree.view(1), &folder, &partial, false);
        assert_eq!(q.title, bin("Move what is shown of “fotos” to the Recycle Bin?"));
        assert_eq!(q.lines, [format!("2 files · {}", bytes(1024))]);
        assert_eq!(
            q.kept.as_deref(),
            Some(format!("Only what is shown goes: 2 hidden files ({}) stay, with the folders they are in.", bytes(800)).as_str())
        );
        let q = question(&tree.view(1), &folder, &partial, true);
        assert_eq!(q.title, "Delete what is shown of “fotos” for good?");

        // A folder with nothing hidden in it still goes whole.
        tree.set_exclusions(1, Some(&Exclusions { folders: vec!["cache".into()], ..Default::default() }));
        assert_eq!(plan(&tree.view(1), &year, None, true).entries, year);
        // Only hidden things in it: nothing goes.
        tree.set_exclusions(1, Some(&Exclusions { extensions: vec!["log".into()], ..Default::default() }));
        assert!(plan(&tree.view(1), &cache, None, true).entries.is_empty());
    }

    /// While searching only the matches are shown: of a folder only they
    /// go; a matching folder goes whole.
    #[test]
    fn while_searching_the_matches_go() {
        let (tree, root) = sample_tree();
        let at = |path: &str| tree.find_path(&root.join(path)).unwrap();
        let hits: HashSet<_> = [at("fotos/a.jpg"), at("fotos/2024")].into_iter().collect();
        let folder = [at("fotos")];
        let partial = plan(&tree.view(1), &folder, Some(&hits), true);
        let mut entries = partial.entries.clone();
        entries.sort();
        let mut expected = vec![at("fotos/a.jpg"), at("fotos/2024")];
        expected.sort();
        assert_eq!(entries, expected, "the matches, a matching folder whole");
        assert_eq!((partial.kept_files, partial.kept_bytes), (1, 300), "cache/x.log stays");
    }

    /// Deleting for good: files (also read-only ones) and folders with
    /// everything in them; what fails is told, the rest still goes.
    #[test]
    fn erasing_for_good() {
        let root = std::env::temp_dir().join(format!("platzwart-erase-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("ordner/innen")).unwrap();
        std::fs::write(root.join("ordner/innen/a.txt"), "a").unwrap();
        let locked = root.join("schreibgeschuetzt.txt");
        std::fs::write(&locked, "b").unwrap();
        let mut permissions = std::fs::metadata(&locked).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&locked, permissions).unwrap();
        let missing = root.join("gibt-es-nicht");

        let result = crate::shell::erase_all(&[root.join("ordner"), locked.clone(), missing.clone()], &platzwart_shell::Control::new());
        assert!(!root.join("ordner").exists() && !locked.exists(), "gone, the read-only file too");
        assert!(result.is_err_and(|e| e.contains("gibt-es-nicht")), "what failed is told");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Deleting for good, paused: it counts what goes, then waits and
    /// deletes nothing. Cancelled then, everything stays and that is no
    /// error; resumed instead, everything goes, each entry counted.
    #[test]
    fn erasing_paused_cancelled_resumed() {
        use std::sync::Arc;
        use std::time::Duration;
        let root = std::env::temp_dir().join(format!("platzwart-erase-pause-{}", std::process::id()));
        for resume in [false, true] {
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("ordner/innen")).unwrap();
            for name in ["ordner/a.txt", "ordner/innen/b.txt", "c.txt"] {
                std::fs::write(root.join(name), "x").unwrap();
            }
            let paths = vec![root.join("ordner"), root.join("c.txt")];
            let control = Arc::new(platzwart_shell::Control::new());
            control.pause();
            let worker = std::thread::spawn({
                let (paths, control) = (paths.clone(), control.clone());
                move || crate::shell::erase_all(&paths, &control)
            });
            // Counted first, however long that takes on a busy machine; then
            // it waits.
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            while control.progress().1 < 5 && !worker.is_finished() {
                assert!(std::time::Instant::now() < deadline, "counts what goes");
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(200));
            assert!(!worker.is_finished(), "waits");
            assert_eq!(control.progress(), (0, 5), "five entries to go, none gone");
            assert!(root.join("ordner/innen/b.txt").exists() && root.join("c.txt").exists());
            if resume {
                control.resume();
            } else {
                control.cancel();
            }
            assert!(worker.join().unwrap().is_ok(), "a stop is no error");
            if resume {
                assert!(!root.join("ordner").exists() && !root.join("c.txt").exists(), "all gone");
                assert_eq!(control.progress(), (5, 5));
            } else {
                assert!(root.join("ordner/innen/b.txt").exists() && root.join("c.txt").exists(), "all stays");
            }
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The trash a batch at a time: one, then twice as many each time;
    /// stopped, no batch more – and one that fails does not stop the rest.
    #[test]
    fn trash_in_growing_batches() {
        let paths: Vec<std::path::PathBuf> = (0..20).map(|i| format!("{i}").into()).collect();
        let control = platzwart_shell::Control::new();
        let mut sizes = Vec::new();
        let result = crate::shell::in_batches(&paths, &control, |batch| {
            sizes.push(batch.len());
            if sizes.len() == 2 { Err("zwei".into()) } else { Ok(()) }
        });
        assert_eq!(sizes, [1, 2, 4, 8, 5]);
        assert_eq!(result, Err("zwei".into()), "the first failure is told");
        assert_eq!(control.progress(), (20, 20));

        let control = platzwart_shell::Control::new();
        let mut sizes = Vec::new();
        crate::shell::in_batches(&paths, &control, |batch| {
            sizes.push(batch.len());
            if sizes.len() == 3 {
                control.cancel();
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(sizes, [1, 2, 4], "stopped after the third");
        assert_eq!(control.progress(), (7, 20));
    }

    fn open(cx: &mut TestAppContext) -> gpui_kit::AnyWindowHandle {
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            let bounds = Bounds { origin: point(px(0.), px(0.)), size: size(px(600.), px(400.)) };
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| Blank)).expect("test window").0
        })
    }

    fn sample() -> Question {
        Question { title: "Move “a.txt” to the Recycle Bin?".into(), lines: vec!["1 B".into()], kept: None, note: None, erase: false }
    }

    /// Nothing goes before the answer; Esc leaves it, Enter goes on – once.
    #[gpui_kit::test]
    fn deleting_waits_for_the_answer(cx: &mut TestAppContext) {
        let window = open(cx);
        let cx = &mut VisualTestContext::from_window(window, cx);
        let gone = Rc::new(Cell::new(0));

        let count = gone.clone();
        cx.update(|window, cx| ask(sample(), window, cx, move |_, _, _| count.set(count.get() + 1)));
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)), "the question is asked");
        assert_eq!(gone.get(), 0, "nothing deleted before the answer");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(gone.get(), 0, "Esc: nothing deleted");

        let count = gone.clone();
        cx.update(|window, cx| ask(sample(), window, cx, move |_, _, _| count.set(count.get() + 1)));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(gone.get(), 1, "Enter: deleted");
        cx.executor().advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)), "the question is gone");
    }

    /// Asks `question`, then presses `keys` one after the other: which
    /// button has the focus after each, and what was done in the end
    /// (`Some(true)`: deleted for good) – the dialog closed by then.
    fn answer(cx: &mut VisualTestContext, question: Question, keys: &[&'static str]) -> (Vec<Option<usize>>, Option<bool>) {
        let done: Rc<Cell<Option<bool>>> = Rc::default();
        let log = done.clone();
        let choices = cx.update(|window, cx| ask(question, window, cx, move |erase, _, _| log.set(Some(erase))));
        cx.run_until_parked();
        let mut focused = vec![cx.update(|window, _| choices.focused(window))];
        for key in keys {
            // Down and up, as on a keyboard (a button clicks on the key's way up).
            cx.simulate_keystrokes(key);
            cx.simulate_event(gpui_kit::KeyUpEvent { keystroke: gpui_kit::Keystroke::parse(key).unwrap() });
            cx.run_until_parked();
            focused.push(cx.update(|window, _| choices.focused(window)));
        }
        cx.executor().advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)), "closed after {keys:?}");
        (focused, done.get())
    }

    /// The button that has the focus – and is drawn filled – is what Enter
    /// does: at first the main action; ← and → move on, not past the ends.
    /// Asked about the Recycle Bin, "Delete for good" is the third way, on
    /// the left.
    #[gpui_kit::test]
    fn enter_does_what_is_marked(cx: &mut TestAppContext) {
        let window = open(cx);
        let cx = &mut VisualTestContext::from_window(window, cx);
        // To the Recycle Bin: [for good] … [Cancel] [Recycle Bin].
        let (focused, done) = answer(cx, sample(), &["enter"]);
        assert_eq!((focused[0], done), (Some(2), Some(false)), "Recycle Bin marked and done");
        let (focused, done) = answer(cx, sample(), &["right", "enter"]);
        assert_eq!((focused[1], done), (Some(2), Some(false)), "not past the right end");
        let (focused, done) = answer(cx, sample(), &["left", "enter"]);
        assert_eq!((focused[1], done), (Some(1), None), "Cancel marked: nothing goes");
        let (focused, done) = answer(cx, sample(), &["left", "left", "left", "enter"]);
        assert_eq!(&focused[1..4], [Some(1), Some(0), Some(0)]);
        assert_eq!(done, Some(true), "for good, as marked");
        let (_, done) = answer(cx, sample(), &["left", "left", "space"]);
        assert_eq!(done, Some(true), "Space does the marked one too");
        let (focused, done) = answer(cx, sample(), &["tab", "escape"]);
        assert!(focused[1].is_some_and(|ix| ix != 2), "Tab moves the focus to another button: {focused:?}");
        assert_eq!(done, None, "Esc: nothing goes");

        // For good (Shift+Del): [Cancel] [for good].
        let erase = Question { erase: true, ..sample() };
        let (focused, done) = answer(cx, erase.clone(), &["enter"]);
        assert_eq!((focused[0], done), (Some(1), Some(true)));
        let (focused, done) = answer(cx, erase, &["left", "enter"]);
        assert_eq!((focused[1], done), (Some(0), None));
    }

    /// Shift+Enter does what Enter does – who deletes for good with
    /// Shift+Del often still holds Shift: the marked button, also one marked
    /// with ← or Tab. Alt+Enter is no Enter: the question stays.
    #[gpui_kit::test]
    fn shift_enter_does_what_is_marked(cx: &mut TestAppContext) {
        let window = open(cx);
        let cx = &mut VisualTestContext::from_window(window, cx);
        // For good (Shift+Del): [Cancel] [for good].
        let erase = Question { erase: true, ..sample() };
        let (focused, done) = answer(cx, erase.clone(), &["shift-enter"]);
        assert_eq!((focused[0], done), (Some(1), Some(true)), "deleted for good");
        let (focused, done) = answer(cx, erase.clone(), &["left", "shift-enter"]);
        assert_eq!((focused[1], done), (Some(0), None), "Cancel marked: nothing goes");
        let (focused, done) = answer(cx, erase.clone(), &["tab", "shift-enter"]);
        assert_eq!((focused[1], done), (Some(0), None), "Tab to Cancel: nothing goes");
        let (focused, done) = answer(cx, erase.clone(), &["alt-enter", "escape"]);
        assert_eq!((focused[1], done), (Some(1), None), "Alt+Enter: nothing goes");

        // To the Recycle Bin: [for good] … [Cancel] [Recycle Bin].
        let (focused, done) = answer(cx, sample(), &["shift-enter"]);
        assert_eq!((focused[0], done), (Some(2), Some(false)), "to the Recycle Bin");
        let (focused, done) = answer(cx, sample(), &["left", "shift-enter"]);
        assert_eq!((focused[1], done), (Some(1), None), "Cancel marked: nothing goes");
        let (focused, done) = answer(cx, sample(), &["left", "left", "shift-enter"]);
        assert_eq!((focused[2], done), (Some(0), Some(true)), "for good, as marked");
    }

    /// A click on "Delete for good" in the question about the Recycle Bin
    /// deletes for good – without another question.
    #[gpui_kit::test]
    fn for_good_from_the_recycle_bin_question(cx: &mut TestAppContext) {
        let window = open(cx);
        let cx = &mut VisualTestContext::from_window(window, cx);
        let done: Rc<Cell<Option<bool>>> = Rc::default();
        let log = done.clone();
        let _ = cx.update(|window, cx| ask(sample(), window, cx, move |erase, _, _| log.set(Some(erase))));
        cx.run_until_parked();
        let button = cx.debug_bounds("dialog-choice-0").expect("“Delete for good” drawn");
        cx.simulate_click(button.center(), gpui_kit::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(done.get(), Some(true));
        cx.executor().advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)), "no second question");
    }

    /// "Ctrl+Z brings it back" is struck through while "Delete for good"
    /// is marked – and only then.
    #[gpui_kit::test]
    fn the_undo_note_is_struck_for_good(cx: &mut TestAppContext) {
        let window = open(cx);
        let cx = &mut VisualTestContext::from_window(window, cx);
        let question = Question { note: Some("Ctrl+Z brings it back.".into()), ..sample() };
        let _ = cx.update(|window, cx| ask(question, window, cx, |_, _, _| {}));
        cx.run_until_parked();
        let mut struck = Vec::new();
        for key in ["left", "left", "right"] {
            struck.push((cx.debug_bounds("undo-note").is_some(), cx.debug_bounds("undo-note-struck").is_some()));
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
        }
        struck.push((cx.debug_bounds("undo-note").is_some(), cx.debug_bounds("undo-note-struck").is_some()));
        // Recycle Bin, Cancel, for good, Cancel again.
        assert_eq!(struck, [(true, false), (true, false), (false, true), (true, false)]);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
}
