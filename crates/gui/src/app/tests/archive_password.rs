//! Extracting archives locked with a password (see `crate::archive_lock`):
//! the dialog asks before anything is written, a wrong password asks
//! again, cancelling leaves the archive be, and a password entered opens
//! the other archives locked with it. The whole app in a window never
//! shown, on folders of their own under %TEMP%.
//!
//! The passwords entered stay for the whole test run (they are the
//! session's): each test locks with passwords of its own, so none opens
//! another test's archives.

use std::fs;

use super::drop_menu::{app_on_made, drawn, zip_of};
use super::own_change::{tick, until};
use gpui_kit::component::WindowExt as _;
use gpui_kit::{Modifiers, TestAppContext, VisualTestContext};
use platzwart_archive::testing::{Locked, locked};

const FILES: &[(&str, &[u8])] = &[("brief.txt", b"Lieber Hans"), ("bilder/foto.bin", &[7u8; 3000])];

fn dialog_open(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| window.has_active_dialog(cx))
}

/// Types `password` into the dialog's field and presses Enter.
fn enter(cx: &mut VisualTestContext, password: &str) {
    cx.simulate_input(password);
    cx.simulate_keystrokes("enter");
    drawn(cx);
}

/// The dialog asks before anything is written – not even the folder of
/// its own is made. A wrong password: the dialog stays, says so, the field
/// empty for another try; the right one extracts.
#[gpui_kit::test]
fn a_wrong_password_asks_again(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on_made(cx, "password-wrong", |root| {
        locked(&root.join("akten.zip"), FILES, Locked::ZipAes, "Akten-geheim-1");
    });
    let cx = &mut cx;
    let folder = root.join("akten");
    app.update_in(cx, |app, window, cx| app.extract_into(vec![root.join("akten.zip")], None, true, window, cx));
    drawn(cx);
    assert!(dialog_open(cx), "asked");
    assert!(cx.debug_bounds("password-wrong").is_none(), "nothing typed yet");
    assert!(!folder.exists(), "nothing made while it asks");

    enter(cx, "falsch");
    assert!(dialog_open(cx), "asked again");
    assert!(cx.debug_bounds("password-wrong").is_some(), "it says so");
    assert!(!folder.exists());

    enter(cx, "Akten-geheim-1");
    assert!(!dialog_open(cx));
    until(&app, cx, &[], "extracted", |_| folder.join("bilder/foto.bin").is_file());
    assert_eq!(fs::read(folder.join("brief.txt")).unwrap(), b"Lieber Hans");
    let _ = fs::remove_dir_all(&root);
}

/// "Cancel" or Esc: that archive is not extracted, nothing is made; the
/// other archives are.
#[gpui_kit::test]
fn cancelling_leaves_the_archive_be(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on_made(cx, "password-cancel", |root| {
        locked(&root.join("tresor.7z"), FILES, Locked::SevenZ { names: true }, "Tresor-geheim-2");
        zip_of(&root.join("offen.zip"), &[("a.txt", "offen")]);
    });
    let cx = &mut cx;
    for how in ["button", "escape"] {
        app.update_in(cx, |app, window, cx| app.extract_into(vec![root.join("tresor.7z"), root.join("offen.zip")], None, true, window, cx));
        drawn(cx);
        assert!(dialog_open(cx), "{how}: asked");
        match how {
            "button" => {
                let cancel = cx.debug_bounds("dialog-choice-0").expect("Cancel drawn");
                cx.simulate_click(cancel.center(), Modifiers::none());
            }
            _ => cx.simulate_keystrokes("escape"),
        }
        drawn(cx);
        assert!(!dialog_open(cx), "{how}: closed");
        until(&app, cx, &[], "the open one extracted", |_| root.join("offen/a.txt").is_file());
        for _ in 0..5 {
            tick(cx);
        }
        assert!(!root.join("tresor").exists(), "{how}: nothing made of the locked one");
        assert!(app.read_with(cx, |app, _| app.jobs.is_empty()), "{how}: no job left");
        fs::remove_dir_all(root.join("offen")).unwrap();
    }
    let _ = fs::remove_dir_all(&root);
}

/// Several archives locked with the same password ask once; extracted
/// again later, not at all.
#[gpui_kit::test]
fn one_password_opens_the_others(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on_made(cx, "password-shared", |root| {
        locked(&root.join("eins.zip"), FILES, Locked::ZipCrypto, "Gemeinsam-geheim-3");
        locked(&root.join("zwei.7z"), FILES, Locked::SevenZ { names: false }, "Gemeinsam-geheim-3");
        locked(&root.join("drei.7z"), FILES, Locked::SevenZ { names: true }, "Gemeinsam-geheim-3");
    });
    let cx = &mut cx;
    let archives = vec![root.join("eins.zip"), root.join("zwei.7z"), root.join("drei.7z")];
    app.update_in(cx, |app, window, cx| app.extract_into(archives.clone(), None, true, window, cx));
    drawn(cx);
    assert!(dialog_open(cx), "asked for the first");
    enter(cx, "Gemeinsam-geheim-3");
    assert!(!dialog_open(cx), "not for the others");
    for name in ["eins", "zwei", "drei"] {
        until(&app, cx, &[], name, |_| root.join(name).join("bilder/foto.bin").is_file());
        assert_eq!(fs::read(root.join(name).join("brief.txt")).unwrap(), b"Lieber Hans", "{name}");
    }

    app.update_in(cx, |app, window, cx| app.extract_into(archives, None, true, window, cx));
    drawn(cx);
    assert!(!dialog_open(cx), "known in this session");
    until(&app, cx, &[], "again", |_| root.join("drei (2)/brief.txt").is_file());
    let _ = fs::remove_dir_all(&root);
}

/// Compressed with a password of the archive's own: the job locks it with
/// that password (7z, the names too), and this session remembers it.
#[gpui_kit::test]
fn packing_locks_with_the_password_given(cx: &mut TestAppContext) {
    use crate::archive_dialog::Sealing;
    use platzwart_archive::{ArchiveSpec, Format, Lock, Locking, Method, Password};
    let (app, mut cx, root) = app_on_made(cx, "password-pack", |root| {
        fs::create_dir_all(root.join("akte")).unwrap();
        fs::write(root.join("akte").join("brief.txt"), "Lieber Hans").unwrap();
    });
    let cx = &mut cx;
    let output = root.join("akte.7z");
    let spec = ArchiveSpec {
        output: output.clone(),
        format: Format::SevenZ,
        level: Format::SevenZ.default_level(),
        base: root.clone(),
        entries: vec![root.join("akte")],
    };
    let password = Password::new("Packen-geheim-7");
    let locking = Locking { password: password.clone(), method: Method::Aes(256), names: true };
    app.update(cx, |app, cx| app.start_archive(spec, Default::default(), Some(Sealing::Own(locking)), cx));
    until(&app, cx, &[], "packed", |cx| app.read_with(cx, |app, _| app.jobs.is_empty()));
    assert_eq!(platzwart_archive::lock(&output).unwrap(), Some(Lock { method: Method::Aes(256), names: true }), "locked, the names too");
    assert!(platzwart_archive::check_password(&output, &password).unwrap());
    assert!(!platzwart_archive::check_password(&output, &Password::new("Packen-geheim-8")).unwrap());
    assert_eq!(crate::archive_lock::candidates(&output).first(), Some(&password), "remembered");
}
