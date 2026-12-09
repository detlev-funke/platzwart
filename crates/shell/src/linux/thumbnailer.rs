//! Pictures of files no file manager has made one for yet (videos, PDFs,
//! office documents …), made the way the desktops make them:
//!
//! - by the thumbnailer service (`org.freedesktop.thumbnails.Thumbnailer1`,
//!   tumbler – Xfce's, found elsewhere too), where it runs or can be
//!   started, for the types it says it can do; it writes them into the
//!   cache, from where they are read;
//! - else by the thumbnailers the desktop has installed
//!   (`thumbnailers/*.thumbnailer`, as GNOME runs them – ffmpegthumbnailer,
//!   Evince, LibreOffice …); what they make is put into the cache here.
//!
//! Either way the picture is in the cache afterwards, for every program
//! and the next start. A file nothing could be made for is not asked for
//! again while Platzwart runs (until it changes). Called from the
//! thumbnail threads; a picture may take up to [`WAIT`].

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock, mpsc};
use std::time::{Duration, UNIX_EPOCH};

use image::ImageReader;

use crate::Icon;
use crate::thumbnails::{self, Thumbnailer, Waiting};

const SERVICE: &str = "org.freedesktop.thumbnails.Thumbnailer1";
const SERVICE_PATH: &str = "/org/freedesktop/thumbnails/Thumbnailer1";
/// How long a picture may take to be made.
const WAIT: Duration = Duration::from_secs(10);

/// Files nothing could be made for, by URI and time of change.
static FAILED: LazyLock<Mutex<HashSet<(String, u64)>>> = LazyLock::new(Mutex::default);

/// A picture of the file at `path` fitting in `size`, made now and put
/// into the cache `cache`; `None` if nothing can make one.
pub(crate) fn make(cache: &Path, path: &Path, size: u32) -> Option<Icon> {
    let meta = std::fs::metadata(path).ok().filter(std::fs::Metadata::is_file)?;
    let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let mime = super::icons::mime_of(path)?;
    let uri = thumbnails::uri_of(path);
    let key = (uri, mtime);
    let failed = || FAILED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if failed().contains(&key) {
        return None;
    }
    let by_service = service().filter(|service| service.supported.contains(&mime));
    let by_program = || installed().iter().find(|thumbnailer| thumbnailer.mime_types.contains(&mime));
    if by_service.is_none() && by_program().is_none() {
        return None;
    }
    let (uri, mtime) = &key;
    let made = by_service
        .and_then(|service| service.make(uri, &mime, size))
        .and_then(|()| thumbnails::thumbnail(Some(cache), path, size))
        .or_else(|| by_program().and_then(|thumbnailer| run(thumbnailer, cache, path, uri, *mtime, size)));
    if made.is_none() {
        failed().insert(key);
    }
    made
}

// ---------------------------------------------------------------------------
// The thumbnailer service
// ---------------------------------------------------------------------------

/// The thumbnailer service, once reached: what it can do and the thread
/// that asks it.
struct Service {
    /// The types it makes pictures of (of local files).
    supported: HashSet<String>,
    /// The cache folders it fills.
    flavors: Vec<String>,
    asks: mpsc::Sender<Event>,
}

enum Event {
    Ask { uri: String, mime: String, flavor: &'static str, done: mpsc::Sender<bool> },
    Answered { request: u32, uris: Vec<String>, made: bool },
    Finished(u32),
}

static SERVICE_FOUND: OnceLock<Option<Service>> = OnceLock::new();

fn service() -> Option<&'static Service> {
    SERVICE_FOUND.get_or_init(|| Service::start().ok()).as_ref()
}

impl Service {
    fn start() -> zbus::Result<Self> {
        let connection = zbus::blocking::Connection::session()?;
        let proxy = zbus::blocking::Proxy::new(&connection, SERVICE, SERVICE_PATH, SERVICE)?;
        // Asking starts it where it is installed but not running.
        let (schemes, mimes): (Vec<String>, Vec<String>) = proxy.call("GetSupported", &())?;
        let supported = schemes.iter().zip(mimes).filter(|(scheme, _)| *scheme == "file").map(|(_, mime)| mime).collect();
        let flavors: Vec<String> = proxy.call("GetFlavors", &())?;
        let signals = proxy.receive_all_signals()?;
        let (asks, events) = mpsc::channel();
        let answers = asks.clone();
        std::thread::Builder::new().name("thumbnailer-answers".into()).spawn(move || {
            for message in signals {
                let Some(event) = answer(&message) else { continue };
                if answers.send(event).is_err() {
                    break;
                }
            }
        })?;
        // One thread asks; the answers come to it in the same line.
        std::thread::Builder::new().name("thumbnailer".into()).spawn(move || {
            let mut waiting = Waiting::default();
            for event in events {
                match event {
                    Event::Ask { uri, mime, flavor, done } => {
                        let body = (&[uri.as_str()][..], &[mime.as_str()][..], flavor, "foreground", 0u32);
                        match proxy.call::<_, _, u32>("Queue", &body) {
                            Ok(request) => waiting.asked(request, uri, done),
                            Err(_) => {
                                let _ = done.send(false);
                            }
                        }
                    }
                    Event::Answered { request, uris, made } => waiting.answered(request, &uris, made),
                    Event::Finished(request) => waiting.finished(request),
                }
            }
        })?;
        Ok(Self { supported, flavors, asks })
    }

    /// Has the picture of `uri` made for `size`: `Some` once it is in the
    /// cache.
    fn make(&self, uri: &str, mime: &str, size: u32) -> Option<()> {
        let flavor = thumbnails::offered_flavor(&self.flavors, size)?;
        let (done, made) = mpsc::channel();
        self.asks.send(Event::Ask { uri: uri.into(), mime: mime.into(), flavor, done }).ok()?;
        made.recv_timeout(WAIT).ok()?.then_some(())
    }
}

/// What a signal of the service says: pictures made (`Ready`), not made
/// (`Error`), a request done (`Finished`).
fn answer(message: &zbus::Message) -> Option<Event> {
    let header = message.header();
    let body = message.body();
    match header.member()?.as_str() {
        "Ready" => body.deserialize::<(u32, Vec<String>)>().ok().map(|(request, uris)| Event::Answered { request, uris, made: true }),
        "Error" => {
            let (request, uris, _, _) = body.deserialize::<(u32, Vec<String>, i32, String)>().ok()?;
            Some(Event::Answered { request, uris, made: false })
        }
        "Finished" => body.deserialize::<u32>().ok().map(Event::Finished),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// The desktop's thumbnailers
// ---------------------------------------------------------------------------

/// The thumbnailers installed, read once: the user's first; a file of the
/// user's hides the system's of the same name, one whose program is
/// missing counts not.
fn installed() -> &'static [Thumbnailer] {
    static INSTALLED: OnceLock<Vec<Thumbnailer>> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        for dir in super::icons::data_dirs() {
            let Ok(entries) = std::fs::read_dir(dir.join("thumbnailers")) else { continue };
            let mut files: Vec<PathBuf> = entries.filter_map(|entry| Some(entry.ok()?.path())).filter(|path| path.extension().is_some_and(|ext| ext == "thumbnailer")).collect();
            files.sort();
            for file in files {
                if !seen.insert(file.file_name().map(ToOwned::to_owned)) {
                    continue;
                }
                let Some(thumbnailer) = std::fs::read_to_string(&file).ok().and_then(|text| thumbnails::parse_thumbnailer(&text)) else { continue };
                let program = thumbnailer.try_exec.clone().or_else(|| thumbnailer.exec.split_whitespace().next().map(|word| word.trim_matches('"').to_owned()));
                if program.is_some_and(|program| on_path(&program)) {
                    found.push(thumbnailer);
                }
            }
        }
        found
    })
}

fn on_path(program: &str) -> bool {
    let program = Path::new(program);
    if program.is_absolute() {
        return program.is_file();
    }
    std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

/// Runs `thumbnailer` for the file at `path`, puts what it made into the
/// cache and gives it back fitted into `size`.
fn run(thumbnailer: &Thumbnailer, cache: &Path, path: &Path, uri: &str, mtime: u64, size: u32) -> Option<Icon> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let (fits, _) = thumbnails::flavor(size);
    let output = std::env::temp_dir().join(format!("platzwart-thumbnail-{}-{}.png", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let line = thumbnails::command_line(&thumbnailer.exec, path, uri, &output, fits)?;
    let (program, arguments) = line.split_first()?;
    let ran = super::network::run(Command::new(program).args(arguments), WAIT);
    let image = ran.ok().filter(|ran| ran.status.success()).and_then(|_| ImageReader::open(&output).ok()?.with_guessed_format().ok()?.decode().ok());
    let _ = std::fs::remove_file(&output);
    let image = image?;
    // Kept for the next time – a cache that cannot be written still
    // leaves the picture for now.
    let _ = thumbnails::store(cache, uri, mtime, &image, size);
    Some(thumbnails::fit(image, size))
}
