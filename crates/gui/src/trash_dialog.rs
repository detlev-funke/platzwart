//! The question before deleting: what goes to the Recycle Bin, how much it
//! is – Enter or the red button goes on, Esc or "Cancel" leaves everything
//! as it is.

use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::{FsTree, NodeId, format};

/// Names listed at most; the rest is counted.
const NAMES_SHOWN: usize = 5;

/// What the question tells.
#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub title: String,
    /// The entries and how much they are.
    pub lines: Vec<String>,
    /// How to get them back (where that works).
    pub note: Option<String>,
}

/// What is inside `node` (also what the exclusions hide – it goes too):
/// files, bytes, and whether every folder below is read completely.
fn contents(tree: &FsTree, node: NodeId) -> (u64, u64, bool) {
    let (mut files, mut bytes, mut complete) = (0, 0, true);
    let mut stack = vec![node];
    while let Some(id) = stack.pop() {
        let entry = tree.node(id);
        if entry.is_dir() {
            complete &= entry.is_complete();
            stack.extend(entry.children().filter(|&c| !tree.node(c).removed));
        } else {
            files += 1;
            bytes += entry.size;
        }
    }
    (files, bytes, complete)
}

/// The question before `targets` go to the Recycle Bin.
pub fn question(tree: &FsTree, targets: &[NodeId]) -> Question {
    let mut lines = Vec::new();
    let title = match targets {
        [one] => {
            let name = tree.name(*one).to_string();
            let (files, bytes, complete) = contents(tree, *one);
            if tree.node(*one).is_dir() {
                if complete {
                    lines.push(trn!(files, "{n} file · {size}", "{n} files · {size}", size = format::bytes(bytes)));
                }
                tr!("Move the folder “{name}” and everything in it to the Recycle Bin?", name = name).to_string()
            } else {
                lines.push(format::bytes(bytes));
                tr!("Move “{name}” to the Recycle Bin?", name = name).to_string()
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
            let (mut bytes, mut complete) = (0, true);
            for &node in many {
                let (_, size, done) = contents(tree, node);
                bytes += size;
                complete &= done;
            }
            if complete {
                lines.push(tr!("Together {size}", size = format::bytes(bytes)).to_string());
            }
            trn!(many.len(), "Move {n} item to the Recycle Bin?", "Move {n} items to the Recycle Bin?")
        }
    };
    // Undo takes them back out of the Recycle Bin (not on macOS).
    let note = cfg!(not(target_os = "macos")).then(|| tr!("Ctrl+Z brings it back.").to_string());
    Question { title, lines, note }
}

/// The paths of `targets` now – the tree may be a new one when the answer
/// comes, its ids then mean other entries.
pub fn paths(tree: &FsTree, targets: &[NodeId]) -> Vec<PathBuf> {
    targets.iter().map(|&node| tree.path(node)).collect()
}

/// Asks `question`; on yes `go` runs.
pub fn ask(question: Question, window: &mut Window, cx: &mut App, go: impl Fn(&mut Window, &mut App) + 'static) {
    let go = Rc::new(go);
    window.open_alert_dialog(cx, move |alert, _, cx| {
        let go = go.clone();
        let muted = cx.theme().muted_foreground;
        let body = v_flex()
            .gap_0p5()
            .text_sm()
            .children(question.lines.iter().map(|line| div().child(line.clone())))
            .when_some(question.note.clone(), |this, note| this.child(div().pt_2().text_xs().text_color(muted).child(note)));
        alert
            .title(question.title.clone())
            .description(body)
            .confirm()
            .ok_text(tr!("Move to Recycle Bin"))
            .ok_variant(ButtonVariant::Danger)
            .cancel_text(tr!("Cancel"))
            .on_ok(move |_, window, cx| {
                go(window, cx);
                true
            })
    });
}

#[cfg(test)]
mod tests {
    use super::{Question, ask, question};
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{
        AppContext as _, Bounds, Context, IntoElement, Render, Styled as _, TestAppContext, VisualTestContext, Window, WindowBounds,
        WindowOptions, div, point, px, size,
    };
    use std::cell::Cell;
    use std::rc::Rc;

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    /// What the question says: one file, one folder with what is in it
    /// (also what the exclusions hide), many entries listed and counted.
    #[test]
    fn what_the_question_says() {
        let root = std::env::temp_dir().join(format!("platzwart-trash-question-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("fotos/2024")).unwrap();
        std::fs::write(root.join("fotos/a.jpg"), [0u8; 1000]).unwrap();
        std::fs::write(root.join("fotos/2024/b.jpg"), [0u8; 24]).unwrap();
        for ix in 0..7 {
            std::fs::write(root.join(format!("{ix}.txt")), "x").unwrap();
        }
        let tree = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let at = |path: &str| tree.find_path(&root.join(path)).unwrap();

        let file = question(&tree, &[at("fotos/a.jpg")]);
        assert_eq!(file.title, "Move “a.jpg” to the Recycle Bin?");
        assert_eq!(file.lines, [platzwart_core::format::bytes(1000)]);

        let folder = question(&tree, &[at("fotos")]);
        assert_eq!(folder.title, "Move the folder “fotos” and everything in it to the Recycle Bin?");
        assert_eq!(folder.lines, [format!("2 files · {}", platzwart_core::format::bytes(1024))]);

        let mut many: Vec<_> = (0..7).map(|ix| at(&format!("{ix}.txt"))).collect();
        many.insert(0, at("fotos"));
        let all = question(&tree, &many);
        assert_eq!(all.title, "Move 8 items to the Recycle Bin?");
        assert_eq!(all.lines[0], "fotos/", "a folder with its slash");
        assert_eq!(all.lines.len(), 7, "five names, the rest counted, the total: {:?}", all.lines);
        assert_eq!(all.lines[5], "… and 3 more");
        assert_eq!(all.lines[6], format!("Together {}", platzwart_core::format::bytes(1031)));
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
        Question { title: "Move “a.txt” to the Recycle Bin?".into(), lines: vec!["1 B".into()], note: None }
    }

    /// Nothing goes before the answer; Esc leaves it, Enter goes on – once.
    #[gpui_kit::test]
    fn deleting_waits_for_the_answer(cx: &mut TestAppContext) {
        let window = open(cx);
        let cx = &mut VisualTestContext::from_window(window, cx);
        let gone = Rc::new(Cell::new(0));

        let count = gone.clone();
        cx.update(|window, cx| ask(sample(), window, cx, move |_, _| count.set(count.get() + 1)));
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)), "the question is asked");
        assert_eq!(gone.get(), 0, "nothing deleted before the answer");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(gone.get(), 0, "Esc: nothing deleted");

        let count = gone.clone();
        cx.update(|window, cx| ask(sample(), window, cx, move |_, _| count.set(count.get() + 1)));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(gone.get(), 1, "Enter: deleted");
        cx.executor().advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)), "the question is gone");
    }
}
