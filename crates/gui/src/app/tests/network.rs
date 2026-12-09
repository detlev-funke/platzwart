//! The network in the window: a place that wants a login asks for one –
//! again if it is not taken – and the window goes on there once it is.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::VisualTestContext;
use gpui_kit::component::WindowExt as _;
use platzwart_core::network::{NETWORK, UncPath};
use platzwart_core::scan::{Entry, Listing};
use platzwart_core::{FsTree, NodeKind};

use super::app_in_window;
use crate::index::Index;
use crate::index::network::{Ask, Asker, Failure, Found, Lister, Network};

/// NAS: its share Privat (not listed) only for jan, password "geheim";
/// in it Steuer\2025.
fn fake(asked: Rc<RefCell<Vec<Ask>>>) -> Network {
    let ask: Asker = Box::new(move |question, tx| {
        asked.borrow_mut().push(question.clone());
        let found = match question {
            Ask::Computers => Found::Computers(Vec::new()),
            Ask::Shares(server) => Found::Shares(server, Ok(Vec::new())),
            Ask::Share(server, share) => Found::Share(server, share, Err(Failure::login("Zugriff verweigert"))),
            Ask::Mount(server, share) => Found::Mounted(server, share, Err("nicht hier".into())),
            Ask::LogIn(server, share, login) if login.user == "jan" && login.password == "geheim" => Found::LoggedIn(server, share, Ok(None)),
            Ask::LogIn(server, share, _) => Found::LoggedIn(server, share, Err(Failure::login("Anmeldung fehlgeschlagen"))),
        };
        tx.send(found).unwrap();
    });
    let list: Lister = Box::new(|tree, node| {
        let token = tree.list_on_demand(node)?;
        let dir = |name: &str| Entry { name: name.into(), kind: NodeKind::Dir, size: 0, allocated: 0, compressed: false, modified: 0, created: 0, subdir: None };
        let entries = match tree.name(node).to_lowercase().as_str() {
            "privat" => vec![dir("Steuer")],
            "steuer" => vec![dir("2025")],
            _ => Vec::new(),
        };
        tree.apply(Listing { token, entries, errors: 0, relist: false });
        None
    });
    Network::with(ask, list)
}

fn tick(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
    }
}

fn dialog_open(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| window.has_active_dialog(cx))
}

#[gpui_kit::test]
fn a_share_that_wants_a_login_asks_for_one(cx: &mut gpui_kit::TestAppContext) {
    cx.update(gpui_kit::init);
    let tree = FsTree::with_on_demand([], [(Path::new(NETWORK), "Network", true)]);
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    let asked = Rc::new(RefCell::new(Vec::new()));
    let network = fake(asked.clone());
    cx.update(|_, cx| Index::shared(cx).update(cx, |index, _| index.use_network(network)));
    let wanted = PathBuf::from(r"\\NAS\Privat\Steuer\2025");
    app.update(cx, |app, cx| app.go_to_network(UncPath::parse(&wanted.to_string_lossy()).unwrap(), cx));
    tick(cx);
    assert!(dialog_open(cx), "a login is asked for");

    // A wrong password: asked again.
    cx.simulate_input("jan");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    cx.simulate_input("falsch");
    cx.simulate_keystrokes("enter");
    tick(cx);
    assert!(dialog_open(cx), "asked again");
    assert_eq!(asked.borrow().iter().filter(|a| matches!(a, Ask::LogIn(..))).count(), 1);

    // The user name is offered, the password typed: there.
    cx.simulate_input("geheim");
    cx.simulate_keystrokes("enter");
    tick(cx);
    assert!(!dialog_open(cx));
    let logins: Vec<_> = asked.borrow().iter().filter_map(|a| if let Ask::LogIn(s, sh, l) = a { Some((s.clone(), sh.clone(), l.user.clone())) } else { None }).collect();
    assert_eq!(logins[1], ("NAS".into(), Some("Privat".into()), "jan".into()));
    app.update(cx, |app, _| {
        assert_eq!(app.current_folder_path(), Some(wanted.clone()), "gone on to the folder wanted");
        assert_eq!(app.message, None, "no more logging in");
    });
}
