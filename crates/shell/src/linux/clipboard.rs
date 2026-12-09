//! Files on the clipboard the way Linux file managers put them there: the
//! X11 selection `CLIPBOARD`, offering `x-special/gnome-copied-files`
//! (Files/Nautilus, Nemo, Caja, Thunar), `text/uri-list` with
//! `application/x-kde-cutselection` (Dolphin) and the paths as text. On a
//! Wayland desktop the compositor hands it on to Wayland programs through
//! XWayland, as it does for every X11 program.
//!
//! Without an X server (`DISPLAY` unset) the same forms go through the
//! compositor's data control where it has one (see `data_control.rs`:
//! KDE Plasma, the wlroots desktops). Where neither is there the files stay
//! on this process's own clipboard: a paste in Platzwart still finds them,
//! other programs do not see them.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, Once, PoisonError, mpsc};
use std::time::{Duration, Instant};

use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, Property, SelectionNotifyEvent,
    SelectionRequestEvent, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::data_control;
use crate::{ClipboardFiles, ClipboardFormat, freedesktop};

/// How long another program may take to answer.
const ANSWER: Duration = Duration::from_secs(2);
/// More than any list of files.
const LIST_LIMIT: usize = 64 << 20;

/// What this process put on the clipboard, while it is there.
struct Own {
    files: ClipboardFiles,
    generation: u64,
}

static OWN: Mutex<Option<Own>> = Mutex::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static SEQUENCE: AtomicU32 = AtomicU32::new(0);

fn own() -> MutexGuard<'static, Option<Own>> {
    OWN.lock().unwrap_or_else(PoisonError::into_inner)
}

fn changed() {
    SEQUENCE.fetch_add(1, Ordering::Relaxed);
}

fn x11<E: std::error::Error + Send + Sync + 'static>(err: E) -> io::Error {
    io::Error::other(err)
}

// ----------------------------------------------------------------------------
// The X server

struct Atoms {
    clipboard: Atom,
    targets: Atom,
    timestamp: Atom,
    incr: Atom,
    utf8_string: Atom,
    text_utf8: Atom,
    gnome: Atom,
    uri_list: Atom,
    kde_cut: Atom,
    /// Where answers are put on our window.
    property: Atom,
    /// Forms that only describe the others.
    meta: [Atom; 5],
}

/// A connection with a window of its own (never shown) to talk about the
/// clipboard with.
struct X {
    conn: RustConnection,
    window: Window,
    atoms: Atoms,
}

impl X {
    fn connect() -> io::Result<Self> {
        let (conn, screen) = x11rb::connect(None).map_err(x11)?;
        let root = conn.setup().roots.get(screen).ok_or_else(|| io::Error::other("no such screen"))?.root;
        let window = conn.generate_id().map_err(x11)?;
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(x11)?;
        let names = [
            "CLIPBOARD",
            "TARGETS",
            "TIMESTAMP",
            "INCR",
            "UTF8_STRING",
            "text/plain;charset=utf-8",
            freedesktop::GNOME_COPIED_FILES,
            freedesktop::URI_LIST,
            freedesktop::KDE_CUT_SELECTION,
            "PLATZWART_CLIPBOARD",
            "MULTIPLE",
            "SAVE_TARGETS",
            "DELETE",
        ];
        let cookies = names.iter().map(|name| conn.intern_atom(false, name.as_bytes())).collect::<Result<Vec<_>, _>>().map_err(x11)?;
        let atoms: Vec<Atom> = cookies.into_iter().map(|cookie| cookie.reply().map(|r| r.atom)).collect::<Result<_, _>>().map_err(x11)?;
        let [clipboard, targets, timestamp, incr, utf8_string, text_utf8, gnome, uri_list, kde_cut, property, multiple, save_targets, delete] =
            atoms[..]
        else {
            unreachable!("an atom for each name")
        };
        let meta = [targets, timestamp, multiple, save_targets, delete];
        let atoms = Atoms { clipboard, targets, timestamp, incr, utf8_string, text_utf8, gnome, uri_list, kde_cut, property, meta };
        Ok(Self { conn, window, atoms })
    }

    /// The first event `pick` takes, within [`ANSWER`]; `None` when none
    /// came in time.
    fn wait_for<T>(&self, mut pick: impl FnMut(&Event) -> Option<T>) -> io::Result<Option<T>> {
        let until = Instant::now() + ANSWER;
        loop {
            match self.conn.poll_for_event().map_err(x11)? {
                Some(event) => {
                    if let Some(found) = pick(&event) {
                        return Ok(Some(found));
                    }
                }
                None if Instant::now() >= until => return Ok(None),
                None => std::thread::sleep(Duration::from_millis(2)),
            }
        }
    }

    /// The X server's time now: a property changed on our window carries it.
    fn server_time(&self) -> io::Result<u32> {
        let (window, property) = (self.window, self.atoms.property);
        self.conn.change_property8(PropMode::APPEND, window, property, AtomEnum::STRING, &[]).map_err(x11)?;
        self.conn.flush().map_err(x11)?;
        self.wait_for(|event| match event {
            Event::PropertyNotify(e) if e.window == window && e.atom == property => Some(e.time),
            _ => None,
        })?
        .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "the X server did not answer"))
    }

    fn has_owner(&self) -> io::Result<bool> {
        let owner = self.conn.get_selection_owner(self.atoms.clipboard).map_err(x11)?.reply().map_err(x11)?.owner;
        Ok(owner != x11rb::NONE)
    }

    /// The forms the clipboard's owner offers.
    fn targets(&self) -> io::Result<Vec<Atom>> {
        Ok(self
            .convert(self.atoms.targets, LIST_LIMIT)?
            .map(|bytes| bytes.as_chunks::<4>().0.iter().map(|b| u32::from_ne_bytes(*b)).collect())
            .unwrap_or_default())
    }

    /// The clipboard as `target`, at most `limit` bytes; `None` where its
    /// owner does not offer it.
    fn convert(&self, target: Atom, limit: usize) -> io::Result<Option<Vec<u8>>> {
        let (window, property) = (self.window, self.atoms.property);
        self.conn.delete_property(window, property).map_err(x11)?;
        self.conn.convert_selection(window, self.atoms.clipboard, target, property, x11rb::CURRENT_TIME).map_err(x11)?;
        self.conn.flush().map_err(x11)?;
        let notify = self
            .wait_for(|event| match event {
                Event::SelectionNotify(e) if e.requestor == window => Some(*e),
                _ => None,
            })?
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "the program holding the clipboard did not answer"))?;
        if notify.property == x11rb::NONE {
            return Ok(None);
        }
        let words = u32::try_from(limit.div_ceil(4)).unwrap_or(u32::MAX);
        let reply = self.conn.get_property(true, window, property, AtomEnum::ANY, 0, words).map_err(x11)?.reply().map_err(x11)?;
        if reply.type_ != self.atoms.incr {
            let mut bytes = reply.value;
            bytes.truncate(limit);
            return Ok(Some(bytes));
        }
        // Large: it comes in pieces, each once the one before was taken
        // (deleting the property asks for the next); an empty one ends it.
        let mut bytes = Vec::new();
        while bytes.len() < limit {
            let more = self.wait_for(|event| match event {
                Event::PropertyNotify(e) if e.window == window && e.atom == property && e.state == Property::NEW_VALUE => Some(()),
                _ => None,
            })?;
            if more.is_none() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "the program holding the clipboard stopped answering"));
            }
            let piece = self.conn.get_property(true, window, property, AtomEnum::ANY, 0, u32::MAX / 4).map_err(x11)?.reply().map_err(x11)?;
            if piece.value.is_empty() {
                break;
            }
            bytes.extend_from_slice(&piece.value);
        }
        bytes.truncate(limit);
        Ok(Some(bytes))
    }

    /// Nobody holds the clipboard any more.
    fn clear(&self) -> io::Result<()> {
        self.conn.set_selection_owner(x11rb::NONE, self.atoms.clipboard, x11rb::CURRENT_TIME).map_err(x11)?;
        self.conn.flush().map_err(x11)
    }
}

// ----------------------------------------------------------------------------
// Putting files there

/// What is offered for one list of files, in every form.
struct Offer {
    gnome: Vec<u8>,
    uri_list: Vec<u8>,
    kde_cut: Vec<u8>,
    text: Vec<u8>,
}

impl Offer {
    fn new(files: &ClipboardFiles) -> Self {
        let uris: Vec<String> = files.paths.iter().map(|path| freedesktop::file_uri(path.as_os_str().as_bytes())).collect();
        let text = files.paths.iter().map(|path| path.as_os_str().as_bytes()).collect::<Vec<_>>().join(&b'\n');
        Self {
            gnome: freedesktop::gnome_copied_files(files.cut, &uris).into_bytes(),
            uri_list: freedesktop::uri_list(&uris).into_bytes(),
            kde_cut: if files.cut { b"1".to_vec() } else { b"0".to_vec() },
            text,
        }
    }

    /// Every form by its name, for the Wayland clipboard.
    fn forms(&self) -> data_control::Forms {
        let forms = [
            (freedesktop::GNOME_COPIED_FILES, &self.gnome),
            (freedesktop::URI_LIST, &self.uri_list),
            (freedesktop::KDE_CUT_SELECTION, &self.kde_cut),
            ("text/plain;charset=utf-8", &self.text),
            ("UTF8_STRING", &self.text),
            ("text/plain", &self.text),
        ];
        forms.into_iter().map(|(name, bytes)| (name.to_owned(), bytes.clone())).collect()
    }
}

pub(crate) fn copy_files_to_clipboard(paths: &[PathBuf], cut: bool) -> io::Result<()> {
    if paths.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "no files to put on the clipboard"));
    }
    let paths = paths.iter().map(std::path::absolute).collect::<io::Result<Vec<_>>>()?;
    let files = ClipboardFiles { paths, cut };
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    *own() = Some(Own { files: files.clone(), generation });
    changed();
    // Other programs get them from the X server, where there is one.
    let (ready, started) = mpsc::channel();
    if std::thread::Builder::new().name("clipboard".into()).spawn(move || serve(files, generation, ready)).is_ok() {
        let _ = started.recv_timeout(ANSWER);
    }
    Ok(())
}

/// Holds the clipboard for `files` and answers the programs that paste,
/// until another program takes the clipboard over.
fn serve(files: ClipboardFiles, generation: u64, ready: mpsc::Sender<()>) {
    let offer = Offer::new(&files);
    match take_clipboard() {
        Ok((x, time)) => {
            let _ = ready.send(());
            loop {
                match x.conn.wait_for_event() {
                    Ok(Event::SelectionRequest(request)) => {
                        if answer(&x, &offer, time, request).is_err() {
                            break;
                        }
                    }
                    Ok(Event::SelectionClear(clear)) if clear.selection == x.atoms.clipboard => break,
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        }
        // No X server: the compositor's data control, where it has one.
        Err(_) => {
            let ready = || {
                let _ = ready.send(());
            };
            if data_control::serve(offer.forms(), ready).is_err() {
                // Neither: they stay on this process's own clipboard.
                return;
            }
        }
    }
    // Gone from the clipboard – unless something newer is there already.
    let mut own = own();
    if own.as_ref().is_some_and(|own| own.generation == generation) {
        *own = None;
        changed();
    }
}

fn take_clipboard() -> io::Result<(X, u32)> {
    let x = X::connect()?;
    let time = x.server_time()?;
    x.conn.set_selection_owner(x.window, x.atoms.clipboard, time).map_err(x11)?;
    let owner = x.conn.get_selection_owner(x.atoms.clipboard).map_err(x11)?.reply().map_err(x11)?.owner;
    if owner != x.window {
        return Err(io::Error::other("the X server did not hand over the clipboard"));
    }
    Ok((x, time))
}

/// Puts the form asked for on the asking window and tells it (ICCCM).
fn answer(x: &X, offer: &Offer, time: u32, request: SelectionRequestEvent) -> io::Result<()> {
    let a = &x.atoms;
    // Very old programs name no property: the target's name is it.
    let property = if request.property == x11rb::NONE { request.target } else { request.property };
    let (window, target) = (request.requestor, request.target);
    let text = |bytes: &[u8]| x.conn.change_property8(PropMode::REPLACE, window, property, target, bytes).map(drop);
    let written = if target == a.targets {
        let offered = [a.targets, a.timestamp, a.gnome, a.uri_list, a.kde_cut, a.utf8_string, a.text_utf8];
        x.conn.change_property32(PropMode::REPLACE, window, property, AtomEnum::ATOM, &offered).map(drop).map(|()| true)
    } else if target == a.timestamp {
        x.conn.change_property32(PropMode::REPLACE, window, property, AtomEnum::INTEGER, &[time]).map(drop).map(|()| true)
    } else if target == a.gnome {
        text(&offer.gnome).map(|()| true)
    } else if target == a.uri_list {
        text(&offer.uri_list).map(|()| true)
    } else if target == a.kde_cut {
        text(&offer.kde_cut).map(|()| true)
    } else if target == a.utf8_string || target == a.text_utf8 {
        text(&offer.text).map(|()| true)
    } else {
        Ok(false)
    }
    .map_err(x11)?;
    let notify = SelectionNotifyEvent {
        response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: request.time,
        requestor: window,
        selection: request.selection,
        target,
        property: if written { property } else { x11rb::NONE },
    };
    x.conn.send_event(false, window, EventMask::NO_EVENT, notify).map_err(x11)?;
    x.conn.flush().map_err(x11)
}

// ----------------------------------------------------------------------------
// Reading

pub(crate) fn files_from_clipboard() -> Option<ClipboardFiles> {
    if let Some(own) = own().as_ref() {
        return Some(own.files.clone());
    }
    let (cut, uris) = match X::connect() {
        Ok(x) => {
            if !x.has_owner().ok()? {
                return None;
            }
            let targets = x.targets().ok()?;
            let a = &x.atoms;
            let known = [(freedesktop::GNOME_COPIED_FILES, a.gnome), (freedesktop::URI_LIST, a.uri_list), (freedesktop::KDE_CUT_SELECTION, a.kde_cut)];
            let offers: Vec<String> = known.iter().filter(|(_, atom)| targets.contains(atom)).map(|(name, _)| name.to_string()).collect();
            let atom = |form: &str| known.iter().find(|(name, _)| *name == form).map(|(_, atom)| *atom);
            freedesktop::clipboard_uris(&offers, |form| x.convert(atom(form)?, LIST_LIMIT).ok().flatten())?
        }
        // No X server: the compositor's data control, where it has one.
        Err(_) => data_control::uris(LIST_LIMIT).ok()??,
    };
    // Only files on this computer (not `trash:///`, `sftp://` …).
    let paths: Vec<PathBuf> =
        uris.iter().filter_map(|uri| freedesktop::path_of_uri(uri)).map(|bytes| PathBuf::from(OsString::from_vec(bytes))).collect();
    (!paths.is_empty()).then_some(ClipboardFiles { paths, cut })
}

/// Counts changes of the clipboard: this process's own, and – told by the
/// X server (XFixes) – those of every other program.
pub(crate) fn clipboard_sequence() -> u32 {
    static WATCH: Once = Once::new();
    WATCH.call_once(|| {
        let _ = std::thread::Builder::new().name("clipboard-watch".into()).spawn(|| {
            let _ = watch();
        });
    });
    SEQUENCE.load(Ordering::Relaxed)
}

fn watch() -> io::Result<()> {
    let Ok(x) = X::connect() else { return data_control::watch(&changed) };
    x.conn.xfixes_query_version(5, 0).map_err(x11)?.reply().map_err(x11)?;
    let changes = SelectionEventMask::SET_SELECTION_OWNER | SelectionEventMask::SELECTION_WINDOW_DESTROY | SelectionEventMask::SELECTION_CLIENT_CLOSE;
    x.conn.xfixes_select_selection_input(x.window, x.atoms.clipboard, changes).map_err(x11)?;
    x.conn.flush().map_err(x11)?;
    loop {
        if let Event::XfixesSelectionNotify(_) = x.conn.wait_for_event().map_err(x11)? {
            changed();
        }
    }
}

pub(crate) fn clipboard_formats() -> io::Result<Vec<ClipboardFormat>> {
    let Ok(x) = X::connect() else {
        let formats = data_control::formats()?;
        return Ok(formats.into_iter().map(|(id, name)| ClipboardFormat { id, name, size: None }).collect());
    };
    if !x.has_owner()? {
        return Ok(Vec::new());
    }
    let targets: Vec<Atom> = x.targets()?.into_iter().filter(|t| !x.atoms.meta.contains(t)).collect();
    let cookies = targets.iter().map(|&atom| x.conn.get_atom_name(atom)).collect::<Result<Vec<_>, _>>().map_err(x11)?;
    targets
        .iter()
        .zip(cookies)
        .map(|(&id, cookie)| {
            let name = cookie.reply().map_err(x11)?.name;
            // Its size would mean fetching it: left open.
            Ok(ClipboardFormat { id, name: String::from_utf8_lossy(&name).into_owned(), size: None })
        })
        .collect()
}

pub(crate) fn clipboard_data(format: u32, limit: usize) -> io::Result<Vec<u8>> {
    let data = match X::connect() {
        Ok(x) => x.convert(format, limit)?,
        Err(_) => data_control::data(format, limit)?,
    };
    data.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the clipboard no longer holds this form"))
}

pub(crate) fn clear_file_clipboard() -> io::Result<bool> {
    let ours = own().take().is_some();
    if !ours && files_from_clipboard().is_none() {
        return Ok(false);
    }
    changed();
    match X::connect() {
        Ok(x) => x.clear()?,
        // Without data control there is only our own, emptied above.
        Err(_) => drop(data_control::clear()),
    }
    Ok(true)
}
