//! One Platzwart per user and session: a later start (Win+E, "Open folder"
//! when Platzwart replaces Explorer, a double click) forwards its folder to the
//! one running, which opens a window for it, and ends – the windows then
//! share one index. One with administrator rights stays on its own, and
//! forwards nothing.
//!
//! On Windows through a named pipe only this user can write to; on Linux
//! through a socket in the user's runtime folder (`$XDG_RUNTIME_DIR`, the
//! user's alone), one per display; elsewhere (macOS hands a running app
//! what it should open itself) nothing is handed over.

use std::path::{Path, PathBuf};

/// Given to the Platzwart started by "Restart now": the one before is
/// still ending, so it does not hand over, and serves once that is gone.
pub const RESTARTED: &str = "--restarted";

/// What a later start asks for: a window, on its folder if it gave one.
#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub folder: Option<PathBuf>,
}

/// Whether this Platzwart takes part: not with administrator rights (nor
/// when started for them by another Platzwart, see `crate::handover`).
pub fn applies(handed_over: bool) -> bool {
    !handed_over && !crate::shell::is_elevated()
}

/// Sends the request to the Platzwart running: true once it has it (this
/// one may end), false if none runs or it did not take it.
pub fn send_to_running(folder: Option<&Path>) -> bool {
    #[cfg(windows)]
    {
        windows::send_to_running(&windows::pipe_name(), folder)
    }
    #[cfg(target_os = "linux")]
    {
        linux::socket_path().is_some_and(|socket| linux::send_to_running(&socket, folder))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = folder;
        false
    }
}

/// Takes the requests of later starts; they come out of the receiver.
/// `None` if another Platzwart takes them already. After a restart it
/// waits until the one before is gone.
pub fn listen(restarted: bool) -> Option<async_channel::Receiver<Request>> {
    #[cfg(windows)]
    {
        windows::listen(windows::pipe_name(), restarted)
    }
    #[cfg(target_os = "linux")]
    {
        linux::listen(linux::socket_path()?, restarted)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = restarted;
        None
    }
}

/// The folders of `file://` URLs (what macOS hands over to open).
pub fn folders_of_urls(urls: &[String]) -> Vec<PathBuf> {
    urls.iter().filter_map(|url| url.strip_prefix("file://")).map(|path| path.strip_prefix("localhost").unwrap_or(path)).map(|path| PathBuf::from(percent_decoded(path))).collect()
}

/// `%20` and the like back to what they stand for.
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut ix = 0;
    while ix < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match (bytes[ix], bytes.get(ix + 1).copied().and_then(hex), bytes.get(ix + 2).copied().and_then(hex)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                ix += 3;
            }
            (b, ..) => {
                out.push(b);
                ix += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(windows)]
mod windows {
    use std::ffi::OsString;
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, FlushFileBuffers, PIPE_ACCESS_DUPLEX};
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
    };
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

    use super::Request;

    /// The longest folder taken (in UTF-16 units).
    const MAX_UNITS: u32 = 32 * 1024;

    /// Per user and session: another session of the same user has its own
    /// Platzwart.
    pub fn pipe_name() -> String {
        let mut session = 0;
        // SAFETY: a plain out-parameter.
        unsafe { ProcessIdToSessionId(std::process::id(), &mut session) };
        let user: String = std::env::var("USERNAME").unwrap_or_default().chars().filter(char::is_ascii_alphanumeric).collect();
        format!(r"\\.\pipe\Platzwart-{session}-{user}")
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    /// The request as sent: the number of UTF-16 units of the folder (0:
    /// none), then the units, little-endian.
    fn encode(folder: Option<&Path>) -> Vec<u8> {
        let units: Vec<u16> = folder.map(|f| f.as_os_str().encode_wide().collect()).unwrap_or_default();
        let mut bytes = (units.len() as u32).to_le_bytes().to_vec();
        bytes.extend(units.iter().flat_map(|u| u.to_le_bytes()));
        bytes
    }

    fn decode(pipe: &mut impl Read) -> Option<Request> {
        let mut count = [0u8; 4];
        pipe.read_exact(&mut count).ok()?;
        let count = u32::from_le_bytes(count);
        if count > MAX_UNITS {
            return None;
        }
        let mut bytes = vec![0u8; count as usize * 2];
        pipe.read_exact(&mut bytes).ok()?;
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
        let folder = (!units.is_empty()).then(|| PathBuf::from(OsString::from_wide(&units)));
        Some(Request { folder })
    }

    pub fn send_to_running(name: &str, folder: Option<&Path>) -> bool {
        // A folder given relative to where this one was started.
        let folder = folder.map(|f| std::path::absolute(f).unwrap_or_else(|_| f.to_path_buf()));
        // A few tries, about three seconds: one serving another start is quick.
        for _ in 0..6 {
            match std::fs::OpenOptions::new().read(true).write(true).open(name) {
                Ok(mut pipe) => {
                    // The window it opens may come to the front (this start
                    // came from the user, so it may pass that on).
                    let mut server = 0;
                    // SAFETY: the handle is the open pipe; a plain out-parameter.
                    if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut server) } != 0 {
                        // SAFETY: no pointers.
                        unsafe { AllowSetForegroundWindow(server) };
                    }
                    let mut taken = [0u8];
                    return pipe.write_all(&encode(folder.as_deref())).is_ok() && pipe.read_exact(&mut taken).is_ok() && taken[0] == 1;
                }
                // Another start is being served: wait for its turn.
                Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                    // SAFETY: a valid, zero-terminated name.
                    unsafe { WaitNamedPipeW(wide(name).as_ptr(), 500) };
                }
                // No Platzwart running.
                Err(_) => return false,
            }
        }
        false
    }

    /// The pipe – if no other Platzwart has it.
    fn create(name: &[u16]) -> HANDLE {
        // SAFETY: a valid, zero-terminated name; no security attributes
        // (the default: only this user, administrators and the system may
        // write).
        unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                64,
                64 * 1024,
                0,
                std::ptr::null(),
            )
        }
    }

    pub fn listen(name: String, restarted: bool) -> Option<async_channel::Receiver<Request>> {
        let name = wide(&name);
        let first = create(&name);
        if first == INVALID_HANDLE_VALUE && !restarted {
            return None;
        }
        // A handle may go to another thread.
        let first = first as usize;
        let (sender, receiver) = async_channel::unbounded();
        std::thread::Builder::new()
            .name("single instance".into())
            .spawn(move || {
                let mut handle = first as HANDLE;
                // Restarted: the Platzwart before holds the pipe until it ends.
                for _ in 0..60 {
                    if handle != INVALID_HANDLE_VALUE {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                    handle = create(&name);
                }
                if handle == INVALID_HANDLE_VALUE {
                    return;
                }
                // The one instance, used for one start after another; it
                // stays open until this Platzwart ends.
                // SAFETY: the pipe handle, owned from here on: closed when this
                // thread ends (then later starts find no Platzwart at once).
                let mut pipe = unsafe { File::from_raw_handle(handle) };
                loop {
                    // SAFETY: the pipe handle; no overlapped I/O.
                    let connected = unsafe { ConnectNamedPipe(handle, std::ptr::null_mut()) } != 0
                        || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
                    if connected && let Some(request) = decode(&mut pipe) {
                        let taken = sender.send_blocking(request).is_ok();
                        if pipe.write_all(&[u8::from(taken)]).is_ok() {
                            // Until the start has read it.
                            // SAFETY: the pipe handle.
                            unsafe { FlushFileBuffers(handle) };
                        }
                    }
                    // SAFETY: the pipe handle.
                    unsafe { DisconnectNamedPipe(handle) };
                    if sender.is_closed() {
                        return;
                    }
                    if !connected {
                        // Never in a tight loop.
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            })
            .ok()?;
        Some(receiver)
    }

    #[cfg(test)]
    mod tests {
        use super::{listen, send_to_running};
        use std::path::Path;

        fn name(test: &str) -> String {
            format!(r"\\.\pipe\Platzwart-test-{test}-{}", std::process::id())
        }

        /// A later start sends its folder over – one after another – and the
        /// one running gets it; without one running nothing is handed over.
        #[test]
        fn a_later_start_sends_its_folder_over() {
            let name = name("hand-over");
            assert!(!send_to_running(&name, None), "none running yet");
            let requests = listen(name.clone(), false).expect("serving");
            assert!(listen(name.clone(), false).is_none(), "only one serves");

            let folder = Path::new(r"C:\Fotos\Ürlaub 2024");
            assert!(send_to_running(&name, Some(folder)));
            assert_eq!(requests.recv_blocking().unwrap().folder.as_deref(), Some(folder));
            assert!(send_to_running(&name, None), "again, without a folder");
            assert_eq!(requests.recv_blocking().unwrap().folder, None);

            // A relative folder arrives absolute.
            assert!(send_to_running(&name, Some(Path::new("relativ"))));
            let got = requests.recv_blocking().unwrap().folder.unwrap();
            assert!(got.is_absolute() && got.ends_with("relativ"), "{got:?}");

            // Nobody listening any more: not taken.
            drop(requests);
            assert!(!send_to_running(&name, None));
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use super::Request;

    /// The longest folder taken, in bytes.
    const MAX_BYTES: u32 = 64 * 1024;

    /// In the user's runtime folder, which only the user can enter; per
    /// display, so another desktop session of the same user has its own
    /// Platzwart. `None` without a runtime folder.
    pub fn socket_path() -> Option<PathBuf> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|dir| dir.has_root() && dir.is_dir())?;
        let display = std::env::var("WAYLAND_DISPLAY").ok().filter(|name| !name.is_empty()).or_else(|| std::env::var("DISPLAY").ok());
        // `wayland-0`, `:0` …: a name, short enough for a socket's path.
        let display: String = display.unwrap_or_default().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
        let display = &display[display.len().saturating_sub(40)..];
        Some(runtime.join(format!("platzwart-{display}.sock")))
    }

    /// The request as sent: the number of bytes of the folder (0: none),
    /// little-endian, then the bytes.
    fn encode(folder: Option<&Path>) -> Vec<u8> {
        let bytes = folder.map(|folder| folder.as_os_str().as_bytes()).unwrap_or_default();
        let mut out = (bytes.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(bytes);
        out
    }

    fn decode(stream: &mut impl Read) -> Option<Request> {
        let mut count = [0u8; 4];
        stream.read_exact(&mut count).ok()?;
        let count = u32::from_le_bytes(count);
        if count > MAX_BYTES {
            return None;
        }
        let mut bytes = vec![0u8; count as usize];
        stream.read_exact(&mut bytes).ok()?;
        let folder = (!bytes.is_empty()).then(|| PathBuf::from(std::ffi::OsString::from_vec(bytes)));
        Some(Request { folder })
    }

    pub fn send_to_running(socket: &Path, folder: Option<&Path>) -> bool {
        // A folder given relative to where this one was started.
        let folder = folder.map(|f| std::path::absolute(f).unwrap_or_else(|_| f.to_path_buf()));
        // No Platzwart running (or one that ended without tidying up).
        let Ok(mut stream) = UnixStream::connect(socket) else { return false };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
        let mut taken = [0u8];
        stream.write_all(&encode(folder.as_deref())).is_ok() && stream.read_exact(&mut taken).is_ok() && taken[0] == 1
    }

    /// The socket – if no other Platzwart has it: who holds the lock beside
    /// it serves (the system lets go of the lock when a process ends, also
    /// one that crashed), and what is left of a socket before is removed.
    fn serve(socket: &Path) -> Option<(File, UnixListener)> {
        let lock = File::options().create(true).truncate(false).write(true).open(socket.with_extension("lock")).ok()?;
        lock.try_lock().ok()?;
        let _ = std::fs::remove_file(socket);
        let listener = UnixListener::bind(socket).ok()?;
        Some((lock, listener))
    }

    pub fn listen(socket: PathBuf, restarted: bool) -> Option<async_channel::Receiver<Request>> {
        let first = serve(&socket);
        if first.is_none() && !restarted {
            return None;
        }
        let (sender, receiver) = async_channel::unbounded();
        std::thread::Builder::new()
            .name("single instance".into())
            .spawn(move || {
                // Restarted: the Platzwart before holds the lock until it ends.
                let mut held = first;
                for _ in 0..60 {
                    if held.is_some() {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                    held = serve(&socket);
                }
                // The lock is held as long as this thread runs.
                let Some((_lock, listener)) = held else { return };
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                    if let Some(request) = decode(&mut stream) {
                        let taken = sender.send_blocking(request).is_ok();
                        let _ = stream.write_all(&[u8::from(taken)]);
                    }
                    // Ending: later starts find no Platzwart at once.
                    if sender.is_closed() {
                        let _ = std::fs::remove_file(&socket);
                        return;
                    }
                }
            })
            .ok()?;
        Some(receiver)
    }

    #[cfg(test)]
    mod tests {
        use super::{listen, send_to_running};
        use std::path::{Path, PathBuf};

        fn socket(test: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("platzwart-single-{test}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            dir.join("platzwart-test.sock")
        }

        /// A later start sends its folder over – one after another – and the
        /// one running gets it; without one running nothing is handed over.
        #[test]
        fn a_later_start_sends_its_folder_over() {
            let socket = socket("hand-over");
            assert!(!send_to_running(&socket, None), "none running yet");
            let requests = listen(socket.clone(), false).expect("serving");
            assert!(listen(socket.clone(), false).is_none(), "only one serves");

            let folder = Path::new("/home/jan/Fotos/Ürlaub 2024");
            assert!(send_to_running(&socket, Some(folder)));
            assert_eq!(requests.recv_blocking().unwrap().folder.as_deref(), Some(folder));
            assert!(send_to_running(&socket, None), "again, without a folder");
            assert_eq!(requests.recv_blocking().unwrap().folder, None);

            // A relative folder arrives absolute.
            assert!(send_to_running(&socket, Some(Path::new("relativ"))));
            let got = requests.recv_blocking().unwrap().folder.unwrap();
            assert!(got.is_absolute() && got.ends_with("relativ"), "{got:?}");

            // Nobody listening any more: not taken, and the socket is gone.
            drop(requests);
            assert!(!send_to_running(&socket, None));
            for _ in 0..50 {
                if !socket.exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert!(!socket.exists());
            let _ = std::fs::remove_dir_all(socket.parent().unwrap());
        }

        /// What a Platzwart that crashed left behind does not stand in the
        /// way: the socket is not answered, and the next one serves.
        #[test]
        fn a_socket_left_behind() {
            let socket = socket("left");
            drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
            assert!(socket.exists());
            assert!(!send_to_running(&socket, None));
            let requests = listen(socket.clone(), false).expect("serving");
            assert!(send_to_running(&socket, Some(Path::new("/tmp"))));
            assert_eq!(requests.recv_blocking().unwrap().folder.as_deref(), Some(Path::new("/tmp")));
            let _ = std::fs::remove_dir_all(socket.parent().unwrap());
        }

        /// Restarted, it waits for the one before to let go.
        #[test]
        fn a_restart_waits_its_turn() {
            let socket = socket("restart");
            let before = listen(socket.clone(), false).expect("serving");
            let after = listen(socket.clone(), true).expect("waiting to serve");
            // The one before ends: its thread lets go at the next request.
            drop(before);
            assert!(!send_to_running(&socket, None));
            let mut taken = false;
            for _ in 0..40 {
                if send_to_running(&socket, Some(Path::new("/srv"))) {
                    taken = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            assert!(taken, "the restarted one serves");
            assert_eq!(after.recv_blocking().unwrap().folder.as_deref(), Some(Path::new("/srv")));
            let _ = std::fs::remove_dir_all(socket.parent().unwrap());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::folders_of_urls;
    use std::path::PathBuf;

    #[test]
    fn urls_become_folders() {
        let urls = ["file:///Users/a/Fotos%20Urlaub/".to_string(), "file://localhost/tmp/%C3%BC".into(), "https://example.com".into()];
        assert_eq!(folders_of_urls(&urls), [PathBuf::from("/Users/a/Fotos Urlaub/"), PathBuf::from("/tmp/ü")]);
    }
}
