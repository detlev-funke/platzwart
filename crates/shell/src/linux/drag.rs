//! Dragging files out to other programs under X11 (XDND, see
//! [`crate::xdnd`]): a window of our own (never shown) owns the drag's
//! selection, follows the pointer – asked every few milliseconds, as the
//! window dragged from holds the pointer's grab – and tells the window
//! under it what comes; on the drop it hands over the files as
//! `text/uri-list` (and the paths as text). Beside the pointer goes a
//! picture of the files (see [`crate::drag_picture`]), in a window of its
//! own that never takes the pointer.
//!
//! Under Wayland gpui does this itself (`external_drag_payload`); this is
//! only for an X11 session.

use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClientMessageEvent, ClipOrdering, Colormap, ColormapAlloc, ConfigureWindowAux, ConnectionExt as _,
    CreateGCAux, CreateWindowAux, EventMask, ImageFormat, ImageOrder, KeyButMask, PropMode, Rectangle, SelectionNotifyEvent,
    SelectionRequestEvent, StackMode, VisualClass, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::xdnd::{self, Action, Drag, Message, Screen, Target};
use crate::{drag_picture, freedesktop};

/// How often the pointer is asked where it is.
const TICK: Duration = Duration::from_millis(10);
/// How far right of and below the pointer the picture of the files is.
const BESIDE: i32 = 16;
/// How large the files' icons are in it.
const ICONS: u32 = 64;
/// How long a target may take to answer a position, once the button is let go.
const LAST_ANSWER: Duration = Duration::from_secs(1);
/// How long the files are held out for the target after the drop.
const HANDING_OVER: Duration = Duration::from_secs(60);
/// The keysym of Esc.
const ESCAPE: u32 = 0xFF1B;

/// One drag at a time.
static DRAGGING: AtomicBool = AtomicBool::new(false);

fn x11<E: std::error::Error + Send + Sync + 'static>(err: E) -> io::Error {
    io::Error::other(err)
}

struct Atoms {
    selection: Atom,
    aware: Atom,
    proxy: Atom,
    type_list: Atom,
    status: Atom,
    finished: Atom,
    targets: Atom,
    timestamp: Atom,
    uri_list: Atom,
    utf8_string: Atom,
    text_utf8: Atom,
    property: Atom,
    window_type: Atom,
    window_type_dnd: Atom,
    messages: xdnd::Atoms,
}

/// The X server as the drag sees it.
struct X {
    conn: RustConnection,
    screen: usize,
    root: Window,
    window: Window,
    atoms: Atoms,
}

/// The window with the picture of the files, and what it needs.
struct Picture {
    window: Window,
    colormap: Colormap,
    shown: bool,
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
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(x11)?;
        let names = [
            "XdndSelection",
            "XdndAware",
            "XdndProxy",
            "XdndTypeList",
            "XdndStatus",
            "XdndFinished",
            "TARGETS",
            "TIMESTAMP",
            freedesktop::URI_LIST,
            "UTF8_STRING",
            "text/plain;charset=utf-8",
            "PLATZWART_DRAG",
            "_NET_WM_WINDOW_TYPE",
            "_NET_WM_WINDOW_TYPE_DND",
            "XdndEnter",
            "XdndPosition",
            "XdndLeave",
            "XdndDrop",
            "XdndActionCopy",
            "XdndActionMove",
            "XdndActionLink",
        ];
        let cookies = names.iter().map(|name| conn.intern_atom(false, name.as_bytes())).collect::<Result<Vec<_>, _>>().map_err(x11)?;
        let atoms: Vec<Atom> = cookies.into_iter().map(|cookie| cookie.reply().map(|r| r.atom)).collect::<Result<_, _>>().map_err(x11)?;
        let [
            selection,
            aware,
            proxy,
            type_list,
            status,
            finished,
            targets,
            timestamp,
            uri_list,
            utf8_string,
            text_utf8,
            property,
            window_type,
            window_type_dnd,
            enter,
            position,
            leave,
            drop,
            copy,
            move_,
            link,
        ] = atoms[..]
        else {
            unreachable!("an atom for each name")
        };
        let messages = xdnd::Atoms { enter, position, leave, drop, copy, move_, link };
        let atoms = Atoms {
            selection,
            aware,
            proxy,
            type_list,
            status,
            finished,
            targets,
            timestamp,
            uri_list,
            utf8_string,
            text_utf8,
            property,
            window_type,
            window_type_dnd,
            messages,
        };
        Ok(Self { conn, screen, root, window, atoms })
    }

    /// The window with the picture of `paths` (not shown yet): of depth 32,
    /// see-through where a compositor draws the screen, else cut to the
    /// shape of the icons. `None` where the server has no such depth or
    /// there is no icon.
    fn picture(&self, paths: &[PathBuf]) -> io::Result<Option<Picture>> {
        let icons: Vec<crate::Icon> = paths.iter().take(3).filter_map(|path| super::thumbnail(path, ICONS, false)).collect();
        let Some(picture) = drag_picture::picture(&icons, paths.len()) else { return Ok(None) };
        let conn = &self.conn;
        let setup = conn.setup();
        let depths = setup.roots.get(self.screen).map(|screen| screen.allowed_depths.as_slice()).unwrap_or_default();
        let visual = depths.iter().filter(|depth| depth.depth == 32).flat_map(|depth| &depth.visuals).find(|v| v.class == VisualClass::TRUE_COLOR);
        let Some(visual) = visual.map(|v| v.visual_id) else { return Ok(None) };
        let compositor = conn.intern_atom(false, format!("_NET_WM_CM_S{}", self.screen).as_bytes()).map_err(x11)?.reply().map_err(x11)?.atom;
        let composited = conn.get_selection_owner(compositor).map_err(x11)?.reply().map_err(x11)?.owner != x11rb::NONE;
        let mut picture = if composited { picture } else { picture.opaque() };
        let shape: Option<Vec<Rectangle>> = (!composited).then(|| {
            let runs = picture.opaque_runs().into_iter();
            runs.map(|(x, y, width)| Rectangle { x: x as i16, y: y as i16, width, height: 1 }).collect()
        });
        if setup.image_byte_order == ImageOrder::MSB_FIRST {
            picture.bgra.as_chunks_mut::<4>().0.iter_mut().for_each(|pixel| pixel.reverse());
        }
        let (width, height) = (picture.width, picture.height);
        let colormap = conn.generate_id().map_err(x11)?;
        conn.create_colormap(ColormapAlloc::NONE, colormap, self.root, visual).map_err(x11)?;
        let pixmap = conn.generate_id().map_err(x11)?;
        conn.create_pixmap(32, pixmap, self.root, width, height).map_err(x11)?;
        let gc = conn.generate_id().map_err(x11)?;
        conn.create_gc(gc, pixmap, &CreateGCAux::new()).map_err(x11)?;
        conn.put_image(ImageFormat::Z_PIXMAP, pixmap, gc, width, height, 0, 0, 0, 32, &picture.bgra).map_err(x11)?;
        conn.free_gc(gc).map_err(x11)?;
        let window = conn.generate_id().map_err(x11)?;
        // The picture is the window's background: the server draws it.
        let aux = CreateWindowAux::new().background_pixmap(pixmap).border_pixel(0).colormap(colormap).override_redirect(1).save_under(1);
        conn.create_window(32, window, self.root, 0, 0, width, height, 0, WindowClass::INPUT_OUTPUT, visual, &aux).map_err(x11)?;
        conn.free_pixmap(pixmap).map_err(x11)?;
        conn.change_property32(PropMode::REPLACE, window, self.atoms.window_type, AtomEnum::ATOM, &[self.atoms.window_type_dnd]).map_err(x11)?;
        // It never takes the pointer, so it is never the target; a server
        // without the shape extension still has the picture's distance.
        let _ = conn.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, window, 0, 0, &[]);
        if let Some(shape) = shape {
            let _ = conn.shape_rectangles(SO::SET, SK::BOUNDING, ClipOrdering::YX_SORTED, window, 0, 0, &shape);
        }
        Ok(Some(Picture { window, colormap, shown: false }))
    }

    /// Puts the picture beside the pointer at `x`, `y`.
    fn move_picture(&self, picture: &mut Picture, x: i16, y: i16) -> io::Result<()> {
        let at = ConfigureWindowAux::new().x(i32::from(x) + BESIDE).y(i32::from(y) + BESIDE).stack_mode(StackMode::ABOVE);
        self.conn.configure_window(picture.window, &at).map_err(x11)?;
        if !picture.shown {
            self.conn.map_window(picture.window).map_err(x11)?;
            picture.shown = true;
        }
        Ok(())
    }

    fn drop_picture(&self, picture: Option<Picture>) -> io::Result<()> {
        if let Some(picture) = picture {
            self.conn.destroy_window(picture.window).map_err(x11)?;
            self.conn.free_colormap(picture.colormap).map_err(x11)?;
        }
        Ok(())
    }

    /// The X server's time now: a property changed on our window carries it.
    fn server_time(&self) -> io::Result<u32> {
        let (window, property) = (self.window, self.atoms.property);
        self.conn.change_property8(PropMode::APPEND, window, property, AtomEnum::STRING, &[]).map_err(x11)?;
        self.conn.flush().map_err(x11)?;
        let until = Instant::now() + LAST_ANSWER;
        while Instant::now() < until {
            match self.conn.poll_for_event().map_err(x11)? {
                Some(Event::PropertyNotify(e)) if e.window == window && e.atom == property => return Ok(e.time),
                Some(_) => {}
                None => std::thread::sleep(Duration::from_millis(2)),
            }
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "the X server did not answer"))
    }

    /// A 32-bit value of `window`'s property, if it has one (a window gone
    /// meanwhile has none).
    fn property32(&self, window: Window, property: Atom) -> Option<u32> {
        let reply = self.conn.get_property(false, window, property, AtomEnum::ANY, 0, 1).ok()?.reply().ok()?;
        reply.value32()?.next()
    }

    /// The keycodes of Esc.
    fn escape_keys(&self) -> io::Result<Vec<u8>> {
        let setup = self.conn.setup();
        let (first, last) = (setup.min_keycode, setup.max_keycode);
        let map = self.conn.get_keyboard_mapping(first, last - first + 1).map_err(x11)?.reply().map_err(x11)?;
        let per = usize::from(map.keysyms_per_keycode.max(1));
        Ok(map.keysyms.chunks(per).zip(first..=last).filter(|(syms, _)| syms.contains(&ESCAPE)).map(|(_, code)| code).collect())
    }

    fn send(&self, message: &Message, types: &[Atom]) -> io::Result<()> {
        let (to, window, kind, data) = xdnd::encode(message, self.window, types, &self.atoms.messages);
        let event = ClientMessageEvent::new(32, window, kind, data);
        self.conn.send_event(false, to, EventMask::NO_EVENT, event).map_err(x11)?;
        Ok(())
    }
}

impl Screen for X {
    fn child_at(&self, window: u32, x: i16, y: i16) -> Option<u32> {
        let reply = self.conn.translate_coordinates(self.root, window, x, y).ok()?.reply().ok()?;
        (reply.child != x11rb::NONE).then_some(reply.child)
    }

    fn aware(&self, window: u32) -> Option<u32> {
        self.property32(window, self.atoms.aware)
    }

    fn proxy(&self, window: u32) -> Option<u32> {
        self.property32(window, self.atoms.proxy).filter(|&p| p != x11rb::NONE)
    }
}

/// The files in the forms offered.
struct Offer {
    uri_list: Vec<u8>,
    text: Vec<u8>,
}

pub(crate) fn drag_out(paths: &[PathBuf], _window: isize) -> io::Result<bool> {
    if paths.is_empty() {
        return Ok(false);
    }
    if DRAGGING.swap(true, Ordering::AcqRel) {
        return Err(io::Error::new(io::ErrorKind::ResourceBusy, "a drag is on its way already"));
    }
    let result = drag(paths);
    DRAGGING.store(false, Ordering::Release);
    result
}

fn drag(paths: &[PathBuf]) -> io::Result<bool> {
    let paths = paths.iter().map(std::path::absolute).collect::<io::Result<Vec<_>>>()?;
    let uris: Vec<String> = paths.iter().map(|path| freedesktop::file_uri(path.as_os_str().as_bytes())).collect();
    let offer = Offer {
        uri_list: freedesktop::uri_list(&uris).into_bytes(),
        text: paths.iter().map(|path| path.as_os_str().as_bytes()).collect::<Vec<_>>().join(&b'\n'),
    };
    let x = X::connect()?;
    let a = &x.atoms;
    let types = [a.uri_list, a.utf8_string, a.text_utf8];
    x.conn.change_property32(PropMode::REPLACE, x.window, a.type_list, AtomEnum::ATOM, &types).map_err(x11)?;
    let start = x.server_time()?;
    x.conn.set_selection_owner(x.window, a.selection, start).map_err(x11)?;
    if x.conn.get_selection_owner(a.selection).map_err(x11)?.reply().map_err(x11)?.owner != x.window {
        return Err(io::Error::other("the X server did not hand over the drag's selection"));
    }
    let escape = x.escape_keys()?;
    // Without a picture, the drag goes on all the same.
    let mut picture = x.picture(&paths).unwrap_or(None);
    let began = Instant::now();
    // The X server's time, counted on from the start (it counts milliseconds).
    let now = || start.wrapping_add(began.elapsed().as_millis() as u32);

    let mut drag = Drag::default();
    let mut last: Option<(i16, i16, KeyButMask)> = None;
    let mut target: Option<Target> = None;
    loop {
        for message in answers(&x, &mut drag, &offer, start)? {
            x.send(&message, &types)?;
        }
        let pointer = x.conn.query_pointer(x.root).map_err(x11)?.reply().map_err(x11)?;
        let keys = x.conn.query_keymap().map_err(x11)?.reply().map_err(x11)?.keys;
        if escape.iter().any(|&code| keys[usize::from(code / 8)] & (1 << (code % 8)) != 0) {
            if let Some(message) = drag.cancel() {
                x.send(&message, &types)?;
            }
            x.drop_picture(picture)?;
            x.conn.flush().map_err(x11)?;
            return Ok(false);
        }
        if !pointer.mask.contains(KeyButMask::BUTTON1) {
            break;
        }
        let (px, py, mask) = (pointer.root_x, pointer.root_y, pointer.mask);
        if last.is_none_or(|(lx, ly, _)| (lx, ly) != (px, py)) {
            if let Some(picture) = &mut picture {
                x.move_picture(picture, px, py)?;
            }
            target = xdnd::target_at(&x, x.root, px, py);
        }
        if last != Some((px, py, mask)) {
            last = Some((px, py, mask));
            let action = Action::from_keys(
                mask.contains(KeyButMask::SHIFT),
                mask.contains(KeyButMask::CONTROL),
                mask.contains(KeyButMask::MOD1),
            );
            for message in drag.pointer(target, px, py, now(), action) {
                x.send(&message, &types)?;
            }
        }
        x.conn.flush().map_err(x11)?;
        std::thread::sleep(TICK);
    }

    // Let go: the picture goes, the answer to the last position comes
    // first, then drop or leave.
    x.drop_picture(picture)?;
    let until = Instant::now() + LAST_ANSWER;
    while drag.waiting() && Instant::now() < until {
        for message in answers(&x, &mut drag, &offer, start)? {
            x.send(&message, &types)?;
        }
        x.conn.flush().map_err(x11)?;
        std::thread::sleep(Duration::from_millis(2));
    }
    let (message, dropped) = drag.release(now());
    if let Some(message) = &message {
        x.send(message, &types)?;
    }
    x.conn.flush().map_err(x11)?;
    let Some(Message::Drop { target, .. }) = message.filter(|_| dropped) else { return Ok(false) };
    // The target fetches the files, then says it is done.
    let until = Instant::now() + HANDING_OVER;
    while Instant::now() < until {
        match x.conn.poll_for_event().map_err(x11)? {
            Some(Event::SelectionRequest(request)) => hand_over(&x, &offer, start, request)?,
            Some(Event::ClientMessage(message)) if message.type_ == a.finished => {
                let (from, worked) = xdnd::finished(message.data.as_data32(), target.version);
                if from == target.window {
                    return Ok(worked);
                }
            }
            Some(Event::SelectionClear(clear)) if clear.selection == a.selection => return Ok(true),
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    Ok(true)
}

/// What came in meanwhile: the targets' answers (with what to send on
/// them) and requests for the files.
fn answers(x: &X, drag: &mut Drag, offer: &Offer, time: u32) -> io::Result<Vec<Message>> {
    let mut out = Vec::new();
    while let Some(event) = x.conn.poll_for_event().map_err(x11)? {
        match event {
            Event::ClientMessage(message) if message.type_ == x.atoms.status => {
                let (from, accepts) = xdnd::status(message.data.as_data32());
                out.extend(drag.status(from, accepts));
            }
            // Some targets (gpui among them) fetch the files before the drop.
            Event::SelectionRequest(request) => hand_over(x, offer, time, request)?,
            _ => {}
        }
    }
    Ok(out)
}

/// Puts the form asked for on the asking window and tells it (ICCCM).
fn hand_over(x: &X, offer: &Offer, time: u32, request: SelectionRequestEvent) -> io::Result<()> {
    let a = &x.atoms;
    // Very old programs name no property: the target's name is it.
    let property = if request.property == x11rb::NONE { request.target } else { request.property };
    let (window, target) = (request.requestor, request.target);
    let text = |bytes: &[u8]| x.conn.change_property8(PropMode::REPLACE, window, property, target, bytes).map(drop).map(|()| true);
    let written = if request.selection != a.selection {
        Ok(false)
    } else if target == a.targets {
        let offered = [a.targets, a.timestamp, a.uri_list, a.utf8_string, a.text_utf8];
        x.conn.change_property32(PropMode::REPLACE, window, property, AtomEnum::ATOM, &offered).map(drop).map(|()| true)
    } else if target == a.timestamp {
        x.conn.change_property32(PropMode::REPLACE, window, property, AtomEnum::INTEGER, &[time]).map(drop).map(|()| true)
    } else if target == a.uri_list {
        text(&offer.uri_list)
    } else if target == a.utf8_string || target == a.text_utf8 {
        text(&offer.text)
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
