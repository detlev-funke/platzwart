//! "Open as administrator" starts Platzwart once more, and this one closes
//! as soon as the new one is there. What lives only in this run goes over in
//! a file of its own, named after [`FLAG`] on the command line: the search,
//! whether the exclusions apply, the Files panels, the way back and forward,
//! where the window is. The new one reads the file and deletes it once its
//! window is open – which tells this one it may go.
//!
//! The settings do not go over: the new one keeps to its own account's
//! settings folder – the same one, with this account's administrator
//! rights. With another account's, the folder of this account would let it
//! put programs into the menus that then run with those rights.
//!
//! Not to be confused with `crate::single_instance`, which only sends a
//! later start's folder to the Platzwart already running.
//!
//! One line per thing, `key<TAB>value…`; the German keys are the file
//! format, like those of the settings files.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::{Bounds, WindowBounds, point, px, size};

/// On the command line, followed by the file's path.
pub const FLAG: &str = "--handover";

/// How long the new Platzwart may take to open its window.
pub const WITHIN: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Handover {
    pub window: Option<WindowBounds>,
    pub search: Search,
    /// The exclusions' main switch.
    pub exclusions_on: bool,
    /// "Flat", switched on by hand (a search switches it on by itself).
    pub flat: bool,
    pub views: Vec<View>,
    /// The Files panel navigation goes to.
    pub active: usize,
    /// The folders to go back and forward to (`None`: "This PC").
    pub back: Vec<Option<PathBuf>>,
    pub forward: Vec<Option<PathBuf>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Search {
    /// The single search line.
    pub line: String,
    /// The expanded search is open.
    pub expanded: bool,
    /// Its terms, each on or off, and the text being typed there.
    pub terms: Vec<(String, bool)>,
    pub typed: String,
    /// The chips as typed (`*.pdf`, `src/`, `@code`, `&1`), each on or off.
    pub chips: Vec<(String, bool)>,
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub contents: bool,
    /// A search runs – in this folder (`None` inside: "This PC").
    pub scope: Option<Option<PathBuf>>,
}

/// One Files panel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    /// The folder shown (`None`: "This PC").
    pub folder: Option<PathBuf>,
    pub pinned: bool,
    /// The column sorted by (its title), and which way.
    pub sort: Option<String>,
    pub descending: bool,
}

impl Handover {
    pub fn to_text(&self) -> String {
        let mut text = String::new();
        let mut line = |parts: &[&str]| {
            let parts: Vec<String> = parts.iter().map(|p| escape(p)).collect();
            text.push_str(&parts.join("\t"));
            text.push('\n');
        };
        let on = |on: bool| if on { "an" } else { "aus" };
        if let Some(window) = self.window {
            let (state, bounds) = match window {
                WindowBounds::Windowed(b) => ("normal", b),
                WindowBounds::Maximized(b) => ("maximiert", b),
                WindowBounds::Fullscreen(b) => ("vollbild", b),
            };
            let numbers = [bounds.origin.x, bounds.origin.y, bounds.size.width, bounds.size.height].map(|n| n.as_f32().to_string());
            line(&["fenster", state, &numbers[0], &numbers[1], &numbers[2], &numbers[3]]);
        }
        let search = &self.search;
        line(&["suche", &search.line]);
        if search.expanded {
            line(&["suche-erweitert"]);
        }
        for (term, state) in &search.terms {
            line(&["begriff", on(*state), term]);
        }
        line(&["getippt", &search.typed]);
        for (chip, state) in &search.chips {
            line(&["chip", on(*state), chip]);
        }
        for (set, name) in [
            (search.regex, "regex"),
            (search.case_sensitive, "gross-klein"),
            (search.whole_word, "ganzes-wort"),
            (search.contents, "inhalt"),
        ] {
            if set {
                line(&["option", name]);
            }
        }
        if let Some(scope) = &search.scope {
            line(&["suchort", &folder_text(scope)]);
        }
        if self.exclusions_on {
            line(&["ausschluesse-an"]);
        }
        if self.flat {
            line(&["flach"]);
        }
        for view in &self.views {
            let pinned = if view.pinned { "angeheftet" } else { "frei" };
            let order = if view.descending { "ab" } else { "auf" };
            line(&["liste", pinned, order, view.sort.as_deref().unwrap_or(""), &folder_text(&view.folder)]);
        }
        line(&["aktiv", &self.active.to_string()]);
        for folder in &self.back {
            line(&["zurueck", &folder_text(folder)]);
        }
        for folder in &self.forward {
            line(&["vor", &folder_text(folder)]);
        }
        text
    }

    /// What `to_text` wrote; lines it does not know are left out.
    pub fn parse(text: &str) -> Self {
        let mut handover = Self::default();
        for line in text.lines() {
            let parts: Vec<String> = line.split('\t').map(unescape).collect();
            let part = |ix: usize| parts.get(ix).map_or("", String::as_str);
            let folder = |ix: usize| Some(PathBuf::from(part(ix))).filter(|p| !p.as_os_str().is_empty());
            let on = |ix: usize| part(ix) == "an";
            let search = &mut handover.search;
            match part(0) {
                "fenster" => handover.window = window(part(1), [part(2), part(3), part(4), part(5)]),
                "suche" => search.line = part(1).to_string(),
                "suche-erweitert" => search.expanded = true,
                "begriff" => search.terms.push((part(2).to_string(), on(1))),
                "getippt" => search.typed = part(1).to_string(),
                "chip" => search.chips.push((part(2).to_string(), on(1))),
                "option" => match part(1) {
                    "regex" => search.regex = true,
                    "gross-klein" => search.case_sensitive = true,
                    "ganzes-wort" => search.whole_word = true,
                    "inhalt" => search.contents = true,
                    _ => {}
                },
                "suchort" => search.scope = Some(folder(1)),
                "ausschluesse-an" => handover.exclusions_on = true,
                "flach" => handover.flat = true,
                "liste" => handover.views.push(View {
                    pinned: part(1) == "angeheftet",
                    descending: part(2) == "ab",
                    sort: Some(part(3).to_string()).filter(|s| !s.is_empty()),
                    folder: folder(4),
                }),
                "aktiv" => handover.active = part(1).parse().unwrap_or(0),
                "zurueck" => handover.back.push(folder(1)),
                "vor" => handover.forward.push(folder(1)),
                _ => {}
            }
        }
        handover
    }

    /// Written to a file of its own in the temporary folder; its path.
    pub fn write(&self) -> std::io::Result<PathBuf> {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let file = std::env::temp_dir().join(format!("platzwart-uebergabe-{}-{nanos}.txt", std::process::id()));
        std::fs::write(&file, self.to_text())?;
        Ok(file)
    }
}

/// The handover named on the command line, if there is one: its file and
/// what it holds.
pub fn from_args() -> Option<(PathBuf, Handover)> {
    from(std::env::args_os())
}

fn from(args: impl Iterator<Item = OsString>) -> Option<(PathBuf, Handover)> {
    let mut args = args.skip_while(|arg| arg != FLAG);
    args.next()?;
    let file = PathBuf::from(args.next()?);
    let text = std::fs::read_to_string(&file).ok()?;
    Some((file, Handover::parse(&text)))
}

/// The file goes: taken over (which tells the Platzwart waiting that it
/// may go), or not needed any more.
pub fn remove(file: &Path) {
    let _ = std::fs::remove_file(file);
}

/// Waits until the new Platzwart has taken the handover (its file is
/// gone): true. False if it ended before – `ended` waits a moment and tells
/// whether it did – or did not take it within `within`.
pub fn wait_taken(file: &Path, within: Duration, mut ended: impl FnMut(Duration) -> bool) -> bool {
    let started = Instant::now();
    loop {
        if !file.exists() {
            return true;
        }
        if started.elapsed() >= within {
            return false;
        }
        if ended(Duration::from_millis(100)) {
            return !file.exists();
        }
    }
}

fn folder_text(folder: &Option<PathBuf>) -> String {
    folder.as_ref().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()
}

fn window(state: &str, numbers: [&str; 4]) -> Option<WindowBounds> {
    let [x, y, width, height] = numbers.map(|n| n.parse::<f32>().ok());
    let bounds = Bounds { origin: point(px(x?), px(y?)), size: size(px(width?), px(height?)) };
    if bounds.size.width.as_f32() < 1. || bounds.size.height.as_f32() < 1. {
        return None;
    }
    match state {
        "normal" => Some(WindowBounds::Windowed(bounds)),
        "maximiert" => Some(WindowBounds::Maximized(bounds)),
        "vollbild" => Some(WindowBounds::Fullscreen(bounds)),
        _ => None,
    }
}

/// Tabs, line breaks and backslashes as `\t`, `\n`, `\r`, `\\`.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => escaped.push_str("\\\\"),
            '\t' => escaped.push_str("\\t"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            c => escaped.push(c),
        }
    }
    escaped
}

fn unescape(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            plain.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => plain.push('\t'),
            Some('n') => plain.push('\n'),
            Some('r') => plain.push('\r'),
            Some(other) => plain.push(other),
            None => plain.push('\\'),
        }
    }
    plain
}

#[cfg(test)]
mod tests {
    use super::{FLAG, Handover, Search, View, from, remove, wait_taken};
    use gpui_kit::{Bounds, WindowBounds, point, px, size};
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    fn full() -> Handover {
        Handover {
            window: Some(WindowBounds::Maximized(Bounds { origin: point(px(-7.5), px(12.)), size: size(px(1500.), px(900.25)) })),
            search: Search {
                line: "bericht\t2026".into(),
                expanded: true,
                terms: vec![("rechnung".into(), true), ("angebot\\entwurf".into(), false)],
                typed: "mahn".into(),
                chips: vec![("*.pdf".into(), true), ("src/".into(), false), ("@code".into(), true), ("&1".into(), true)],
                regex: true,
                case_sensitive: false,
                whole_word: true,
                contents: true,
                scope: Some(Some(PathBuf::from(r"D:\Projekte"))),
            },
            exclusions_on: true,
            flat: true,
            views: vec![
                View { folder: Some(PathBuf::from(r"C:\System Volume Information")), pinned: false, sort: Some("Größe".into()), descending: true },
                View { folder: None, pinned: true, sort: None, descending: false },
            ],
            active: 1,
            back: vec![None, Some(PathBuf::from(r"C:\"))],
            forward: vec![Some(PathBuf::from("C:\\Users\nzwei"))],
        }
    }

    /// Everything comes back as written – tabs, line breaks and
    /// backslashes in it too; the window with its fractions.
    #[test]
    fn written_and_read_again() {
        let handover = full();
        assert_eq!(Handover::parse(&handover.to_text()), handover);
        assert_eq!(Handover::parse(&Handover::default().to_text()), Handover::default());
        // A search over everything differs from none.
        let everywhere = Handover { search: Search { scope: Some(None), ..Search::default() }, ..Handover::default() };
        assert_eq!(Handover::parse(&everywhere.to_text()), everywhere);
        // Unknown lines and a broken window are left out.
        let odd = Handover::parse("neu\tirgendwas\nfenster\tnormal\t1\tzwei\t3\t4\nflach\n");
        assert_eq!(odd, Handover { flat: true, ..Handover::default() });
    }

    /// A settings folder named in the file (as older versions wrote it) is
    /// not taken: it may be another account's, whose programs in the menus
    /// would run with these administrator rights.
    #[test]
    fn no_settings_folder_goes_over() {
        let text = "einstellungen\tC:\\\\Users\\\\Anna\\\\AppData\\\\Roaming\\\\Platzwart\nflach\n";
        assert_eq!(Handover::parse(text), Handover { flat: true, ..Handover::default() });
        assert!(!full().to_text().contains("Platzwart"));
        assert!(!full().to_text().contains("einstellungen"));
    }

    /// From the command line after the flag; the file read, kept until
    /// taken. None without the flag or its file. (Files of their own in the
    /// temporary folder.)
    #[test]
    fn from_the_command_line() {
        let file = full().write().unwrap();
        let args = |extra: &[&str]| -> Vec<OsString> {
            ["platzwart.exe", r"C:\System Volume Information"].iter().chain(extra).map(OsString::from).collect()
        };
        let (named, read) = from(args(&[FLAG, &file.to_string_lossy()]).into_iter()).unwrap();
        assert_eq!((named.as_path(), read), (file.as_path(), full()));
        assert!(file.exists(), "kept until the window is open");
        assert!(from(args(&[]).into_iter()).is_none());
        assert!(from(args(&[FLAG]).into_iter()).is_none());
        remove(&file);
        assert!(from(args(&[FLAG, &file.to_string_lossy()]).into_iter()).is_none(), "gone: nothing to take");
    }

    /// Taken: once the file is gone. Not taken: the new one ended first,
    /// or took too long.
    #[test]
    fn waiting_for_the_new_one() {
        let file = Handover::default().write().unwrap();
        let mut waited = 0;
        let taken = wait_taken(&file, Duration::from_secs(10), |_| {
            waited += 1;
            if waited == 3 {
                remove(&file);
            }
            false
        });
        assert!(taken && waited == 3);

        let file = Handover::default().write().unwrap();
        assert!(!wait_taken(&file, Duration::from_secs(10), |_| true), "ended without taking it");
        let started = Instant::now();
        assert!(!wait_taken(&file, Duration::from_millis(50), |pause| {
            std::thread::sleep(pause);
            false
        }));
        assert!(started.elapsed() < Duration::from_secs(5));
        remove(&file);
    }
}
