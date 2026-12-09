//! The clipboard of a Wayland desktop with no X server to go through
//! (`DISPLAY` unset, no XWayland): the compositor's data control –
//! `ext-data-control-v1`, else `wlr-data-control-unstable-v1` – lets a
//! program put files on the clipboard and read it without a window of its
//! own, as clipboard managers do. KDE Plasma, Sway, Hyprland and the other
//! wlroots desktops offer it; GNOME does not, but starts XWayland for any
//! program that asks for an X server, so `clipboard.rs` reaches it there.
//!
//! Each call opens a connection of its own (gpui's is gpui's); the one
//! that holds the clipboard keeps it, on its thread, until another program
//! takes the clipboard over.

use std::fs::File;
use std::io::{self, Read as _, Write as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use wayland_client::Connection;

use crate::freedesktop;

/// How long the program holding the clipboard may stay silent while it
/// hands it over.
const ANSWER: Duration = Duration::from_secs(2);

/// What is put on the clipboard: each form by name, with its bytes.
pub(super) type Forms = Vec<(String, Vec<u8>)>;

/// The same for both protocols: their requests and events are alike.
macro_rules! data_control {
    () => {
        use std::sync::Arc;

        use wayland_client::globals::{GlobalListContents, registry_queue_init};
        use wayland_client::protocol::wl_registry::{self, WlRegistry};
        use wayland_client::protocol::wl_seat::{self, WlSeat};
        use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};

        use super::Forms;

        /// A connection with the compositor's data control, for the first
        /// seat.
        pub(super) struct Session {
            conn: Connection,
            queue: EventQueue<State>,
            qh: QueueHandle<State>,
            manager: Manager,
            device: Device,
            state: State,
        }

        #[derive(Default)]
        pub(super) struct State {
            /// The offers there are, with the forms each offers.
            offers: Vec<(Offer, Vec<String>)>,
            /// The clipboard's offer (`None`: it is empty).
            selection: Option<Offer>,
            /// How often the clipboard changed.
            changes: u64,
            /// What this program put on it.
            served: Arc<Forms>,
            cancelled: bool,
            finished: bool,
        }

        impl Session {
            /// `None` where the compositor does not offer this protocol.
            pub(super) fn open() -> io::Result<Option<Self>> {
                let conn = super::connect()?;
                let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(io::Error::other)?;
                let qh = queue.handle();
                let Ok(manager) = globals.bind::<Manager, _, _>(&qh, VERSIONS, ()) else { return Ok(None) };
                let seat = globals.bind::<WlSeat, _, _>(&qh, 1..=1, ()).map_err(io::Error::other)?;
                let device = manager.get_data_device(&seat, &qh, ());
                let mut state = State::default();
                // What the clipboard holds is told at once.
                queue.roundtrip(&mut state).map_err(io::Error::other)?;
                Ok(Some(Self { conn, queue, qh, manager, device, state }))
            }

            /// The forms the clipboard offers.
            pub(super) fn offers(&self) -> Vec<String> {
                let Some(selection) = &self.state.selection else { return Vec::new() };
                self.state.offers.iter().find(|(offer, _)| offer == selection).map(|(_, forms)| forms.clone()).unwrap_or_default()
            }

            /// The clipboard as `form`, at most `limit` bytes; `None`
            /// where it does not offer that.
            pub(super) fn fetch(&mut self, form: &str, limit: usize) -> io::Result<Option<Vec<u8>>> {
                let Some(selection) = self.state.selection.clone() else { return Ok(None) };
                if !self.offers().iter().any(|offer| offer == form) {
                    return Ok(None);
                }
                let (read, write) = super::pipe()?;
                selection.receive(form.to_owned(), std::os::fd::AsFd::as_fd(&write));
                self.conn.flush().map_err(io::Error::other)?;
                // Ours closed: the end comes when the other program's is.
                drop(write);
                super::read_all(read, limit).map(Some)
            }

            /// Puts `forms` on the clipboard (`ready` once they are) and
            /// hands them out until another program takes it over.
            pub(super) fn serve(mut self, forms: Forms, ready: impl FnOnce()) -> io::Result<()> {
                let source = self.manager.create_data_source(&self.qh, ());
                for (form, _) in &forms {
                    source.offer(form.clone());
                }
                self.state.served = Arc::new(forms);
                self.device.set_selection(Some(&source));
                self.queue.roundtrip(&mut self.state).map_err(io::Error::other)?;
                ready();
                while !self.state.cancelled && !self.state.finished {
                    self.queue.blocking_dispatch(&mut self.state).map_err(io::Error::other)?;
                }
                source.destroy();
                let _ = self.conn.flush();
                Ok(())
            }

            /// Calls `changed` whenever the clipboard changes.
            pub(super) fn watch(mut self, changed: &dyn Fn()) -> io::Result<()> {
                let mut seen = self.state.changes;
                while !self.state.finished {
                    self.queue.blocking_dispatch(&mut self.state).map_err(io::Error::other)?;
                    if self.state.changes != seen {
                        seen = self.state.changes;
                        changed();
                    }
                }
                Ok(())
            }

            /// Empties the clipboard.
            pub(super) fn clear(mut self) -> io::Result<()> {
                self.device.set_selection(None);
                self.queue.roundtrip(&mut self.state).map(drop).map_err(io::Error::other)
            }
        }

        impl Dispatch<WlRegistry, GlobalListContents> for State {
            fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
        }

        impl Dispatch<WlSeat, ()> for State {
            fn event(_: &mut Self, _: &WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }

        impl Dispatch<Manager, ()> for State {
            fn event(_: &mut Self, _: &Manager, _: manager::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }

        impl Dispatch<Device, ()> for State {
            fn event(state: &mut Self, _: &Device, event: device::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
                match event {
                    device::Event::DataOffer { id } => state.offers.push((id, Vec::new())),
                    device::Event::Selection { id } => {
                        // The offers before are done with.
                        state.offers.retain(|(offer, _)| {
                            let keep = id.as_ref() == Some(offer);
                            if !keep {
                                offer.destroy();
                            }
                            keep
                        });
                        state.selection = id;
                        state.changes += 1;
                    }
                    // The other selection (pasted with the middle button)
                    // is not this one's.
                    device::Event::PrimarySelection { id: Some(id) } => state.offers.retain(|(offer, _)| {
                        let gone = *offer == id;
                        if gone {
                            offer.destroy();
                        }
                        !gone
                    }),
                    device::Event::Finished => state.finished = true,
                    _ => {}
                }
            }

            wayland_client::event_created_child!(State, Device, [device::EVT_DATA_OFFER_OPCODE => (Offer, ())]);
        }

        impl Dispatch<Offer, ()> for State {
            fn event(state: &mut Self, proxy: &Offer, event: offer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
                if let offer::Event::Offer { mime_type } = event
                    && let Some((_, forms)) = state.offers.iter_mut().find(|(offer, _)| offer == proxy)
                {
                    forms.push(mime_type);
                }
            }
        }

        impl Dispatch<Source, ()> for State {
            fn event(state: &mut Self, _: &Source, event: source::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
                match event {
                    source::Event::Send { mime_type, fd } => super::hand_over(&state.served, mime_type, fd),
                    source::Event::Cancelled => state.cancelled = true,
                    _ => {}
                }
            }
        }
    };
}

/// `ext-data-control-v1`, the standard one.
mod ext {
    use std::io;

    use wayland_protocols::ext::data_control::v1::client::{
        ext_data_control_device_v1::{self as device, ExtDataControlDeviceV1 as Device},
        ext_data_control_manager_v1::{self as manager, ExtDataControlManagerV1 as Manager},
        ext_data_control_offer_v1::{self as offer, ExtDataControlOfferV1 as Offer},
        ext_data_control_source_v1::{self as source, ExtDataControlSourceV1 as Source},
    };

    const VERSIONS: std::ops::RangeInclusive<u32> = 1..=1;

    data_control!();
}

/// `wlr-data-control-unstable-v1`, which came first (and still is all
/// some compositors have).
mod wlr {
    use std::io;

    use wayland_protocols_wlr::data_control::v1::client::{
        zwlr_data_control_device_v1::{self as device, ZwlrDataControlDeviceV1 as Device},
        zwlr_data_control_manager_v1::{self as manager, ZwlrDataControlManagerV1 as Manager},
        zwlr_data_control_offer_v1::{self as offer, ZwlrDataControlOfferV1 as Offer},
        zwlr_data_control_source_v1::{self as source, ZwlrDataControlSourceV1 as Source},
    };

    const VERSIONS: std::ops::RangeInclusive<u32> = 1..=2;

    data_control!();
}

/// A session in whichever protocol the compositor has.
enum Session {
    Ext(ext::Session),
    Wlr(wlr::Session),
}

/// `$call` on the session of either protocol, as `$session`.
macro_rules! either {
    ($open:expr, $session:ident => $call:expr) => {
        match $open {
            Session::Ext($session) => $call,
            Session::Wlr($session) => $call,
        }
    };
}

impl Session {
    fn open() -> io::Result<Self> {
        if let Some(session) = ext::Session::open()? {
            return Ok(Self::Ext(session));
        }
        wlr::Session::open()?.map(Self::Wlr).ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "the Wayland compositor has no data control"))
    }
}

/// Puts `forms` on the clipboard and hands them out until another program
/// takes it over; `ready` once they are there. An error without a Wayland
/// display or data control.
pub(super) fn serve(forms: Forms, ready: impl FnOnce()) -> io::Result<()> {
    either!(Session::open()?, session => session.serve(forms, ready))
}

/// The files on the clipboard (see [`freedesktop::clipboard_uris`]).
pub(super) fn uris(limit: usize) -> io::Result<Option<(bool, Vec<String>)>> {
    either!(Session::open()?, session => {
        let mut session = session;
        let offers = session.offers();
        Ok(freedesktop::clipboard_uris(&offers, |form| session.fetch(form, limit).ok().flatten()))
    })
}

/// Calls `changed` whenever the clipboard changes; returns only on an
/// error, or when the compositor ends the data control.
pub(super) fn watch(changed: &dyn Fn()) -> io::Result<()> {
    either!(Session::open()?, session => session.watch(changed))
}

/// Empties the clipboard.
pub(super) fn clear() -> io::Result<()> {
    either!(Session::open()?, session => session.clear())
}

/// Numbers for the forms' names, which Wayland does not give (X11's are
/// its atoms): what [`formats`] lists, [`data`] takes.
static NAMES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn number(name: &str) -> u32 {
    let mut names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    let at = names.iter().position(|known| known == name).unwrap_or_else(|| {
        names.push(name.to_owned());
        names.len() - 1
    });
    u32::try_from(at + 1).unwrap_or(u32::MAX)
}

/// The forms on the clipboard, numbered.
pub(super) fn formats() -> io::Result<Vec<(u32, String)>> {
    let offers = either!(Session::open()?, session => session.offers());
    Ok(offers.into_iter().map(|name| (number(&name), name)).collect())
}

/// The clipboard as the form numbered `id`, at most `limit` bytes.
pub(super) fn data(id: u32, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let name = usize::try_from(id).ok().and_then(|id| id.checked_sub(1)).and_then(|at| NAMES.lock().unwrap_or_else(PoisonError::into_inner).get(at).cloned());
    let Some(name) = name else { return Ok(None) };
    either!(Session::open()?, session => {
        let mut session = session;
        session.fetch(&name, limit)
    })
}

/// A connection of its own to the display gpui uses (`WAYLAND_DISPLAY`,
/// in `XDG_RUNTIME_DIR` unless a whole path).
fn connect() -> io::Result<Connection> {
    let display = std::env::var_os("WAYLAND_DISPLAY").filter(|name| !name.is_empty());
    let mut socket = PathBuf::from(display.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no Wayland display"))?);
    if !socket.is_absolute() {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty());
        socket = PathBuf::from(runtime.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no XDG_RUNTIME_DIR"))?).join(socket);
    }
    Connection::from_socket(UnixStream::connect(socket)?).map_err(io::Error::other)
}

/// A pipe: the end to read, the end to write.
fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: pipe2 writes two descriptors into the array it is given.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both are new descriptors of this process, owned by nothing else.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// What comes through `fd` until its other end closes, at most `limit`
/// bytes; an error if nothing comes for [`ANSWER`].
fn read_all(fd: OwnedFd, limit: usize) -> io::Result<Vec<u8>> {
    let mut file = File::from(fd);
    let (mut bytes, mut chunk) = (Vec::new(), vec![0; 64 << 10]);
    let mut until = Instant::now() + ANSWER;
    while bytes.len() < limit {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "the program holding the clipboard did not hand it over"));
        }
        let mut poll = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let wait = i32::try_from(left.as_millis()).unwrap_or(i32::MAX).max(1);
        // SAFETY: one pollfd, alive for the call.
        match unsafe { libc::poll(&mut poll, 1, wait) } {
            -1 => {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
            0 => {}
            _ => {
                let read = file.read(&mut chunk)?;
                if read == 0 {
                    break;
                }
                bytes.extend_from_slice(&chunk[..read]);
                until = Instant::now() + ANSWER;
            }
        }
    }
    bytes.truncate(limit);
    Ok(bytes)
}

/// Writes the form `form` of what is `served` to who pastes, on a thread
/// of its own: one that reads slowly – or never – holds up nothing else.
fn hand_over(served: &Arc<Forms>, form: String, fd: OwnedFd) {
    let served = Arc::clone(served);
    let _ = std::thread::Builder::new().name("clipboard-send".into()).spawn(move || {
        if let Some((_, bytes)) = served.iter().find(|(name, _)| *name == form) {
            let _ = File::from(fd).write_all(bytes);
        }
    });
}
