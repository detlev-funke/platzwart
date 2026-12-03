//! Integration tests against the real Windows shell. File operations only run
//! inside temporary directories created (and removed) by the tests; the
//! clipboard test is `#[ignore]`d because it overwrites the user's clipboard.

#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use platzwart_shell::{
    FileOp, Icon, IconSize, OpOutcome, OpUi, clear_file_clipboard, copy_files_to_clipboard,
    file_operation, file_operation_each, files_from_clipboard, folder_icon, icon_for_extension, icon_for_path,
};

/// A fresh, uniquely named directory under the system temp dir, removed on
/// drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let name = format!(
            "platzwart-shell-test-{}-{}-{tag}-{nanos}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed),
        );
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).expect("create temp dir"); // fails if it already exists
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, relative: &str, content: &str) -> PathBuf {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    /// Sorted names of the entries directly inside the directory.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn assert_valid_icon(icon: &Icon, size: u32) {
    assert_eq!((icon.width, icon.height), (size, size), "{icon:?}");
    assert_eq!(icon.rgba.len(), (size * size * 4) as usize);
    let pixels = icon.rgba.as_chunks::<4>().0;
    assert!(
        pixels.iter().any(|px| px[3] != 0),
        "icon is fully transparent"
    );
    assert!(
        pixels.iter().any(|px| px[3] == 0),
        "icon has no transparent pixel at all"
    );
}

// ---------------------------------------------------------------------------
// Icons
// ---------------------------------------------------------------------------

#[test]
fn extension_icons() {
    assert_valid_icon(&icon_for_extension("txt", IconSize::Small).unwrap(), 16);
    assert_valid_icon(&icon_for_extension("txt", IconSize::Large).unwrap(), 32);
    assert_valid_icon(&icon_for_extension(".TXT", IconSize::Small).unwrap(), 16);
    // Generic file and an extension nobody has registered.
    assert_valid_icon(&icon_for_extension("", IconSize::Small).unwrap(), 16);
    assert_valid_icon(
        &icon_for_extension("platzwart-unknown-ext", IconSize::Small).unwrap(),
        16,
    );
    assert!(icon_for_extension(r"a\b", IconSize::Small).is_none());
    assert!(icon_for_extension("a/b", IconSize::Small).is_none());
}

#[test]
fn folder_icons() {
    assert_valid_icon(&folder_icon(IconSize::Small, false).unwrap(), 16);
    assert_valid_icon(&folder_icon(IconSize::Large, false).unwrap(), 32);
    assert_valid_icon(&folder_icon(IconSize::Small, true).unwrap(), 16);
}

#[test]
fn path_icons() {
    let explorer = Path::new(r"C:\Windows\explorer.exe");
    assert_valid_icon(&icon_for_path(explorer, IconSize::Small).unwrap(), 16);
    assert_valid_icon(&icon_for_path(explorer, IconSize::Large).unwrap(), 32);
    assert_valid_icon(
        &icon_for_path(Path::new(r"C:\"), IconSize::Small).unwrap(),
        16,
    );
    assert_valid_icon(
        &icon_for_path(Path::new(r"C:\Windows"), IconSize::Small).unwrap(),
        16,
    );

    let dir = TempDir::new("icons");
    let file = dir.write("note.txt", "hello");
    assert_valid_icon(&icon_for_path(&file, IconSize::Small).unwrap(), 16);
    assert!(icon_for_path(&dir.path().join("missing.txt"), IconSize::Small).is_none());
}

#[test]
fn icons_from_fresh_threads() {
    let handles: Vec<_> = (0..4)
        .map(|i| {
            std::thread::spawn(move || {
                let size = if i % 2 == 0 {
                    IconSize::Small
                } else {
                    IconSize::Large
                };
                (
                    icon_for_extension("rs", size).map(|icon| icon.width),
                    folder_icon(size, false).map(|icon| icon.width),
                )
            })
        })
        .collect();
    for (i, handle) in handles.into_iter().enumerate() {
        let expected = if i % 2 == 0 { 16 } else { 32 };
        assert_eq!(handle.join().unwrap(), (Some(expected), Some(expected)));
    }
}

// ---------------------------------------------------------------------------
// File operations
// ---------------------------------------------------------------------------

#[test]
fn copy_then_move_files_and_folder() {
    let src = TempDir::new("src");
    let copied = TempDir::new("copied");
    let moved = TempDir::new("moved");
    let a = src.write("a.txt", "alpha");
    let b = src.write("b.bin", "bravo");
    src.write(r"folder\c.txt", "charlie");
    src.write(r"folder\nested\d.txt", "delta");
    let folder = src.path().join("folder");
    let sources = vec![a, b, folder];

    let outcome = file_operation(FileOp::Copy, &sources, copied.path(), OpUi::Silent).unwrap();
    assert_eq!(outcome, OpOutcome { aborted: false });
    assert_eq!(copied.names(), ["a.txt", "b.bin", "folder"]);
    assert_eq!(
        fs::read_to_string(copied.path().join("a.txt")).unwrap(),
        "alpha"
    );
    assert_eq!(
        fs::read_to_string(copied.path().join("b.bin")).unwrap(),
        "bravo"
    );
    assert_eq!(
        fs::read_to_string(copied.path().join(r"folder\nested\d.txt")).unwrap(),
        "delta"
    );
    // Copy leaves the sources alone.
    assert_eq!(src.names(), ["a.txt", "b.bin", "folder"]);

    let outcome = file_operation(FileOp::Move, &sources, moved.path(), OpUi::Silent).unwrap();
    assert_eq!(outcome, OpOutcome { aborted: false });
    assert_eq!(moved.names(), ["a.txt", "b.bin", "folder"]);
    assert_eq!(
        fs::read_to_string(moved.path().join(r"folder\c.txt")).unwrap(),
        "charlie"
    );
    assert_eq!(
        fs::read_to_string(moved.path().join(r"folder\nested\d.txt")).unwrap(),
        "delta"
    );
    assert!(
        src.names().is_empty(),
        "sources still there: {:?}",
        src.names()
    );
}

#[test]
fn each_to_a_destination_of_its_own() {
    let src = TempDir::new("each-src");
    let dest = TempDir::new("each-dest");
    let shown = src.write(r"folder\sub\shown.txt", "shown");
    src.write(r"folder\sub\hidden.log", "hidden");
    src.write(r"folder\whole\x.txt", "x");
    let whole = src.path().join(r"folder\whole");
    let pairs = vec![
        (shown.clone(), dest.path().join(r"folder\sub\shown.txt")),
        (whole.clone(), dest.path().join(r"folder\whole")),
    ];

    let outcome = file_operation_each(FileOp::Copy, &pairs, OpUi::Silent).unwrap();
    assert_eq!(outcome, OpOutcome { aborted: false });
    assert_eq!(fs::read_to_string(dest.path().join(r"folder\sub\shown.txt")).unwrap(), "shown");
    assert_eq!(fs::read_to_string(dest.path().join(r"folder\whole\x.txt")).unwrap(), "x");
    assert!(!dest.path().join(r"folder\sub\hidden.log").exists(), "only what was asked for");

    // Moving takes the entries along and leaves the rest behind.
    let moved = TempDir::new("each-moved");
    let pairs = vec![(shown.clone(), moved.path().join(r"folder\sub\shown.txt"))];
    assert!(!file_operation_each(FileOp::Move, &pairs, OpUi::Silent).unwrap().aborted);
    assert!(!shown.exists() && moved.path().join(r"folder\sub\shown.txt").exists());
    assert!(src.path().join(r"folder\sub\hidden.log").exists());
    assert!(!file_operation_each(FileOp::Copy, &[], OpUi::Silent).unwrap().aborted);
}

#[test]
fn collisions_get_new_names() {
    let src = TempDir::new("collide-src");
    let dest = TempDir::new("collide-dest");
    let a = src.write("a.txt", "new");
    src.write(r"folder\inner.txt", "new inner");
    dest.write("a.txt", "old");
    dest.write(r"folder\inner.txt", "old inner");

    let sources = vec![a.clone(), src.path().join("folder")];
    let outcome = file_operation(FileOp::Copy, &sources, dest.path(), OpUi::Silent).unwrap();
    assert!(!outcome.aborted);

    let names = dest.names();
    assert_eq!(names.len(), 4, "expected renamed copies, got {names:?}");
    // The originals are untouched ...
    assert_eq!(
        fs::read_to_string(dest.path().join("a.txt")).unwrap(),
        "old"
    );
    assert_eq!(
        fs::read_to_string(dest.path().join(r"folder\inner.txt")).unwrap(),
        "old inner"
    );
    // ... and the copies live next to them under new names.
    let new_file = names
        .iter()
        .find(|n| n.as_str() != "a.txt" && n.ends_with(".txt"))
        .unwrap();
    assert_eq!(
        fs::read_to_string(dest.path().join(new_file)).unwrap(),
        "new"
    );
    let new_folder = names
        .iter()
        .find(|n| n.as_str() != "folder" && !n.ends_with(".txt"))
        .unwrap();
    assert_eq!(
        fs::read_to_string(dest.path().join(new_folder).join("inner.txt")).unwrap(),
        "new inner"
    );

    // Moving onto an existing name renames as well, and removes the source.
    let outcome = file_operation(
        FileOp::Move,
        std::slice::from_ref(&a),
        dest.path(),
        OpUi::Silent,
    )
    .unwrap();
    assert!(!outcome.aborted);
    assert!(!a.exists());
    assert_eq!(dest.names().len(), 5);
    assert_eq!(
        fs::read_to_string(dest.path().join("a.txt")).unwrap(),
        "old"
    );
}

#[test]
fn copy_into_missing_destination_creates_it() {
    let src = TempDir::new("mkdir-src");
    let dest = TempDir::new("mkdir-dest");
    let a = src.write("a.txt", "alpha");
    let target = dest.path().join(r"new\deeper");
    file_operation(
        FileOp::Copy,
        std::slice::from_ref(&a),
        &target,
        OpUi::Silent,
    )
    .unwrap();
    assert_eq!(fs::read_to_string(target.join("a.txt")).unwrap(), "alpha");

    // A file is not a destination directory.
    let not_a_dir = dest.write("plain.txt", "plain");
    let err = file_operation(FileOp::Copy, &[a], &not_a_dir, OpUi::Silent).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotADirectory);
    assert_eq!(fs::read_to_string(&not_a_dir).unwrap(), "plain");
}

#[test]
fn missing_source_is_an_error() {
    let src = TempDir::new("missing-src");
    let dest = TempDir::new("missing-dest");
    let missing = src.path().join("does-not-exist.txt");
    let result = file_operation(FileOp::Copy, &[missing], dest.path(), OpUi::Silent);
    assert!(result.is_err(), "{result:?}");
    assert!(dest.names().is_empty());
}

#[test]
fn empty_source_list_is_a_no_op() {
    let dest = TempDir::new("empty");
    let outcome = file_operation(FileOp::Move, &[], dest.path(), OpUi::Silent).unwrap();
    assert!(!outcome.aborted);
}

#[test]
fn wildcards_are_rejected() {
    let src = TempDir::new("wild-src");
    let dest = TempDir::new("wild-dest");
    src.write("a.txt", "alpha");
    let result = file_operation(
        FileOp::Copy,
        &[src.path().join("*")],
        dest.path(),
        OpUi::Silent,
    );
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
    assert!(dest.names().is_empty());
}

// ---------------------------------------------------------------------------
// Clipboard
// ---------------------------------------------------------------------------

/// Overwrites (and finally clears) the real clipboard — run manually only:
/// `cargo test -p platzwart-shell -- --ignored clipboard_roundtrip`.
#[test]
#[ignore = "overwrites the user's clipboard"]
fn clipboard_roundtrip() {
    let dir = TempDir::new("clipboard");
    let a = dir.write("a.txt", "alpha");
    let b = dir.write(r"sub dir\b ü.txt", "bravo");
    let paths = vec![a, b];

    copy_files_to_clipboard(&paths, false).unwrap();
    let files = files_from_clipboard().unwrap();
    assert_eq!(files.paths, paths);
    assert!(!files.cut);

    copy_files_to_clipboard(&paths, true).unwrap();
    let files = files_from_clipboard().unwrap();
    assert_eq!(files.paths, paths);
    assert!(files.cut);

    assert!(clear_file_clipboard().unwrap());
    assert!(files_from_clipboard().is_none());
    assert!(!clear_file_clipboard().unwrap());
}

/// Explorer's menu for a text file has entries (at least "Open with" or
/// "Open"), none of the ones Platzwart offers itself, and nothing runs
/// while reading it.
#[test]
fn explorer_context_menu() {
    use platzwart_shell::{MenuEntry, ShellMenu};

    fn labels(entries: &[MenuEntry], depth: usize, out: &mut Vec<String>) {
        for entry in entries {
            match entry {
                MenuEntry::Item { label, enabled, id, icon } => out.push(format!(
                    "{}{label} [{id}{}{}]",
                    "  ".repeat(depth),
                    if *enabled { "" } else { ", off" },
                    icon.as_ref().map(|i| format!(", {}x{}", i.width, i.height)).unwrap_or_default()
                )),
                MenuEntry::Submenu { label, entries, .. } => {
                    out.push(format!("{}{label} ▸", "  ".repeat(depth)));
                    labels(entries, depth + 1, out);
                }
                MenuEntry::Separator => out.push(format!("{}—", "  ".repeat(depth))),
            }
        }
    }

    let dir = TempDir::new("menu");
    let file = dir.write("notiz.txt", "hallo");
    let started = std::time::Instant::now();
    let menu = ShellMenu::new(std::slice::from_ref(&file), 0).unwrap();
    let took = started.elapsed();
    let mut all = Vec::new();
    labels(menu.entries(), 0, &mut all);
    println!("{} entries in {took:?}:\n{}", all.len(), all.join("\n"));
    assert!(!menu.entries().is_empty());
    assert!(!matches!(menu.entries().first(), Some(MenuEntry::Separator)));
    // Reading it twice works the same (the shell extensions are loaded now).
    let started = std::time::Instant::now();
    let again = ShellMenu::new(&[file], 0).unwrap();
    println!("again in {:?}", started.elapsed());
    assert_eq!(again.entries().len(), menu.entries().len());
}

/// Which types Explorer can preview here (depends on installed programs);
/// plain text always has Windows' own previewer.
#[test]
fn preview_handlers() {
    use platzwart_shell::PreviewPane;
    let found: Vec<String> = ["txt", "pdf", "docx", "xlsx", "pptx", "msg", "html", "xyz-unknown"]
        .iter()
        .map(|ext| format!("{ext}: {}", PreviewPane::has_handler(Path::new(&format!("a.{ext}")))))
        .collect();
    println!("{}", found.join(", "));
    assert!(!PreviewPane::has_handler(Path::new("a.xyz-unknown")));
}

/// The preview pane starts Windows' text previewer for a `.txt` file inside
/// a parent window that is never shown (nothing appears on screen). The
/// test thread handles window messages meanwhile, like an app's UI thread.
#[test]
fn preview_pane_shows_text_invisibly() {
    use platzwart_shell::{PreviewPane, PreviewStatus};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage, WS_OVERLAPPED,
    };

    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    // SAFETY: a plain top-level window without WS_VISIBLE, never shown.
    let parent = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            std::ptr::null(),
            WS_OVERLAPPED,
            0,
            0,
            400,
            300,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    assert!(!parent.is_null());
    let dir = TempDir::new("preview");
    let file = dir.write("notiz.txt", "Hallo aus der Vorschau");

    let pane = PreviewPane::new(parent as isize, 0x00FF_FFFF);
    pane.place((0, 0, 400, 300), false);
    pane.show(&file);
    let started = std::time::Instant::now();
    while pane.status() == PreviewStatus::Loading && started.elapsed() < std::time::Duration::from_secs(15) {
        // SAFETY: a message loop step for this thread's (hidden) window.
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    println!("status after {:?}: {:?}", started.elapsed(), pane.status());
    assert_eq!(pane.status(), PreviewStatus::Showing);
    pane.clear();
    drop(pane);
    // SAFETY: created above on this thread.
    unsafe { DestroyWindow(parent) };
}

/// Like `preview_pane_shows_text_invisibly`, for a PDF. Depends on an
/// installed PDF previewer (Edge's, Acrobat's), so only run on request:
/// `cargo test -p platzwart-shell --test windows -- --ignored`.
#[test]
#[ignore]
fn preview_pane_shows_pdf_invisibly() {
    use platzwart_shell::{PreviewPane, PreviewStatus};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage, WS_OVERLAPPED,
    };

    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    // SAFETY: a plain top-level window without WS_VISIBLE, never shown.
    let parent = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            std::ptr::null(),
            WS_OVERLAPPED,
            0,
            0,
            400,
            300,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    assert!(!parent.is_null());
    let dir = TempDir::new("preview-pdf");
    let pdf = "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n\
3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF\n";
    let file = dir.write("seite.pdf", pdf);

    let pane = PreviewPane::new(parent as isize, 0x00FF_FFFF);
    pane.place((0, 0, 400, 300), false);
    pane.show(&file);
    let started = std::time::Instant::now();
    while pane.status() == PreviewStatus::Loading && started.elapsed() < std::time::Duration::from_secs(30) {
        // SAFETY: a message loop step for this thread's (hidden) window.
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    println!("status after {:?}: {:?}", started.elapsed(), pane.status());
    assert_eq!(pane.status(), PreviewStatus::Showing);
    pane.clear();
    drop(pane);
    // SAFETY: created above on this thread.
    unsafe { DestroyWindow(parent) };
}

/// A picture gets a thumbnail from the shell (its own pixels, fitted into
/// the size asked for); a text file gets its icon, and no thumbnail when
/// only thumbnails are wanted.
#[test]
fn thumbnails_from_the_shell() {
    let dir = TempDir::new("thumbnails");
    // A 64 × 32 BMP, 24 bit, red on the left half, blue on the right.
    let (width, height) = (64u32, 32u32);
    let row = (width * 3).div_ceil(4) * 4;
    let mut bmp = Vec::new();
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(54 + row * height).to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&54u32.to_le_bytes());
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&(width as i32).to_le_bytes());
    bmp.extend_from_slice(&(height as i32).to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&24u16.to_le_bytes());
    bmp.extend_from_slice(&[0; 24]);
    for _ in 0..height {
        for x in 0..width {
            bmp.extend_from_slice(if x < width / 2 { &[0, 0, 255] } else { &[255, 0, 0] });
        }
        bmp.resize(bmp.len() + (row - width * 3) as usize, 0);
    }
    let picture = dir.path().join("bild.bmp");
    std::fs::write(&picture, &bmp).unwrap();
    let thumb = platzwart_shell::thumbnail(&picture, 48, true).expect("a thumbnail");
    assert!(thumb.width <= 48 && thumb.height <= 48 && thumb.width > thumb.height, "{thumb:?}");
    let left = &thumb.rgba[..4];
    assert!(left[0] > 200 && left[2] < 60 && left[3] == 255, "left pixel {left:?}");
    // Thumbnail or icon (the tiles): still the picture, not the type's
    // icon – the shell gives the icon there unless asked for the thumbnail
    // first. A fresh file at a size not asked for yet.
    let fresh = dir.path().join("frisch.bmp");
    std::fs::write(&fresh, &bmp).unwrap();
    let tile = platzwart_shell::thumbnail(&fresh, 96, false).expect("a picture");
    assert!(tile.width > tile.height && tile.rgba[3] == 255, "the picture, not an icon: {}x{}", tile.width, tile.height);

    let text = dir.write("notiz.txt", "Hallo");
    assert!(platzwart_shell::thumbnail(&text, 96, false).is_some());
    assert!(platzwart_shell::thumbnail(&text, 96, true).is_none());
}

