//! Windows shell integration for Platzwart.
//!
//! This crate wraps the pieces of the Windows shell the UI needs to feel like
//! Windows Explorer:
//!
//! * **Icons** – [`icon_for_extension`], [`icon_for_path`], [`folder_icon`]
//!   return shell icons as straight-alpha RGBA8 pixel buffers ([`Icon`]).
//!   [`needs_own_icon`] tells a caller when an icon cached per extension is
//!   not good enough (`.exe`, `.lnk`, `.ico`, drive roots, …).
//! * **File clipboard** – [`copy_files_to_clipboard`], [`files_from_clipboard`]
//!   and [`clear_file_clipboard`] speak the same clipboard formats as Explorer
//!   (`CF_HDROP` + `"Preferred DropEffect"`), so copy/cut/paste works in both
//!   directions between Platzwart and Explorer.
//!   [`virtual_files_from_clipboard`] and [`paste_from_clipboard`] handle
//!   files that are not on a drive yet – copied on another computer (remote
//!   desktop, virtual machine), from a mail or an archive.
//! * **Copy / move** – [`file_operation`] runs a native shell copy or move,
//!   either with Explorer's progress, conflict and error dialogs or silently.
//! * **Explorer's preview pane** – [`PreviewPane`] shows a file with the
//!   preview handler installed for its type (PDF, Office, …) in a child window.
//! * **Explorer's context menu** – [`ShellMenu`] reads the entries Explorer
//!   shows for files (also those of installed programs, like "Edit with
//!   Notepad++") and runs one on request.
//! * **Starting programs** – [`open`] (as a double-click does),
//!   [`open_with_dialog`], [`properties`], [`start_elevated`] (User Account
//!   Control), [`start_in_front`]; [`is_elevated`] and
//!   [`enable_backup_reading`] for a process with administrator rights.
//! * **Registry** – [`registry`]: the current user's string values, for
//!   putting an app into Explorer's verbs.
//! * **Processes** – [`processes`]: which processes have a file open, and
//!   how much a process writes (Windows, Linux, macOS).
//!
//! # Threads and COM
//!
//! Every function may be called from any thread, including fresh background
//! threads. Functions that talk to the shell ([`icon_for_extension`],
//! [`icon_for_path`], [`folder_icon`], [`file_operation`]) need COM on the
//! calling thread; they initialize it themselves, once per thread, as a
//! single-threaded apartment (`CoInitializeEx(COINIT_APARTMENTTHREADED)`) and
//! balance that with `CoUninitialize` when the thread exits. If the thread
//! already has COM initialized (STA or MTA, e.g. a UI thread that called
//! `OleInitialize`) the existing apartment is used as is. The clipboard
//! functions do not need COM.
//!
//! Icon lookups and file operations block (disk access, possibly network
//! paths, shell extensions; [`file_operation`] for the whole duration of the
//! copy). Callers should run them on background threads.
//!
//! # Linux
//!
//! What the freedesktop.org desktops offer: [`open`] with `xdg-open`;
//! [`reveal`] and [`properties`] ask the file manager over D-Bus
//! (`org.freedesktop.FileManager1`); the file clipboard is the X11
//! `CLIPBOARD` selection in the forms file managers use
//! (`x-special/gnome-copied-files`, `text/uri-list`) – Wayland desktops hand
//! it on through XWayland. Icons come from the user's icon theme, by the
//! type shared-mime-info gives a name; [`thumbnail`]s from the desktop's
//! thumbnail cache, or images themselves, else made by the thumbnailer
//! service (tumbler) or the desktop's thumbnailers and put into the cache.
//! [`drag_out`] speaks XDND in an X11 session. The network: computers announcing SMB through Avahi, and
//! Windows PCs through WS-Discovery; their shares through GVfs (`gio`) or
//! `smbclient`; a share read where GVfs mounts it ([`mount_share`]).
//! [`file_operation`] copies and moves itself, without dialogs: a name
//! taken gets a free one. Moving to the trash is not this crate's (the app
//! uses the `trash` crate, which follows the
//! FreeDesktop trash specification).
//!
//! # macOS
//!
//! [`file_operation`] and [`file_operation_each`] copy and move as on
//! Linux: by themselves, without Finder's dialogs; a name taken gets a free
//! one. The Finder, asked with AppleScript, moves to the trash and tells
//! where each entry went ([`trash`]), takes them back out ([`put_back`])
//! and shows its "Get Info" window ([`properties`]). Files go on the
//! general pasteboard as the Finder puts them there (`public.file-url`
//! items, [`copy_files_to_clipboard`]); a cut is marked with a type of
//! Platzwart's own, which only Platzwart reads – the Finder has no cut
//! (its ⌥⌘V moves the files).
//! The clipboard's forms ([`clipboard_formats`]) are the pasteboard's
//! types by their UTIs. Icons are the Finder's (NSWorkspace), drawn at
//! twice the size for Retina screens; [`program_name`] is an app's name
//! from its bundle. [`thumbnail`] and [`thumbnail_file`] are Quick Look's
//! thumbnails (QLThumbnailGenerator). [`ShellMenu`] is the Finder's "Open
//! With", Quick Actions and Services, [`open_with_dialog`] the system's
//! "Choose Application". The
//! network: Bonjour and WS-Discovery for the computers, `smbutil view` for
//! their shares, NetFS for a share ([`mount_share`]), as "Connect to Server".
//! [`PreviewPane`] is Quick Look's view in the window.
//!
//! # Other platforms
//!
//! Everything compiles everywhere. What a platform has no backend for (on
//! Linux: Explorer's menu and preview pane, the registry; on macOS
//! what the sections above do not name) returns `None`, `false` or an
//! [`io::ErrorKind::Unsupported`] error; [`needs_own_icon`] returns `false`
//! (on macOS it is `true` for apps).

#![warn(missing_docs)]
#![warn(clippy::undocumented_unsafe_blocks)]

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(windows)]
mod win;
#[cfg(windows)]
use win as sys;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as sys;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as sys;

#[cfg(not(windows))]
mod unsupported;
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
use unsupported as sys;

mod control;
mod copy;
pub mod processes;
#[cfg(any(test, target_os = "macos"))]
mod finder;
#[cfg(any(test, target_os = "macos"))]
mod pictures;
#[cfg(any(test, target_os = "macos"))]
mod services;
mod freedesktop;

pub use control::Control;
#[cfg(any(test, target_os = "linux"))]
mod icon_theme;
#[cfg(any(test, target_os = "linux"))]
mod thumbnails;
#[cfg(any(test, target_os = "linux"))]
mod drag_picture;
#[cfg(any(test, target_os = "linux", target_os = "macos"))]
mod smb;
#[cfg(any(test, target_os = "macos"))]
mod smbfs;
#[cfg(any(test, target_os = "linux", target_os = "macos"))]
mod wsd;
#[cfg(any(test, target_os = "linux"))]
mod xdnd;

// ---------------------------------------------------------------------------
// Icons
// ---------------------------------------------------------------------------

/// A decoded icon: RGBA8 pixels with straight (non-premultiplied) alpha,
/// row-major, top row first, `width * height * 4` bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct Icon {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width * height` pixels, 4 bytes each (R, G, B, A).
    pub rgba: Vec<u8>,
}

impl fmt::Debug for Icon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Icon")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("rgba", &format_args!("[{} bytes]", self.rgba.len()))
            .finish()
    }
}

/// Requested icon size.
///
/// The shell decides the actual pixel size: 16 / 32 px at 100 % scaling
/// (`SM_CXSMICON` / `SM_CXICON`). In a DPI-aware process on a scaled display
/// the shell may return larger icons; always use [`Icon::width`] /
/// [`Icon::height`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IconSize {
    /// Small icon (16 × 16 at 100 %), as in Explorer's details/list view.
    Small,
    /// Large icon (32 × 32 at 100 %).
    Large,
}

/// The shell icon for files with extension `ext` (with or without leading
/// dot, case-insensitive). `""` yields the generic "unknown file" icon.
///
/// Does not touch the disk (`SHGFI_USEFILEATTRIBUTES`), so the result is the
/// same for every file of that type and can be cached per extension, except
/// for types where [`needs_own_icon`] is `true`. Returns `None` if the shell
/// has no icon or `ext` contains path separators or other characters that
/// cannot be part of an extension.
///
/// Callable from any thread; initializes COM on the calling thread if needed
/// (see the [crate docs](crate#threads-and-com)). May block briefly while the
/// shell loads icon resources.
pub fn icon_for_extension(ext: &str, size: IconSize) -> Option<Icon> {
    sys::icon_for_extension(ext, size)
}

/// The real shell icon of the file, folder or drive at `path`, as Explorer
/// shows it: the embedded icon of an `.exe`, the target icon of a `.lnk`
/// (with the shortcut arrow overlay), the image of an `.ico`, drive icons for
/// `C:\`, custom icons of special folders, and so on.
///
/// Relative paths are resolved against the current directory. Returns `None`
/// if the path does not exist or the shell has no icon for it.
///
/// Callable from any thread; initializes COM on the calling thread if needed
/// (see the [crate docs](crate#threads-and-com)). This touches the disk and
/// may run shell icon handlers, so it can block for a long time on slow or
/// network drives — call it from a background thread.
pub fn icon_for_path(path: &Path, size: IconSize) -> Option<Icon> {
    sys::icon_for_path(path, size)
}

/// What a program calls itself (Windows: the description in its version
/// resource, like "Notepad" for `notepad.exe`); `None` if it says nothing.
///
/// Reads the file, so it can take a moment on slow drives.
pub fn program_name(path: &Path) -> Option<String> {
    sys::program_name(path)
}

/// The generic folder icon; `open` selects the "open folder" variant (on
/// current Windows versions it usually looks the same).
///
/// Does not touch the disk. Callable from any thread; initializes COM on the
/// calling thread if needed (see the [crate docs](crate#threads-and-com)).
pub fn folder_icon(size: IconSize, open: bool) -> Option<Icon> {
    sys::folder_icon(size, open)
}

/// A picture of the file at about `size` pixels (the longer side; it fits
/// in a `size` square), as Explorer shows it in its large views: a
/// thumbnail from the system's thumbnail cache (made by the thumbnail
/// handler of the type when missing) or, unless `only_thumbnail`, the
/// large icon. On Linux the picture the desktop's file manager cached
/// (`~/.cache/thumbnails`), else for an image the image itself, else one
/// the desktop's thumbnailers make now. On macOS Quick Look's thumbnail
/// (the thumbnail extension of the type makes it), else the Finder's icon.
///
/// Touches the disk and may run thumbnail handlers: call it from a
/// background thread.
pub fn thumbnail(path: &Path, size: u32, only_thumbnail: bool) -> Option<Icon> {
    sys::thumbnail(path, size, only_thumbnail)
}

/// A picture of the file, to preview what has no other preview, as a PNG
/// file of the system's thumbnail cache, about `size` pixels or the
/// largest there is: on Linux the first page of a PDF, a frame of a video
/// …, made now by the desktop's thumbnailers where none is cached; on
/// macOS Quick Look's thumbnail, kept in `~/Library/Caches/Platzwart/previews`.
/// `None` where nothing can make one, and on Windows (its preview handlers
/// show such files).
///
/// Can take seconds: call it from a background thread.
pub fn thumbnail_file(path: &Path, size: u32) -> Option<PathBuf> {
    sys::thumbnail_file(path, size)
}

/// Extensions whose shell icon depends on the individual file, not only on
/// its type (compared case-insensitively).
const PER_FILE_ICON_EXTENSIONS: &[&str] = &[
    "exe",        // embedded icon resource
    "scr",        // screen savers are executables
    "cpl",        // control panel applets
    "msc",        // management console snap-ins
    "lnk",        // shell shortcuts show the target's icon
    "pif",        // DOS shortcuts
    "url",        // internet shortcuts (custom / site icons)
    "website",    // pinned site shortcuts
    "appref-ms",  // ClickOnce application references
    "library-ms", // libraries carry their own icon
    "ico",        // icon files show themselves
    "cur",        // cursors
    "ani",        // animated cursors
];

/// Whether `path` needs its own icon lookup via [`icon_for_path`] because its
/// icon differs from the per-extension icon of [`icon_for_extension`].
///
/// True for file types whose icon is per file (`exe`, `lnk`, `ico`, `url`,
/// `msc`, `cpl`, `scr`, `cur`, `ani`, `pif`, `website`, `appref-ms`,
/// `library-ms`) and for drive / share roots such as `C:\`. Pure string check,
/// no disk access, so it cannot know about directories: callers should use
/// [`folder_icon`] for ordinary directories and [`icon_for_path`] for special
/// ones. On macOS true for apps (`.app`, folders that show as one file with
/// their own icon) and pictures of icons (`.icns`); `false` on other
/// non-Windows targets.
pub fn needs_own_icon(path: &Path) -> bool {
    if cfg!(target_os = "macos") {
        return path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("app") || ext.eq_ignore_ascii_case("icns"));
    }
    if !cfg!(windows) {
        return false;
    }
    if is_root(path) {
        return true;
    }
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            PER_FILE_ICON_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(ext))
        })
}

/// `C:\`, `C:`, `\\server\share\` and similar: a prefix, at most a root
/// separator, nothing else.
fn is_root(path: &Path) -> bool {
    use std::path::Component;
    let mut components = path.components();
    matches!(components.next(), Some(Component::Prefix(_)))
        && components.all(|c| matches!(c, Component::RootDir))
}

// ---------------------------------------------------------------------------
// Clipboard
// ---------------------------------------------------------------------------

/// Files on the clipboard, as put there by Explorer or
/// [`copy_files_to_clipboard`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardFiles {
    /// Absolute paths, in clipboard order.
    pub paths: Vec<PathBuf>,
    /// `true` if the files were cut (paste should move them), `false` if
    /// they were copied.
    pub cut: bool,
}

/// Puts `paths` on the clipboard the way Explorer does, so Explorer (and any
/// other file manager) can paste them: `CF_HDROP` (a wide `DROPFILES` list)
/// plus the registered `"Preferred DropEffect"` format, `DROPEFFECT_MOVE` for
/// `cut`, `DROPEFFECT_COPY | DROPEFFECT_LINK` for copy.
///
/// Relative paths are made absolute against the current directory. The
/// previous clipboard content is replaced. Fails with
/// [`io::ErrorKind::InvalidInput`] for an empty list or paths containing NUL,
/// and with the OS error if the clipboard stays locked by another process.
///
/// Callable from any thread; does not need COM. Blocks for at most about half
/// a second while waiting for another process to release the clipboard.
pub fn copy_files_to_clipboard(paths: &[PathBuf], cut: bool) -> io::Result<()> {
    sys::copy_files_to_clipboard(paths, cut)
}

/// Reads files from the clipboard (`CF_HDROP` + `"Preferred DropEffect"`),
/// e.g. after Copy / Cut in Explorer. `None` if the clipboard holds no files
/// or cannot be opened.
///
/// `cut` is `true` only if the preferred drop effect is unambiguously a move;
/// anything else is treated as a copy.
///
/// Callable from any thread; does not need COM.
pub fn files_from_clipboard() -> Option<ClipboardFiles> {
    sys::files_from_clipboard()
}

/// One of the forms the clipboard holds its content in (a program usually
/// offers several: text, HTML, an image …).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardFormat {
    /// Its number, for [`clipboard_data`].
    pub id: u32,
    /// Its name: `CF_UNICODETEXT`, `HTML Format`, `PNG` …
    pub name: String,
    /// Bytes it takes; `None` for content handed over as a GDI object (a
    /// bitmap, a metafile).
    pub size: Option<usize>,
}

/// A number that changes whenever the clipboard does (0 where unknown):
/// cheap, so it can be asked often. Does not open the clipboard.
pub fn clipboard_sequence() -> u32 {
    sys::clipboard_sequence()
}

/// The forms on the clipboard, in the order the program that put them there
/// prefers them. Opens the clipboard; asking a form's size may make the
/// program that owns it render it first, so call it off the UI thread.
pub fn clipboard_formats() -> io::Result<Vec<ClipboardFormat>> {
    sys::clipboard_formats()
}

/// The first `limit` bytes of the clipboard's `format` (one of
/// [`clipboard_formats`]); [`io::ErrorKind::Unsupported`] for a GDI object.
pub fn clipboard_data(format: u32, limit: usize) -> io::Result<Vec<u8>> {
    sys::clipboard_data(format, limit)
}

/// Empties the clipboard if (and only if) it currently holds files. Explorer
/// clears the clipboard after the files of a "cut" were pasted (moved); call
/// this after completing such a paste so the stale paths cannot be pasted a
/// second time. Returns whether the clipboard was cleared.
///
/// Callable from any thread; does not need COM.
pub fn clear_file_clipboard() -> io::Result<bool> {
    sys::clear_file_clipboard()
}

/// A file or folder on the clipboard that is not on a drive yet: the
/// program that copied it hands its content over only when it is pasted
/// (`FileGroupDescriptorW` + `FileContents`) – a remote desktop or virtual
/// machine for files copied on the other computer, a mail program for
/// attachments, Explorer for what is inside a ZIP file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VirtualFile {
    /// Its relative path as the program names it, `Ordner\a.txt` for a file
    /// in a folder that comes along.
    pub path: PathBuf,
    /// A folder.
    pub is_dir: bool,
    /// Its size, if the program tells it.
    pub size: Option<u64>,
}

/// `FD_ATTRIBUTES`, `FD_FILESIZE` of a `FILEDESCRIPTORW`.
const FD_ATTRIBUTES: u32 = 0x4;
const FD_FILESIZE: u32 = 0x40;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
/// Bytes of a `FILEDESCRIPTORW`: flags, CLSID, size and point (unused here),
/// attributes, three times, the size in two halves, 260 UTF-16 units of name.
const FILE_DESCRIPTOR_SIZE: usize = 592;

/// The files a `FileGroupDescriptorW` block names: a count, then a
/// `FILEDESCRIPTORW` for each. `None` if the block is cut short.
pub fn file_group_descriptor(bytes: &[u8]) -> Option<Vec<VirtualFile>> {
    let read32 = |at: usize| bytes.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let count = read32(0)? as usize;
    if bytes.len() < 4 + count.checked_mul(FILE_DESCRIPTOR_SIZE)? {
        return None;
    }
    let files = (0..count)
        .map(|ix| {
            let at = 4 + ix * FILE_DESCRIPTOR_SIZE;
            let flags = read32(at)?;
            let attributes = read32(at + 36)?;
            let (high, low) = (read32(at + 64)?, read32(at + 68)?);
            let name = &bytes[at + 72..at + FILE_DESCRIPTOR_SIZE];
            let name: Vec<u16> = name.as_chunks::<2>().0.iter().map(|w| u16::from_le_bytes(*w)).take_while(|&w| w != 0).collect();
            Some(VirtualFile {
                path: PathBuf::from(String::from_utf16_lossy(&name)),
                is_dir: flags & FD_ATTRIBUTES != 0 && attributes & FILE_ATTRIBUTE_DIRECTORY != 0,
                size: (flags & FD_FILESIZE != 0).then_some((u64::from(high) << 32) | u64::from(low)),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(files.into_iter().filter(|file| !file.path.as_os_str().is_empty()).collect())
}

/// The files on the clipboard that are not on a drive yet (see
/// [`VirtualFile`]), as the program that put them there names them; `None`
/// if there are none or the clipboard cannot be opened. Asking may make that
/// program (a remote desktop: the other computer) tell them first, so call it
/// off the UI thread.
pub fn virtual_files_from_clipboard() -> Option<Vec<VirtualFile>> {
    sys::virtual_files_from_clipboard()
}

/// Whether the clipboard holds something other than files on a drive that
/// can still be pasted into a folder as files: [`VirtualFile`]s, or items of
/// the shell (from a phone, from inside a ZIP file). Cheap, does not open the
/// clipboard.
pub fn can_paste_from_clipboard() -> bool {
    sys::can_paste_from_clipboard()
}

/// Pastes what the clipboard holds into `folder` the way Explorer does: the
/// clipboard's content is dropped on the folder, and the shell fetches and
/// writes the files – with Explorer's progress, conflict and error dialogs.
/// Meant for what [`can_paste_from_clipboard`] finds; files on a drive go
/// through [`file_operation`], which knows where they come from.
///
/// Blocks until the files are written. Runs on a thread of its own (the
/// clipboard's data object wants OLE there), so it may be called from any
/// thread. Whether the folder took anything.
pub fn paste_from_clipboard(folder: &Path) -> io::Result<bool> {
    sys::paste_from_clipboard(folder)
}

// ---------------------------------------------------------------------------
// Dragging out of the window
// ---------------------------------------------------------------------------

/// Drags `paths` (files and folders, also from different folders) out of
/// the window with Windows' own drag and drop, as Explorer does: with its
/// drag image, copy, move or link as the keys held and the target decide.
/// The target does the work. `window`: the window dragged from (`HWND`), or
/// 0. Whether they were dropped somewhere.
///
/// Must be called on the window's thread while the left mouse button is
/// held: it runs the drag's own message loop and only returns once the
/// button is let go or Esc pressed – so not while that thread is inside
/// code that the window's messages need (gpui: outside of an update).
///
/// Linux, in an X11 session: the drag follows the pointer by itself
/// (XDND); call it on a thread of its own while the button is held – it
/// returns once the files are dropped and fetched, or the drag ends
/// elsewhere. Without a drag image or the pointer's shape changing.
/// (Under Wayland gpui hands its drag on itself.)
pub fn drag_out(paths: &[PathBuf], window: isize) -> io::Result<bool> {
    sys::drag_out(paths, window)
}

// ---------------------------------------------------------------------------
// Explorer's preview pane
// ---------------------------------------------------------------------------

/// How far a [`PreviewPane`] is with the file it was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewStatus {
    /// Nothing to show.
    Idle,
    /// The handler is being started.
    Loading,
    /// The handler draws the file.
    Showing,
    /// The handler failed (or there is none).
    Failed,
}

/// Explorer's preview pane in a child window of the application's window:
/// the preview handler registered for a file's type (PDF, Word, Excel,
/// PowerPoint, Outlook messages, …) draws the file there.
///
/// It runs on a thread of its own (a COM apartment with a message loop), so
/// slow handlers never block the caller. The child window covers whatever
/// the application draws below it: hide it (see [`Self::place`]) while menus
/// or dialogs are open over it.
///
/// macOS: Quick Look's view (QLPreviewView) in the window's view, for what
/// Quick Look shows and Platzwart does not itself – PDFs, Office and iWork
/// documents, videos, sounds; made and used on the main thread only.
pub struct PreviewPane {
    inner: sys::PreviewPane,
}

impl PreviewPane {
    /// A pane in `parent` (an `HWND`; macOS: an `NSView`), hidden until
    /// placed; `background` is the color (`0x00BBGGRR`) shown before a
    /// handler draws.
    pub fn new(parent: isize, background: u32) -> Self {
        Self { inner: sys::PreviewPane::new(parent, background) }
    }

    /// Whether a preview handler is installed for the file's type.
    pub fn has_handler(path: &Path) -> bool {
        sys::PreviewPane::has_handler(path)
    }

    /// Shows `path` (replacing what was shown).
    pub fn show(&self, path: &Path) {
        self.inner.show(path)
    }

    /// Shows nothing (the handler is unloaded, the window hidden).
    pub fn clear(&self) {
        self.inner.clear()
    }

    /// Puts the pane at `rect` (left, top, width, height in physical pixels
    /// of the parent's client area), shown or hidden.
    pub fn place(&self, rect: (i32, i32, i32, i32), visible: bool) {
        self.inner.place(rect, visible)
    }

    /// How far it is with the file last given.
    pub fn status(&self) -> PreviewStatus {
        self.inner.status()
    }
}

// ---------------------------------------------------------------------------
// Explorer's context menu
// ---------------------------------------------------------------------------

/// An entry of Explorer's context menu, see [`ShellMenu`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuEntry {
    /// Runs with [`ShellMenu::invoke`] and its `id`.
    Item {
        /// What to pass to [`ShellMenu::invoke`].
        id: u32,
        /// The text shown, without `&` accelerators and shortcut hints.
        label: String,
        /// Its picture, if it has one.
        icon: Option<Icon>,
        /// Whether the entry can be run right now.
        enabled: bool,
    },
    /// A submenu ("Send to", a program's own menu).
    Submenu {
        /// The text shown.
        label: String,
        /// Its picture, if it has one.
        icon: Option<Icon>,
        /// What it holds.
        entries: Vec<MenuEntry>,
    },
    /// A line between groups of entries.
    Separator,
}

/// The label of the submenu of apps [`ShellMenu`] gives on macOS, in
/// English: the app shows it in its own language.
pub const OPEN_WITH: &str = "Open With";

/// The label of the submenu of Quick Actions (Automator, Shortcuts)
/// [`ShellMenu`] gives on macOS, in English.
pub const QUICK_ACTIONS: &str = "Quick Actions";

/// The label of the submenu of Services [`ShellMenu`] gives on macOS, in
/// English.
pub const SERVICES: &str = "Services";

/// Explorer's context menu for files or folders of one folder: what a right
/// click in Explorer offers, including the entries of installed programs.
/// Entries Platzwart offers itself (cut, copy, paste, delete, rename,
/// properties) are left out.
///
/// Holds the shell's menu handler, so keep it on the thread that made it
/// (the UI thread, where COM is initialized) until an entry was run or the
/// menu closed. Building it loads the shell extensions of the file types;
/// that can take a moment the first time.
///
/// On macOS there is no such menu to read: it is the Finder's "Open With",
/// one submenu labelled [`OPEN_WITH`] with the apps LaunchServices knows
/// to open all the files (the default one first, a line, the others by
/// name), an entry runs `open -a`; then [`QUICK_ACTIONS`] and [`SERVICES`]
/// with the Services that take all the files (from the `NSServices` of
/// apps, services and workflows, without those switched off for the
/// context menu), an entry asks for it (`NSPerformService`).
pub struct ShellMenu {
    inner: sys::ShellMenu,
}

impl ShellMenu {
    /// The menu for `paths`; only those in the folder of the first one count.
    /// `window` is the owner window's handle (`HWND`) for dialogs the
    /// entries show, or 0.
    pub fn new(paths: &[PathBuf], window: isize) -> io::Result<Self> {
        Ok(Self { inner: sys::ShellMenu::new(paths, window)? })
    }

    /// The entries, in Explorer's order.
    pub fn entries(&self) -> &[MenuEntry] {
        self.inner.entries()
    }

    /// Runs the entry with `id` (from [`MenuEntry::Item`]).
    pub fn invoke(&self, id: u32, window: isize) -> io::Result<()> {
        self.inner.invoke(id, window)
    }
}

/// What installed programs add to Explorer's menu of a drop with the right
/// mouse button (7-Zip's "Extract here", WinRAR, Git …): the shell's
/// drag-and-drop handlers for the target folder, each told what is
/// dropped. Only on Windows; elsewhere [`DropMenu::new`] fails with
/// [`io::ErrorKind::Unsupported`].
///
/// Holds the handlers, so keep it on the thread that made it until an entry
/// was run or the menu closed; making it loads the programs' extensions.
pub struct DropMenu {
    #[cfg(windows)]
    inner: win::DropMenu,
}

impl DropMenu {
    /// The entries for `paths` dropped into the folder `dest`, the handlers'
    /// one after the other with separators between them (none at all is no
    /// error).
    pub fn new(paths: &[PathBuf], dest: &Path) -> io::Result<Self> {
        #[cfg(windows)]
        return Ok(Self { inner: win::DropMenu::new(paths, dest)? });
        #[cfg(not(windows))]
        {
            let _ = (paths, dest);
            Err(io::Error::new(io::ErrorKind::Unsupported, "only Windows has drag-and-drop handlers"))
        }
    }

    /// The entries, as the handlers gave them.
    pub fn entries(&self) -> &[MenuEntry] {
        #[cfg(windows)]
        return self.inner.entries();
        #[cfg(not(windows))]
        &[]
    }

    /// Runs the entry with `id` (from [`MenuEntry::Item`]) in the handler
    /// that offered it. `window`: the owner window's handle for what it
    /// shows, or 0.
    pub fn invoke(&self, id: u32, window: isize) -> io::Result<()> {
        #[cfg(windows)]
        return self.inner.invoke(id, window);
        #[cfg(not(windows))]
        {
            let _ = (id, window);
            Err(io::Error::new(io::ErrorKind::Unsupported, "only Windows has drag-and-drop handlers"))
        }
    }
}

/// Makes a link to `target` in the folder `folder`, as "Create shortcuts
/// here" does, and returns where: on Windows a shortcut (`.lnk`) with the
/// name Explorer gives it (a shortcut dropped is copied instead); elsewhere
/// a symbolic link named like the target, a free name with a number if the
/// name is taken. Nothing is ever replaced.
pub fn create_link(target: &Path, folder: &Path) -> io::Result<PathBuf> {
    #[cfg(windows)]
    return win::create_link(target, folder);
    #[cfg(unix)]
    {
        let name = target.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no name to link"))?;
        let wanted = folder.join(name);
        let mut number = 1;
        loop {
            let link = if number == 1 { wanted.clone() } else { numbered(&wanted, number) };
            match std::os::unix::fs::symlink(target, &link) {
                Ok(()) => return Ok(link),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists && number < 10_000 => number += 1,
                Err(err) => return Err(err),
            }
        }
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (target, folder);
        Err(io::Error::new(io::ErrorKind::Unsupported, "no links here"))
    }
}

/// `a/Bericht.txt` → `a/Bericht (2).txt` (number 2).
#[cfg(any(unix, test))]
fn numbered(path: &Path, number: u32) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), format!(".{ext}")),
        _ => (name, String::new()),
    };
    path.with_file_name(format!("{stem} ({number}){ext}"))
}

// ---------------------------------------------------------------------------
// File operations
// ---------------------------------------------------------------------------

/// The kind of [`file_operation`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileOp {
    /// Copy the sources into the destination directory.
    Copy,
    /// Move the sources into the destination directory.
    Move,
}

/// How much UI a [`file_operation`] shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpUi {
    /// Explorer's native progress dialog, "replace or skip" conflict dialog
    /// and error dialogs (which offer retry / skip / cancel).
    Explorer,
    /// No UI at all: name collisions get a new name (e.g. "a (2).txt",
    /// "a - Copy.txt"; the exact pattern is the shell's and localized) and
    /// errors are returned instead of shown. For tests and automation.
    Silent,
}

/// Result of a [`file_operation`] that did not fail.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpOutcome {
    /// The user cancelled the operation or skipped some items; only some (or
    /// none) of the sources were copied / moved.
    pub aborted: bool,
}

/// Copies or moves `sources` (files and folders) into `dest_dir` with the
/// Windows shell (`SHFileOperationW`, `FOF_ALLOWUNDO`), like a paste in
/// Explorer. On Linux and macOS it does the work itself and shows nothing,
/// whatever `ui` says: as with [`OpUi::Silent`] a name taken gets a free
/// one (`a (2).txt`), nothing is replaced, the first error ends it; links
/// are copied as links, and a move to another drive is a copy, then a
/// delete.
///
/// Relative paths are made absolute against the current directory. A missing
/// `dest_dir` is created first (so a single file is never copied *as*
/// `dest_dir`); an existing non-directory `dest_dir` is an
/// [`io::ErrorKind::NotADirectory`] error. With [`OpUi::Explorer`] the shell
/// shows progress, conflict and error dialogs; errors the user already saw in
/// a dialog may still be returned as `Err`. With [`OpUi::Silent`] nothing is
/// shown and colliding names are renamed. An empty `sources` list is a no-op.
/// On Windows source paths containing `*` or `?` are rejected
/// ([`io::ErrorKind::InvalidInput`]) because the shell would expand them as
/// wildcards.
///
/// Callable from any thread; initializes COM on the calling thread if needed
/// (see the [crate docs](crate#threads-and-com)). **Blocks until the whole
/// operation is finished** (and, with [`OpUi::Explorer`], while dialogs are
/// open) — run it on a background thread, never on the UI thread.
///
/// Paths longer than `MAX_PATH` are not supported by this shell API.
pub fn file_operation(
    op: FileOp,
    sources: &[PathBuf],
    dest_dir: &Path,
    ui: OpUi,
) -> io::Result<OpOutcome> {
    file_operation_with(op, sources, dest_dir, ui, &Control::new())
}

/// Like [`file_operation`], but each source goes to a destination of its own:
/// `(source, destination)` pairs, the destination being the full new path
/// (name included). Folders on the way to a destination are created first.
/// One shell operation for all of them: one progress dialog, one answer
/// to conflicts. Blocks like [`file_operation`].
pub fn file_operation_each(op: FileOp, pairs: &[(PathBuf, PathBuf)], ui: OpUi) -> io::Result<OpOutcome> {
    file_operation_each_with(op, pairs, ui, &Control::new())
}

/// [`file_operation`], paused and stopped through `control` – on Linux and
/// macOS, where the work is done here: it stops between files and, on
/// Linux, between blocks of a large file; `control` counts the bytes to
/// copy (copies, moves to another drive). Stopped, the file being written
/// is removed again, what is done stays, and it is
/// `OpOutcome { aborted: true }`. On Windows Explorer's dialog has those
/// buttons itself: `control` is not asked.
pub fn file_operation_with(op: FileOp, sources: &[PathBuf], dest_dir: &Path, ui: OpUi, control: &Control) -> io::Result<OpOutcome> {
    sys::file_operation(op, sources, dest_dir, ui, control)
}

/// [`file_operation_each`], paused and stopped through `control` as
/// [`file_operation_with`] is.
pub fn file_operation_each_with(op: FileOp, pairs: &[(PathBuf, PathBuf)], ui: OpUi, control: &Control) -> io::Result<OpOutcome> {
    sys::file_operation_each(op, pairs, ui, control)
}

/// Moves `paths` to the Recycle Bin in one shell operation without any
/// dialog (`IFileOperation`), paused and stopped through `control`
/// between the items the shell reports; `control` tells how far it is.
/// Stopped, what went is in the Recycle Bin and the rest stays; that is no
/// error – ask `control`. An item that cannot go (no Recycle Bin on its
/// drive, too large) is not deleted for good: it stays, and the first
/// such is the error. Blocks: for a background thread.
#[cfg(windows)]
pub fn recycle(paths: &[PathBuf], control: &std::sync::Arc<Control>) -> io::Result<()> {
    win::recycle(paths, control)
}

/// Moves `paths` to the trash and tells where each went there, in the same
/// order – what [`put_back`] needs. On macOS the Finder does it, asked with
/// AppleScript: it keeps what its own "Put Back" needs, and it may reach
/// the trash, which macOS keeps from other programs; where Platzwart may
/// not control the Finder, the system moves them (NSFileManager). Elsewhere
/// [`io::ErrorKind::Unsupported`]: the app uses the `trash` crate there,
/// which finds what it deleted by its old path.
///
/// Blocks until the Finder answered: call it on a background thread.
pub fn trash(paths: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
    #[cfg(target_os = "macos")]
    return sys::trash(paths);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = paths;
        Err(io::Error::new(io::ErrorKind::Unsupported, "only the Finder tells where entries went in the trash"))
    }
}

/// Takes entries back out of the trash, each to the folder and name it had:
/// `(where in the trash, where it was)`, as [`trash`] told. On macOS the
/// Finder moves them; what cannot go back (the folder is gone, the name is
/// taken) stays in the trash, the others go – the first failure is the
/// error. Without the Finder they are moved back by name – where macOS
/// lets Platzwart into the trash. Elsewhere [`io::ErrorKind::Unsupported`].
/// Blocks like [`trash`].
pub fn put_back(pairs: &[(PathBuf, PathBuf)]) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    return sys::put_back(pairs);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pairs;
        Err(io::Error::new(io::ErrorKind::Unsupported, "only the Finder puts entries back from the trash"))
    }
}

/// Renames (or moves, on the same drive) `from` to `to` – but never over
/// something there: a taken name is an [`io::ErrorKind::AlreadyExists`]
/// error and both stay as they were. On Windows in one step
/// (`MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`), on Linux too where
/// the file system can (`renameat2` with `RENAME_NOREPLACE`), on macOS
/// (`renamex_np` with `RENAME_EXCL`); elsewhere checked first, then renamed. Another case of the same name (`a.txt` → `A.txt`)
/// is the same entry and goes.
pub fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    sys::rename_no_replace(from, to)
}

// ---------------------------------------------------------------------------
// Network
// ---------------------------------------------------------------------------

/// What Explorer's "Network" folder lists, by parsing name: `\\NAME` for a
/// computer; media players, routers and the like have other names. Found
/// like Explorer finds them (network discovery must be on); waits for the
/// answers, often seconds: call it on a background thread.
///
/// Linux: the computers announcing SMB on the local network (Zeroconf,
/// through Avahi on the system bus; by their host names, `nas.local`), the
/// Windows PCs as Windows finds them (WS-Discovery: by their names, reached
/// at the addresses they gave) and those with a share GVfs has mounted.
/// macOS: likewise, Bonjour through the system's DNS-SD API, and those with
/// an SMB volume mounted.
pub fn network_entries() -> io::Result<Vec<String>> {
    sys::network_entries()
}

/// The shared folders of the computer `server` (its name, without `\`)
/// that Explorer shows – not the hidden ones (`C$`, `ADMIN$`). Asks the
/// computer over the network, with the user's credentials: seconds, or
/// longer if it does not answer. Call it on a background thread. An error
/// [`wants_login`] tells: the computer lists them after [`log_in`].
///
/// Linux: as GVfs lists them (`gio list smb://server/`, with what the
/// desktop knows of passwords, or the login of this session), else
/// `smbclient -L` as guest. macOS: as `smbutil view` lists them (with the
/// login of this session, else the keychain's, else as guest).
pub fn network_shares(server: &str) -> io::Result<Vec<String>> {
    sys::network_shares(server)
}

/// Where the files of the share `share` of `server` can be read – checked:
/// an error [`wants_login`] tells that it takes a [`log_in`]. Windows: at
/// its UNC path, `\\server\share`. Linux: GVfs mounts it (`gio mount`, with
/// the passwords the desktop keeps or the login of this session, else as
/// guest) and its files lie in `$XDG_RUNTIME_DIR/gvfs/smb-share:…`. macOS:
/// the system mounts it as "Connect to Server" does (NetFS: the keychain,
/// else its own login dialog; cancelled there is
/// [`io::ErrorKind::Interrupted`]), its files lie in `/Volumes`.
/// Seconds, or a minute if the computer does not answer: call it on a
/// background thread.
pub fn mount_share(server: &str, share: &str) -> io::Result<PathBuf> {
    sys::mount_share(server, share)
}

/// A user name and password for a computer in the network, as a login
/// dialog takes them.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct Login {
    /// The user name, without a domain.
    pub user: String,
    /// Domain or workgroup; empty: none (the computer's own accounts).
    pub domain: String,
    /// The password (never written anywhere but where `remember` says).
    pub password: String,
    /// Kept for later sessions – where the system keeps such passwords
    /// (Windows: the Credential Manager; Linux: the keyring, as GVfs and
    /// the file managers keep them, so they find it too; macOS: the
    /// keychain, as the system's login dialog keeps them).
    pub remember: bool,
}

impl Login {
    /// From what was typed: `DOMAIN\user` (or `DOMAIN/user`) is split up;
    /// `user@domain` stays whole (computers take it so).
    pub fn typed(user: &str, password: &str, remember: bool) -> Self {
        let user = user.trim();
        let (domain, user) = match user.split_once(['\\', '/']) {
            Some((domain, user)) if !domain.is_empty() && !user.is_empty() => (domain, user),
            _ => ("", user),
        };
        Login { user: user.to_string(), domain: domain.to_string(), password: password.to_string(), remember }
    }

    /// `DOMAIN\user`, or the user alone.
    pub fn qualified(&self) -> String {
        if self.domain.is_empty() { self.user.clone() } else { format!(r"{}\{}", self.domain, self.user) }
    }
}

/// Without the password.
impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Login").field("user", &self.user).field("domain", &self.domain).field("remember", &self.remember).finish_non_exhaustive()
    }
}

/// Whether `error` (of [`network_shares`], [`mount_share`], [`log_in`])
/// says the computer wants a login – or another one: a user name and
/// password it takes.
pub fn wants_login(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied
}

/// Logs in to `server` as `login`: to the share `share`, or (`None`) to
/// the computer, for its list of shares. Windows connects to it
/// (`\\server\share`, `\\server\IPC$`; Windows keeps one login per computer
/// for the session). Linux mounts it with GVfs and keeps the login for this
/// session's further mounts on that computer; macOS mounts the share as
/// the user (NetFS), or reads the computer's shares so, and keeps
/// the login for this session. Returns where the share's
/// files lie (as [`mount_share`]), `None` for the computer. An error
/// [`wants_login`] tells: name or password were not taken. Over the
/// network: call it on a background thread.
pub fn log_in(server: &str, share: Option<&str>, login: &Login) -> io::Result<Option<PathBuf>> {
    sys::log_in(server, share, login)
}

// ---------------------------------------------------------------------------
// Starting programs
// ---------------------------------------------------------------------------

/// How the window of a program started first shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Show {
    /// As it normally does.
    Normal,
    /// Not at all (for a script run in the background).
    Hidden,
}

/// A program started by [`open`] or [`start_elevated`]: its process, where
/// the shell tells it (not when a program already running takes the file).
pub struct Process(Option<sys::Handle>);

impl Process {
    /// Whether the shell said which process it started.
    pub fn started(&self) -> bool {
        self.0.is_some()
    }

    /// Waits up to `at_most` for the process to end; `true` if it has.
    /// Without a process it waits all that time and says `false`.
    pub fn wait(&self, at_most: std::time::Duration) -> bool {
        sys::wait(self.0.as_ref(), at_most)
    }
}

/// Opens `path` as Explorer does on a double-click: with its default verb,
/// in its own folder (a batch file with relative paths finds what lies next
/// to it). What fails, the shell may also say itself. On Linux with
/// `xdg-open`, which hands it to the desktop's program for it; the process
/// is never known there.
///
/// Blocks until the shell has started it, which can take a while: call it
/// on a background thread. Initializes COM on that thread if needed.
pub fn open(path: &Path, show: Show) -> io::Result<Process> {
    sys::open(path, show).map(Process)
}

/// Starts `program` with `arguments` (one command line) with administrator
/// rights: Windows asks first (User Account Control), owned by the window
/// `owner` (its native handle, or 0). `Interrupted` if the user said no.
///
/// While Windows asks, the calling thread keeps handling its windows'
/// messages – never call it on a UI thread in the middle of an event.
pub fn start_elevated(program: &Path, arguments: &std::ffi::OsStr, owner: isize) -> io::Result<Process> {
    sys::start_elevated(program, arguments, owner).map(Process)
}

/// The system's "Open with" chooser; it opens the file with the program
/// picked. (The verb "openas" does nothing on current Windows for files
/// that have a program already.) Modal: it blocks until it is closed, so
/// call it on a thread of its own. On Linux the desktop portal's chooser
/// (`org.freedesktop.portal.OpenURI`); the call returns once the portal
/// has the request. On macOS the system's "Choose Application" (asked with
/// AppleScript), then the file opened in the app chosen (`open -a`).
pub fn open_with_dialog(path: &Path) -> io::Result<()> {
    sys::open_with_dialog(path)
}

/// Whether [`open_with_dialog`] has a chooser to show: on Windows always;
/// on Linux when the desktop portal answers on the session bus (asked
/// once, then remembered – ask it off the UI thread first); on macOS
/// always; elsewhere never.
pub fn has_open_with() -> bool {
    sys::has_open_with()
}

/// The properties dialog of `path`; the shell shows it on a thread of its
/// own and returns at once. On Linux the file manager's
/// (`org.freedesktop.FileManager1.ShowItemProperties` over D-Bus), see
/// [`has_properties`]; on macOS the Finder's "Get Info" window (asked with
/// AppleScript where Platzwart may control the Finder, else by the
/// Finder's "Show Info" service).
pub fn properties(path: &Path) -> io::Result<()> {
    sys::properties(path)
}

/// Whether [`properties`] has a dialog to show: on Windows always; on Linux
/// when a file manager answers `org.freedesktop.FileManager1` on the
/// session bus, running or started by the bus when asked (asked once, then
/// remembered); on macOS always (the Finder); elsewhere never. The first
/// answer can take a moment: ask it off the UI thread first.
pub fn has_properties() -> bool {
    sys::has_properties()
}

/// Shows `path` selected in its folder in the desktop's file manager. On
/// Linux asks the file manager over D-Bus
/// (`org.freedesktop.FileManager1.ShowItems`, answered by Files/Nautilus,
/// Dolphin, Nemo, Caja, Thunar …); where none answers, the folder opens
/// with `xdg-open`. Elsewhere [`io::ErrorKind::Unsupported`] (on Windows
/// the app starts Explorer itself, on macOS gpui asks Finder).
///
/// Blocks for the round trip: call it on a background thread.
pub fn reveal(path: &Path) -> io::Result<()> {
    sys::reveal(path)
}

/// Starts `command` (output to nowhere) and lets it bring its window to
/// the front – for a program the user just asked for, like Explorer.
pub fn start_in_front(command: std::process::Command) -> io::Result<()> {
    sys::start_in_front(command)
}

/// Whether this process runs with administrator rights.
pub fn is_elevated() -> bool {
    sys::is_elevated()
}

/// Switches the backup privilege on for this process, if its token has it
/// (with administrator rights): folders then read whatever their
/// permissions say – System Volume Information, other users' folders.
/// Reading only: the restore privilege (writing past them) stays off.
/// `Ok(false)` if the token does not have it.
pub fn enable_backup_reading() -> io::Result<bool> {
    sys::enable_backup_reading()
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

/// The current user's registry (`HKEY_CURRENT_USER`, no administrator
/// rights needed), string values only – how an app puts itself into
/// Explorer's menus and verbs. `value: None` is a key's default value.
pub mod registry {
    use std::io;

    use crate::sys;

    /// The string `value` of `key`; `None` if either is missing.
    pub fn get(key: &str, value: Option<&str>) -> Option<String> {
        sys::registry::get(key, value)
    }

    /// Sets the string `value` of `key` to `data`, creating the key.
    pub fn set(key: &str, value: Option<&str>, data: &str) -> io::Result<()> {
        sys::registry::set(key, value, data)
    }

    /// Removes the `value` of `key`.
    pub fn delete_value(key: &str, value: Option<&str>) -> io::Result<()> {
        sys::registry::delete_value(key, value)
    }

    /// Removes `key` with everything below it.
    pub fn delete_tree(key: &str) -> io::Result<()> {
        sys::registry::delete_tree(key)
    }

    /// Tells Explorer that file or folder associations changed, so it reads
    /// its verbs again.
    pub fn associations_changed() {
        sys::registry::associations_changed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn needs_own_icon_by_extension() {
        assert!(needs_own_icon(Path::new(r"C:\Windows\explorer.exe")));
        assert!(needs_own_icon(Path::new(r"C:\x\Shortcut.LNK")));
        assert!(needs_own_icon(Path::new("favicon.ico")));
        assert!(needs_own_icon(Path::new("app.appref-ms")));
        assert!(!needs_own_icon(Path::new(r"C:\x\notes.txt")));
        assert!(!needs_own_icon(Path::new(r"C:\x\archive.tar.gz")));
        assert!(!needs_own_icon(Path::new(r"C:\x\no_extension")));
        assert!(!needs_own_icon(Path::new(r"C:\x\exe")));
    }

    /// Programs name themselves; other files say nothing.
    #[test]
    #[cfg(windows)]
    fn programs_name_themselves() {
        let windows = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:Windows"));
        let name = program_name(&windows.join("notepad.exe")).or_else(|| program_name(&windows.join("explorer.exe")));
        assert!(name.is_some_and(|n| !n.is_empty() && !n.contains('\0')), "a system program has a description");
        assert_eq!(program_name(&windows.join("win.ini")), None);
        assert_eq!(program_name(Path::new(r"C:gibt es nicht.exe")), None);
    }

    #[test]
    #[cfg(windows)]
    fn needs_own_icon_for_roots() {
        assert!(needs_own_icon(Path::new(r"C:\")));
        assert!(needs_own_icon(Path::new("D:")));
        assert!(needs_own_icon(Path::new(r"\\server\share\")));
        assert!(!needs_own_icon(Path::new(r"C:\Windows")));
        assert!(!needs_own_icon(Path::new(r"\")));
    }

    /// No backend – on systems other than Windows, Linux and macOS, which
    /// all have their own now: no icons, no file clipboard, no Explorer
    /// menu, no copy and move. (On macOS such a test would read the real
    /// pasteboard.)
    #[test]
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    fn everything_unsupported() {
        assert!(!needs_own_icon(Path::new("a.exe")));
        assert!(icon_for_extension("txt", IconSize::Small).is_none());
        assert!(folder_icon(IconSize::Small, false).is_none());
        assert!(files_from_clipboard().is_none());
        assert_eq!(ShellMenu::new(&[PathBuf::from("/tmp")], 0).err().map(|e| e.kind()), Some(io::ErrorKind::Unsupported));
        let err = file_operation(FileOp::Copy, &[], Path::new("."), OpUi::Silent).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
    }

    /// Linux has no Explorer menus or previews (the clipboard, the bus,
    /// xdg-open and the icon theme are never touched here – the icons are
    /// `icon_theme`'s tests).
    #[test]
    #[cfg(target_os = "linux")]
    fn linux_without_a_shell() {
        assert!(!needs_own_icon(Path::new("a.exe")));
        assert!(!PreviewPane::has_handler(Path::new("/tmp/a.pdf")));
        assert_eq!(ShellMenu::new(&[PathBuf::from("/tmp")], 0).err().map(|e| e.kind()), Some(io::ErrorKind::Unsupported));
        assert!(!can_paste_from_clipboard());
    }

    /// Linux and macOS copy and move themselves, whatever UI is asked for
    /// (in detail: `copy`'s tests).
    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn copies_and_moves_without_a_shell() {
        let dir = std::env::temp_dir().join(format!("platzwart-own-op-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        file_operation(FileOp::Copy, &[dir.join("a.txt")], &dir.join("ziel"), OpUi::Explorer).unwrap();
        file_operation_each(FileOp::Move, &[(dir.join("a.txt"), dir.join("ziel/b.txt"))], OpUi::Explorer).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("ziel/a.txt")).unwrap(), "a");
        assert_eq!(std::fs::read_to_string(dir.join("ziel/b.txt")).unwrap(), "a");
        assert!(!dir.join("a.txt").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A taken name gets a number before its ending.
    #[test]
    fn numbered_names() {
        assert_eq!(numbered(Path::new("a/Bericht.txt"), 2), Path::new("a/Bericht (2).txt"));
        assert_eq!(numbered(Path::new("a/.profile"), 3), Path::new("a/.profile (3)"));
        assert_eq!(numbered(Path::new("a/Ordner"), 2), Path::new("a/Ordner (2)"));
    }

    /// Off Windows a link is a symbolic link named like its target; a name
    /// taken gets a number, nothing is replaced.
    #[test]
    #[cfg(unix)]
    fn links_are_symbolic_links() {
        let dir = std::env::temp_dir().join(format!("platzwart-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("ziel")).unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        std::fs::write(dir.join("ziel/a.txt"), "schon da").unwrap();
        let link = create_link(&dir.join("a.txt"), &dir.join("ziel")).unwrap();
        assert_eq!(link, dir.join("ziel/a (2).txt"));
        assert_eq!(std::fs::read_link(&link).unwrap(), dir.join("a.txt"));
        assert_eq!(std::fs::read_to_string(dir.join("ziel/a.txt")).unwrap(), "schon da");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
