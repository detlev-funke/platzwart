//! "Console": shells inside the app, in tabs – PowerShell, PowerShell 7,
//! Command Prompt and Git Bash on Windows; the login shell, zsh, bash and
//! fish elsewhere. Each runs in a pseudo console (ConPTY on Windows);
//! `alacritty_terminal` keeps its screen and reads the escape sequences,
//! this panel draws the screen and sends keys the way a terminal does.
//!
//! Marking text with the mouse (double click: a word, triple: lines);
//! Ctrl+C copies a marking (else it interrupts), Ctrl+V pastes, a right
//! click copies a marking or pastes, like the Windows console. The wheel
//! and Shift+PgUp/PgDn scroll back. Tab and Shift+Tab go to the shell
//! (completion), not to the next control.
//! The tab shown can become a panel of its own (see `ConsolePanel::detach`),
//! its shell running on.

use std::borrow::Cow;
use std::cell::Cell as StdCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, LazyLock};

use alacritty_terminal::event::{Event as TermEvent, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::{Cell as TermCell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::settings;

impl EventEmitter<gpui_kit::component::dock::PanelEvent> for ConsolePanel {}

impl gpui_kit::component::dock::BasePanel for ConsolePanel {
    fn panel_name(&self) -> &'static str {
        if self.own { "console-own" } else { "console" }
    }
}

impl gpui_kit::component::dock::Panel for ConsolePanel {
    /// A console of its own is named after its shell (or what it calls itself).
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        let title = self.sessions.get(self.active).filter(|_| self.own).map(|s| s.title.clone());
        Some(title.unwrap_or_else(|| tr!("Console").to_string()).into())
    }

    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.tab_name(cx).unwrap_or_default()
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

pub enum ConsoleEvent {
    /// A tab became a panel of its own (to be put into the dock).
    Detached(Entity<ConsolePanel>),
    /// A console of its own lost its last tab: its panel may go.
    Emptied,
}

impl EventEmitter<ConsoleEvent> for ConsolePanel {}

/// Sessions are numbered across all consoles (a tab moves between them).
static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Space around the screen.
const PAD: f32 = 6.0;
const FONT_SIZE: f32 = 13.0;

// ----------------------------------------------------------------------------
// Shells

/// A shell the console can start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shell {
    pub name: String,
    program: PathBuf,
    args: Vec<String>,
}

/// The shells found on this computer, the usual one first.
pub fn shells() -> &'static [Shell] {
    static SHELLS: LazyLock<Vec<Shell>> = LazyLock::new(detect);
    &SHELLS
}

/// Where `program` is on `PATH` (Windows: pwsh.exe; Linux: the terminals).
#[cfg(not(target_os = "macos"))]
fn on_path(program: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")
        .and_then(|paths| std::env::split_paths(&paths).map(|dir| dir.join(program)).find(|p| p.is_file()))
}

fn detect() -> Vec<Shell> {
    let mut found: Vec<Shell> = Vec::new();
    let mut add = |name: &str, program: Option<PathBuf>, args: &[&str]| {
        if let Some(program) = program.filter(|p| p.is_file())
            && !found.iter().any(|s| s.program == program)
        {
            found.push(Shell { name: name.to_string(), program, args: args.iter().map(|a| a.to_string()).collect() });
        }
    };
    #[cfg(windows)]
    {
        let windows = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from("C:\\Windows"), PathBuf::from);
        let system = windows.join("System32");
        let programs = std::env::var_os("ProgramFiles").map_or_else(|| PathBuf::from("C:\\Program Files"), PathBuf::from);
        add("PowerShell", Some(system.join("WindowsPowerShell\\v1.0\\powershell.exe")), &["-NoLogo"]);
        add(
            "PowerShell 7",
            on_path("pwsh.exe").or_else(|| Some(programs.join("PowerShell\\7\\pwsh.exe"))),
            &["-NoLogo"],
        );
        add(tr!("Command Prompt"), Some(system.join("cmd.exe")), &[]);
        add("Git Bash", Some(programs.join("Git\\bin\\bash.exe")), &["--login", "-i"]);
    }
    #[cfg(not(windows))]
    {
        let named = |path: &Path| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if let Some(login) = std::env::var_os("SHELL").map(PathBuf::from) {
            add(&named(&login), Some(login.clone()), &["-l"]);
        }
        for path in ["/bin/zsh", "/bin/bash", "/opt/homebrew/bin/fish", "/usr/local/bin/fish", "/usr/bin/fish"] {
            let path = PathBuf::from(path);
            add(&named(&path), Some(path.clone()), &["-l"]);
        }
    }
    found
}

/// The shell new consoles start with: the one chosen last, else the first.
fn default_shell() -> Option<&'static Shell> {
    let chosen = settings::read(FILE).unwrap_or_default();
    let chosen = chosen.lines().find_map(|line| line.strip_prefix("shell=")).map(str::trim).unwrap_or_default();
    shells().iter().find(|s| s.name == chosen).or_else(|| shells().first())
}

fn remember_shell(shell: &Shell) {
    let _ = settings::write(FILE, &format!("shell={}\n", shell.name));
}

const FILE: &str = "konsole.txt";

/// Opens a terminal window of the system at `dir`: Windows Terminal where
/// installed, else the usual shell in a console window of its own; on macOS
/// the Terminal app; on Linux the desktop's own terminal (see
/// [`linux_terminal`]).
pub fn open_external(dir: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NEW_CONSOLE: u32 = 0x10;
        let terminal = std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Microsoft\\WindowsApps\\wt.exe"));
        if let Some(terminal) = terminal.filter(|t| t.exists()) {
            return std::process::Command::new(terminal).arg("-d").arg(dir).spawn().map(drop);
        }
        let shell = default_shell().ok_or_else(|| std::io::Error::other("no shell found"))?;
        std::process::Command::new(&shell.program)
            .args(&shell.args)
            .current_dir(dir)
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()
            .map(drop)
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").args(["-a", "Terminal"]).arg(dir).spawn().map(drop)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        let mut command = linux_terminal(dir, &desktop, &on_path)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no terminal program found"))?;
        let mut child = command.spawn()?;
        // Many hand the window to a server and end at once: reaped, so no
        // zombie stays behind.
        let _ = std::thread::Builder::new().name("terminal".into()).spawn(move || child.wait());
        Ok(())
    }
}

/// How a Linux terminal is told the folder to start in.
#[cfg(any(test, not(any(windows, target_os = "macos"))))]
enum StartsIn {
    /// `--flag=DIR`
    Joined(&'static str),
    /// `flags… DIR`
    Apart(&'static [&'static str]),
    /// Its working directory only.
    Here,
}

/// Linux terminals, the desktop's own first: `(program, desktops it
/// belongs to, how it starts in a folder)`. `x-terminal-emulator` is the
/// one chosen on Debian and Ubuntu.
#[cfg(any(test, not(any(windows, target_os = "macos"))))]
const TERMINALS: &[(&str, &[&str], StartsIn)] = &[
    ("x-terminal-emulator", &[], StartsIn::Here),
    ("ptyxis", &["gnome"], StartsIn::Joined("--working-directory=")),
    ("kgx", &["gnome"], StartsIn::Joined("--working-directory=")),
    ("gnome-terminal", &["gnome", "cinnamon", "x-cinnamon", "unity", "budgie"], StartsIn::Joined("--working-directory=")),
    ("konsole", &["kde"], StartsIn::Apart(&["--workdir"])),
    ("xfce4-terminal", &["xfce"], StartsIn::Joined("--working-directory=")),
    ("mate-terminal", &["mate"], StartsIn::Joined("--working-directory=")),
    ("qterminal", &["lxqt"], StartsIn::Apart(&["--workdir"])),
    ("lxterminal", &["lxde"], StartsIn::Joined("--working-directory=")),
    ("tilix", &[], StartsIn::Joined("--working-directory=")),
    ("alacritty", &[], StartsIn::Apart(&["--working-directory"])),
    ("kitty", &[], StartsIn::Apart(&["--directory"])),
    ("foot", &[], StartsIn::Joined("--working-directory=")),
    ("wezterm", &[], StartsIn::Apart(&["start", "--cwd"])),
    ("xterm", &[], StartsIn::Here),
];

/// The terminal to open at `dir` on Linux: one of the desktop's own
/// (`desktop`: `XDG_CURRENT_DESKTOP`, like `ubuntu:GNOME`), else the first
/// of the others `find` finds (on `PATH`); `None` if there is none.
#[cfg(any(test, not(any(windows, target_os = "macos"))))]
fn linux_terminal(dir: &Path, desktop: &str, find: &dyn Fn(&str) -> Option<PathBuf>) -> Option<std::process::Command> {
    let desktop = desktop.to_lowercase();
    let ours = |of: &[&str]| desktop.split(':').any(|d| of.contains(&d));
    let (own, others): (Vec<_>, Vec<_>) = TERMINALS.iter().partition(|(_, of, _)| ours(of));
    own.into_iter().chain(others).find_map(|(name, _, starts)| {
        let mut command = std::process::Command::new(find(name)?);
        match starts {
            StartsIn::Joined(flag) => {
                let mut arg = std::ffi::OsString::from(flag);
                arg.push(dir);
                command.arg(arg);
            }
            StartsIn::Apart(flags) => {
                command.args(*flags).arg(dir);
            }
            StartsIn::Here => {}
        }
        command.current_dir(dir).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        Some(command)
    })
}

// ----------------------------------------------------------------------------
// Sessions

/// Hands the terminal's events to the panel (from the reading thread).
#[derive(Clone)]
struct Listener(async_channel::Sender<TermEvent>);

impl EventListener for Listener {
    fn send_event(&self, event: TermEvent) {
        let _ = self.0.try_send(event);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Size {
    columns: usize,
    lines: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

/// A terminal fed by a shell: its screen, where its input goes, its events.
type Started = (Arc<FairMutex<Term<Listener>>>, EventLoopSender, async_channel::Receiver<TermEvent>);

/// Starts `shell` at `dir` in a pseudo console of `size`.
fn spawn_shell(shell: &Shell, dir: &Path, size: Size, window_size: WindowSize, id: u64) -> std::io::Result<Started> {
    let (tx, rx) = async_channel::unbounded();
    let program = shell.program.to_string_lossy().into_owned();
    // On Windows the program goes into the command line as it is: quoted,
    // or `C:\Program Files\PowerShell\7\pwsh.exe` starts a `C:\Program.exe`
    // someone put there.
    #[cfg(windows)]
    let program = format!("\"{program}\"");
    // Windows has more fields (how arguments are escaped); elsewhere
    // there are none left over.
    #[cfg_attr(not(windows), allow(clippy::needless_update))]
    let options = tty::Options {
        shell: Some(tty::Shell::new(program, shell.args.clone())),
        working_directory: Some(dir.to_path_buf()),
        drain_on_exit: true,
        env: HashMap::new(),
        ..Default::default()
    };
    let pty = tty::new(&options, window_size, id)?;
    let term = Arc::new(FairMutex::new(Term::new(Config::default(), &size, Listener(tx.clone()))));
    let event_loop = EventLoop::new(term.clone(), Listener(tx), pty, true, false)?;
    let sender = event_loop.channel();
    event_loop.spawn();
    Ok((term, sender, rx))
}

/// Passes what the terminal of session `id` tells on to the console
/// showing it.
fn listen(id: u64, rx: async_channel::Receiver<TermEvent>, cx: &mut Context<ConsolePanel>) -> Task<()> {
    cx.spawn(async move |this, cx| {
        while let Ok(event) = rx.recv().await {
            let mut events = vec![event];
            while let Ok(more) = rx.try_recv() {
                events.push(more);
            }
            let handled = this.update(cx, |this, cx| {
                for event in events {
                    this.on_event(id, event, cx);
                }
                cx.notify();
            });
            if handled.is_err() {
                break;
            }
        }
    })
}

struct Session {
    id: u64,
    shell: Shell,
    title: String,
    term: Arc<FairMutex<Term<Listener>>>,
    sender: EventLoopSender,
    size: Size,
    /// The shell has ended; the screen stays until the tab is closed.
    ended: bool,
    /// What the terminal tells (title, end …), for the console showing it.
    events: async_channel::Receiver<TermEvent>,
    /// Passes `events` on to that console.
    _listening: Task<()>,
}

impl Session {
    fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        if !self.ended {
            let _ = self.sender.send(Msg::Input(bytes.into()));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.sender.send(Msg::Shutdown);
    }
}

/// Font and cell measures of the screen.
#[derive(Clone)]
struct Metrics {
    font: Font,
    font_size: Pixels,
    cell_width: Pixels,
    line_height: Pixels,
}

fn metrics(window: &mut Window, cx: &App) -> Metrics {
    // The theme's monospace family: Consolas, Menlo, DejaVu Sans Mono – or
    // one installed in its place (gpui would stop at a missing one).
    let font = font(cx.theme().mono_font_family.clone());
    let font_size = crate::zoom::scaled(FONT_SIZE, cx);
    let text = window.text_system();
    let id = text.resolve_font(&font);
    let cell_width = text.advance(id, font_size, 'm').map(|s| s.width).unwrap_or(font_size * 0.6);
    Metrics { font, font_size, cell_width, line_height: (font_size * 1.3).round() }
}

// ----------------------------------------------------------------------------
// The panel

/// The folder the app shows, asked for when a console starts.
pub type FolderSource = Rc<dyn Fn(&App) -> Option<PathBuf>>;

pub struct ConsolePanel {
    focus: FocusHandle,
    sessions: Vec<Session>,
    active: usize,
    /// A panel of its own, made from a tab of another (see `detach`).
    own: bool,
    /// Tells the folder the app shows: where consoles started here begin.
    folder_of: Option<FolderSource>,
    /// Where the screen was drawn last (window coordinates).
    area: Rc<StdCell<Option<Bounds<Pixels>>>>,
    /// Scrolling by less than a line adds up.
    scrolled: f32,
    message: Option<String>,
    /// Tab and Shift+Tab (`true`) as they reached the console.
    #[cfg(test)]
    tabs: Vec<bool>,
}

actions!(console, [SendTab, SendBackTab]);

/// Tab and Shift+Tab go to the shell (completion), not to the next
/// control: bound in the console, they come before the window's own.
fn bind_tab(cx: &mut App) {
    struct Bound;
    impl Global for Bound {}
    if cx.has_global::<Bound>() {
        return;
    }
    cx.set_global(Bound);
    cx.bind_keys([
        KeyBinding::new("tab", SendTab, Some("Console")),
        KeyBinding::new("shift-tab", SendBackTab, Some("Console")),
    ]);
}

impl ConsolePanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        bind_tab(cx);
        Self {
            #[cfg(test)]
            tabs: Vec::new(),
            focus: cx.focus_handle(),
            sessions: Vec::new(),
            active: 0,
            own: false,
            folder_of: None,
            area: Rc::new(StdCell::new(None)),
            scrolled: 0.,
            message: None,
        }
    }

    /// Where to ask for the folder the app shows (consoles started from
    /// the panel begin there).
    pub fn set_folder_source(&mut self, source: FolderSource) {
        self.folder_of = Some(source);
    }

    fn current_folder(&self, cx: &App) -> PathBuf {
        self.folder_of.as_ref().and_then(|source| source(cx)).unwrap_or_else(home)
    }

    pub fn has_sessions(&self) -> bool {
        !self.sessions.is_empty()
    }

    /// Whether a console has the keyboard (the app's shortcuts stay away then).
    pub fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    /// A new console tab with the usual shell at `dir`, with the keyboard.
    pub fn open_at(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        match default_shell().cloned() {
            Some(shell) => self.start(shell, dir, window, cx),
            None => self.message = Some(tr!("No shell found.").into()),
        }
        cx.notify();
    }

    pub(crate) fn start(&mut self, shell: Shell, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let dir = if dir.is_dir() { dir } else { home() };
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let m = metrics(window, cx);
        let size = self.fitting_size(&m).unwrap_or(Size { columns: 100, lines: 24 });
        let (term, sender, rx) = match spawn_shell(&shell, &dir, size, window_size(size, &m), id) {
            Ok(started) => started,
            Err(err) => {
                self.message = Some(tr!("{shell} could not be started: {error}", shell = shell.name, error = err));
                return;
            }
        };
        let listening = listen(id, rx.clone(), cx);
        self.message = None;
        self.sessions.push(Session {
            id,
            title: shell.name.clone(),
            shell,
            term,
            sender,
            size,
            ended: false,
            events: rx,
            _listening: listening,
        });
        self.active = self.sessions.len() - 1;
        self.focus.focus(window, cx);
    }

    fn on_event(&mut self, id: u64, event: TermEvent, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.iter_mut().find(|s| s.id == id) else { return };
        match event {
            TermEvent::Title(title) => session.title = title,
            TermEvent::ResetTitle => session.title = session.shell.name.clone(),
            TermEvent::PtyWrite(text) => session.write(text.into_bytes()),
            TermEvent::ClipboardStore(_, text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            TermEvent::ClipboardLoad(_, format) => {
                let text = cx.read_from_clipboard().and_then(|c| c.text()).unwrap_or_default();
                session.write(format(&text).into_bytes());
            }
            TermEvent::ColorRequest(index, format) => {
                let dark = cx.theme().mode.is_dark();
                let colors = session.term.lock().colors()[index];
                let rgb = colors.unwrap_or_else(|| palette_rgb(index, dark, cx));
                session.write(format(rgb).into_bytes());
            }
            TermEvent::TextAreaSizeRequest(format) => {
                let size = session.size;
                let text = format(WindowSize { num_lines: size.lines as u16, num_cols: size.columns as u16, cell_width: 8, cell_height: 16 });
                session.write(text.into_bytes());
            }
            TermEvent::ChildExit(_) | TermEvent::Exit => session.ended = true,
            _ => {}
        }
    }

    pub(crate) fn close(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.sessions.len() {
            self.sessions.remove(ix);
            self.active = self.active.min(self.sessions.len().saturating_sub(1));
            if self.own && self.sessions.is_empty() {
                cx.emit(ConsoleEvent::Emptied);
            }
            cx.notify();
        }
    }

    /// Tab `ix` becomes a panel of its own, the shell running on (the app
    /// puts it into the dock).
    pub(crate) fn detach(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix >= self.sessions.len() {
            return;
        }
        let session = self.sessions.remove(ix);
        self.active = self.active.min(self.sessions.len().saturating_sub(1));
        let folder_of = self.folder_of.clone();
        let panel = cx.new(|cx| {
            let mut panel = ConsolePanel::new(cx);
            panel.own = true;
            panel.folder_of = folder_of;
            panel.adopt(session, cx);
            panel
        });
        cx.emit(ConsoleEvent::Detached(panel));
        if self.own && self.sessions.is_empty() {
            cx.emit(ConsoleEvent::Emptied);
        }
        cx.notify();
    }

    /// A tab from another console: what its terminal tells comes here now.
    fn adopt(&mut self, mut session: Session, cx: &mut Context<Self>) {
        session._listening = listen(session.id, session.events.clone(), cx);
        self.sessions.push(session);
        self.active = self.sessions.len() - 1;
        cx.notify();
    }

    /// The keyboard to this console.
    pub fn give_focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    /// How many columns and lines fit the area drawn last.
    fn fitting_size(&self, m: &Metrics) -> Option<Size> {
        let area = self.area.get()?;
        let columns = ((area.size.width - px(2. * PAD)) / m.cell_width).floor().max(2.) as usize;
        let lines = ((area.size.height - px(2. * PAD)) / m.line_height).floor().max(1.) as usize;
        Some(Size { columns, lines })
    }

    /// Gives the shell the size of the panel.
    fn fit(&mut self, m: &Metrics) {
        let Some(size) = self.fitting_size(m) else { return };
        let Some(session) = self.sessions.get_mut(self.active) else { return };
        if session.size != size {
            session.size = size;
            session.term.lock().resize(size);
            let _ = session.sender.send(Msg::Resize(window_size(size, m)));
        }
    }

    // --- keyboard and mouse ----------------------------------------------------

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.get(self.active) else { return };
        let k = &event.keystroke;
        let m = k.modifiers;
        let ctrl = m.control || m.platform;
        let key = k.key.as_str();
        cx.stop_propagation();
        if ctrl && key == "c" && (m.shift || session.term.lock().selection.is_some()) {
            self.copy(cx);
            return;
        }
        if ctrl && key == "v" {
            self.paste(cx);
            return;
        }
        if m.shift && matches!(key, "pageup" | "pagedown") {
            let page = session.size.lines as i32 - 1;
            session.term.lock().scroll_display(Scroll::Delta(if key == "pageup" { page } else { -page }));
            cx.notify();
            return;
        }
        self.type_key(k, cx);
        let _ = window;
    }

    /// The key to the shell of the tab shown, as a terminal sends it.
    fn type_key(&mut self, k: &Keystroke, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.get(self.active) else { return };
        let app_cursor = session.term.lock().mode().contains(TermMode::APP_CURSOR);
        if let Some(bytes) = key_bytes(k, app_cursor) {
            {
                let mut term = session.term.lock();
                term.scroll_display(Scroll::Bottom);
                term.selection = None;
            }
            session.write(bytes);
            cx.notify();
        }
    }

    /// [Tab] (Shift: `back`) to the shell – with none started yet, the
    /// window's own: to the next control.
    fn send_tab(&mut self, back: bool, cx: &mut Context<Self>) {
        #[cfg(test)]
        self.tabs.push(back);
        if self.sessions.is_empty() {
            cx.propagate();
            return;
        }
        let modifiers = Modifiers { shift: back, ..Modifiers::default() };
        self.type_key(&Keystroke { modifiers, key: "tab".into(), key_char: None }, cx);
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.get(self.active) else { return };
        let mut term = session.term.lock();
        if let Some(text) = term.selection_to_string().filter(|t| !t.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        term.selection = None;
        cx.notify();
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.get(self.active) else { return };
        let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) else { return };
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        let bracketed = session.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        let text = if bracketed { format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")) } else { text };
        session.term.lock().scroll_display(Scroll::Bottom);
        session.write(text.into_bytes());
    }

    /// The grid cell under a window position, and which half of it.
    fn grid_point(&self, position: Point<Pixels>, m: &Metrics) -> Option<(GridPoint, Side)> {
        let area = self.area.get()?;
        let session = self.sessions.get(self.active)?;
        let x = f32::from(position.x - area.origin.x - px(PAD)).max(0.) / f32::from(m.cell_width);
        let y = f32::from(position.y - area.origin.y - px(PAD)).max(0.) / f32::from(m.line_height);
        let column = (x.floor() as usize).min(session.size.columns.saturating_sub(1));
        let line = (y.floor() as usize).min(session.size.lines.saturating_sub(1));
        let side = if x.fract() < 0.5 { Side::Left } else { Side::Right };
        let offset = session.term.lock().grid().display_offset() as i32;
        Some((GridPoint::new(Line(line as i32 - offset), Column(column)), side))
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        let m = metrics(window, cx);
        let Some((point, side)) = self.grid_point(event.position, &m) else { return };
        let Some(session) = self.sessions.get(self.active) else { return };
        let kind = match event.click_count {
            2 => SelectionType::Semantic,
            3.. => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        session.term.lock().selection = Some(Selection::new(kind, point, side));
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let m = metrics(window, cx);
        let Some((point, side)) = self.grid_point(event.position, &m) else { return };
        let Some(session) = self.sessions.get(self.active) else { return };
        if let Some(selection) = session.term.lock().selection.as_mut() {
            selection.update(point, side);
        }
        cx.notify();
    }

    /// A right click copies what is marked, or else pastes.
    fn right_click(&mut self, cx: &mut Context<Self>) {
        let marked = self.sessions.get(self.active).is_some_and(|s| s.term.lock().selection.is_some());
        if marked { self.copy(cx) } else { self.paste(cx) }
    }

    fn scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = metrics(window, cx);
        let Some(session) = self.sessions.get(self.active) else { return };
        self.scrolled += f32::from(event.delta.pixel_delta(m.line_height).y) / f32::from(m.line_height);
        let lines = self.scrolled.trunc() as i32;
        if lines == 0 {
            return;
        }
        self.scrolled -= lines as f32;
        let mode = *session.term.lock().mode();
        if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
            // Full-screen programs (less, vim) get arrow keys instead.
            let key: &[u8] = match (lines > 0, mode.contains(TermMode::APP_CURSOR)) {
                (true, true) => b"\x1bOA",
                (true, false) => b"\x1b[A",
                (false, true) => b"\x1bOB",
                (false, false) => b"\x1b[B",
            };
            session.write(key.repeat(lines.unsigned_abs() as usize));
        } else {
            session.term.lock().scroll_display(Scroll::Delta(lines));
        }
        cx.notify();
    }

    // --- drawing ---------------------------------------------------------------

    fn render_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let m = metrics(window, cx);
        self.fit(&m);
        let theme = cx.theme().clone();
        let dark = theme.mode.is_dark();
        let focused = self.focus.is_focused(window);
        let Some(session) = self.sessions.get(self.active) else { return div().into_any_element() };
        let screen = {
            let term = session.term.lock();
            let palette =
                Palette { colors: term.colors(), dark, foreground: theme.foreground, background: theme.background, selection: theme.selection, cx };
            build_screen(&term, session.size.lines, &palette, &m.font)
        };
        let (cursor_row, cursor_column, cursor_shape, cursor_char) = screen.cursor;

        let rows: Vec<AnyElement> = screen
            .lines
            .into_iter()
            .map(|line| {
                let (text, runs) = line.finish();
                div().h(m.line_height).whitespace_nowrap().child(StyledText::new(text).with_runs(runs)).into_any_element()
            })
            .collect();
        let cursor_color = theme.foreground;
        let cursor = (cursor_shape != CursorShape::Hidden && cursor_row >= 0 && (cursor_row as usize) < session.size.lines).then(|| {
            let left = px(PAD) + m.cell_width * cursor_column as f32;
            let top = px(PAD) + m.line_height * cursor_row as f32;
            let base = div().absolute().left(left).top(top);
            match (focused, cursor_shape) {
                (true, CursorShape::Beam) => base.w(px(2.)).h(m.line_height).bg(cursor_color),
                (true, CursorShape::Underline) => base.top(top + m.line_height - px(2.)).w(m.cell_width).h(px(2.)).bg(cursor_color),
                (true, _) => base
                    .w(m.cell_width)
                    .h(m.line_height)
                    .bg(cursor_color)
                    .text_color(theme.background)
                    .child(cursor_char.to_string()),
                (false, _) => base.w(m.cell_width).h(m.line_height).border_1().border_color(cursor_color.opacity(0.7)),
            }
        });
        let area = self.area.clone();
        div()
            .id("console-screen")
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .p(px(PAD))
            .bg(theme.background)
            .font(m.font.clone())
            .text_size(m.font_size)
            .line_height(m.line_height)
            .text_color(theme.foreground)
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, window, cx| this.mouse_down(event, window, cx)))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| this.mouse_move(event, window, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|this, _: &MouseDownEvent, window, cx| {
                this.focus.focus(window, cx);
                this.right_click(cx);
            }))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| this.scroll(event, window, cx)))
            .children(rows)
            .children(cursor)
            .child(canvas(move |bounds, _, _| area.set(Some(bounds)), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
            .into_any_element()
    }

    fn render_tabs(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, active_bg) = (theme.muted_foreground, theme.list_active);
        let tabs: Vec<AnyElement> = self
            .sessions
            .iter()
            .enumerate()
            .map(|(ix, session)| {
                let title = session.title.clone();
                let title = if session.ended { format!("{title} – {}", tr!("ended")) } else { title };
                h_flex()
                    .id(("console-tab", ix))
                    .max_w(px(220.))
                    .gap_1()
                    .pl_2()
                    .pr_0p5()
                    .rounded_md()
                    .text_xs()
                    .cursor_pointer()
                    .when(ix == self.active, |this| this.bg(active_bg))
                    .when(session.ended, |this| this.text_color(muted))
                    .child(Icon::new(IconName::SquareTerminal).xsmall())
                    .child(div().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(title))
                    // The tab shown may become a panel of its own (not the
                    // only one of a panel of its own: it is one already).
                    .when(ix == self.active && (!self.own || self.sessions.len() > 1), |this| {
                        this.child(
                            Button::new(("console-detach", ix))
                                .xsmall()
                                .ghost()
                                .icon(Icon::new(IconName::AppWindow))
                                .tooltip(tr!("Into a panel of its own"))
                                .on_click(cx.listener(move |this, _, _, cx| this.detach(ix, cx))),
                        )
                    })
                    .child(
                        Button::new(("console-close", ix))
                            .xsmall()
                            .ghost()
                            .icon(Icon::new(IconName::X))
                            .tooltip(tr!("Close"))
                            .on_click(cx.listener(move |this, _, _, cx| this.close(ix, cx))),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.active = ix;
                        this.focus.focus(window, cx);
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        let weak = cx.entity().downgrade();
        let new_tab = Button::new("console-new")
            .xsmall()
            .ghost()
            .icon(Icon::new(IconName::Plus))
            .tooltip(tr!("New console – the shell is remembered"))
            .dropdown_menu(move |menu, _, _| {
                let current = default_shell().map(|s| s.name.clone());
                shells().iter().fold(menu, |menu, shell| {
                    let weak = weak.clone();
                    let shell = shell.clone();
                    menu.item(
                        PopupMenuItem::new(shell.name.clone())
                            .checked(current.as_ref() == Some(&shell.name))
                            .on_click(move |_, window, cx| {
                                remember_shell(&shell);
                                weak.update(cx, |this, cx| {
                                    let dir = this.current_folder(cx);
                                    this.start(shell.clone(), dir, window, cx);
                                    cx.notify();
                                })
                                .ok();
                            }),
                    )
                })
            });
        let external = Button::new("console-external")
            .xsmall()
            .ghost()
            .icon(Icon::new(IconName::ExternalLink))
            .tooltip(tr!("Open the folder in a terminal window"))
            .on_click(cx.listener(|this, _, _, cx| {
                let dir = this.current_folder(cx);
                if let Err(err) = open_external(&dir) {
                    this.message = Some(err.to_string());
                    cx.notify();
                }
            }));
        h_flex()
            .id("console-tabs")
            .flex_shrink_0()
            .gap_1()
            .px_1()
            .py_0p5()
            .border_b_1()
            .border_color(theme.border)
            .overflow_x_scroll()
            .children(tabs)
            .child(new_tab)
            .child(div().flex_1())
            .child(external)
    }
}

fn home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map_or_else(|| PathBuf::from("."), PathBuf::from)
}

fn window_size(size: Size, m: &Metrics) -> WindowSize {
    WindowSize {
        num_lines: size.lines as u16,
        num_cols: size.columns as u16,
        cell_width: f32::from(m.cell_width).round() as u16,
        cell_height: f32::from(m.line_height).round() as u16,
    }
}

impl Focusable for ConsolePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ConsolePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let body = if self.sessions.is_empty() {
            let buttons: Vec<AnyElement> = shells()
                .iter()
                .enumerate()
                .map(|(ix, shell)| {
                    let shell = shell.clone();
                    Button::new(("console-start", ix))
                        .small()
                        .icon(Icon::new(IconName::SquareTerminal))
                        .label(shell.name.clone())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            remember_shell(&shell);
                            let dir = this.current_folder(cx);
                            this.start(shell.clone(), dir, window, cx);
                            cx.notify();
                        }))
                        .into_any_element()
                })
                .collect();
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_3()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(tr!("A console in the folder shown – choose the shell:"))
                .child(h_flex().gap_2().flex_wrap().justify_center().children(buttons))
                .into_any_element()
        } else {
            self.render_screen(window, cx)
        };
        let message = self.message.clone();
        v_flex()
            .id("console-panel")
            .key_context("Console")
            .track_focus(&self.focus)
            .size_full()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.on_key(event, window, cx)))
            .on_action(cx.listener(|this, _: &SendTab, _, cx| this.send_tab(false, cx)))
            .on_action(cx.listener(|this, _: &SendBackTab, _, cx| this.send_tab(true, cx)))
            .when(!self.sessions.is_empty(), |this| this.child(self.render_tabs(cx)))
            .children(message.map(|text| div().px_2().py_1().text_xs().text_color(theme.danger).child(text)))
            .child(body)
    }
}

// ----------------------------------------------------------------------------
// Colors and lines

/// Windows Terminal's "Campbell" (dark) and "One Half Light" (light).
const DARK: [u32; 16] = [
    0x0C0C0C, 0xC50F1F, 0x13A10E, 0xC19C00, 0x3B78FF, 0x881798, 0x3A96DD, 0xCCCCCC, 0x767676, 0xE74856, 0x16C60C, 0xF9F1A5,
    0x3B78FF, 0xB4009E, 0x61D6D6, 0xF2F2F2,
];
const LIGHT: [u32; 16] = [
    0x383A42, 0xE45649, 0x50A14F, 0xC18301, 0x0184BC, 0xA626A4, 0x0997B3, 0xA0A1A7, 0x4F525D, 0xDF6C75, 0x98C379, 0xE4C07A,
    0x61AFEF, 0xC577DD, 0x56B5C1, 0x1E1E1E,
];

/// The color of palette entry `index` (0–255; above: foreground and background).
fn palette_rgb(index: usize, dark: bool, cx: &App) -> Rgb {
    let hex = |v: u32| Rgb { r: (v >> 16) as u8, g: (v >> 8) as u8, b: v as u8 };
    match index {
        0..16 => hex(if dark { DARK[index] } else { LIGHT[index] }),
        16..232 => {
            // The 6×6×6 cube.
            let i = index - 16;
            let level = |v: usize| if v == 0 { 0 } else { (55 + v * 40) as u8 };
            Rgb { r: level(i / 36), g: level(i / 6 % 6), b: level(i % 6) }
        }
        232..256 => {
            let v = (8 + (index - 232) * 10) as u8;
            Rgb { r: v, g: v, b: v }
        }
        _ => {
            let theme = cx.theme();
            let color = if index == NamedColor::Background as usize { theme.background } else { theme.foreground };
            let rgba = color.to_rgb();
            let channel = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
            Rgb { r: channel(rgba.r), g: channel(rgba.g), b: channel(rgba.b) }
        }
    }
}

fn hsla_of(rgb: Rgb) -> Hsla {
    gpui_kit::rgb((u32::from(rgb.r) << 16) | (u32::from(rgb.g) << 8) | u32::from(rgb.b)).into()
}

#[derive(Clone, Copy, PartialEq)]
struct Style {
    fg: Hsla,
    bg: Option<Hsla>,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
}

struct Palette<'a> {
    colors: &'a Colors,
    dark: bool,
    foreground: Hsla,
    background: Hsla,
    selection: Hsla,
    cx: &'a App,
}

impl Palette<'_> {
    fn color(&self, color: Color) -> Option<Hsla> {
        match color {
            Color::Spec(rgb) => Some(hsla_of(rgb)),
            Color::Indexed(index) => {
                let index = usize::from(index);
                Some(hsla_of(self.colors[index].unwrap_or_else(|| palette_rgb(index, self.dark, self.cx))))
            }
            Color::Named(name) => {
                let index = name as usize;
                if let Some(rgb) = self.colors[index] {
                    return Some(hsla_of(rgb));
                }
                match name {
                    NamedColor::Foreground | NamedColor::BrightForeground => Some(self.foreground),
                    NamedColor::Background => None,
                    NamedColor::DimForeground => Some(self.foreground.opacity(0.7)),
                    _ if index < 16 => Some(hsla_of(palette_rgb(index, self.dark, self.cx))),
                    // Dim colors: the normal ones, fainter.
                    _ if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&index) => {
                        Some(hsla_of(palette_rgb(index - NamedColor::DimBlack as usize, self.dark, self.cx)).opacity(0.7))
                    }
                    _ => Some(self.foreground),
                }
            }
        }
    }

    fn style(&self, cell: &TermCell, selected: bool) -> Style {
        let mut fg = self.color(cell.fg).unwrap_or(self.foreground);
        let mut bg = self.color(cell.bg);
        if cell.flags.contains(Flags::INVERSE) {
            let old_fg = fg;
            fg = bg.unwrap_or(self.background);
            bg = Some(old_fg);
        }
        if cell.flags.contains(Flags::DIM) {
            fg = fg.opacity(0.7);
        }
        if cell.flags.contains(Flags::HIDDEN) {
            fg = bg.unwrap_or(self.background);
        }
        if selected {
            bg = Some(self.selection);
        }
        Style {
            fg,
            bg,
            bold: cell.flags.contains(Flags::BOLD),
            italic: cell.flags.contains(Flags::ITALIC),
            underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
            strike: cell.flags.contains(Flags::STRIKEOUT),
        }
    }
}

/// What a screen shows: its lines and the cursor (line, column, shape, the
/// character under it).
struct Screen {
    lines: Vec<LineBuilder>,
    cursor: (i32, usize, CursorShape, char),
}

/// The visible part of the terminal (scrolled back or not) as styled lines.
fn build_screen(term: &Term<Listener>, screen_lines: usize, palette: &Palette, font: &Font) -> Screen {
    let content = term.renderable_content();
    let offset = content.display_offset as i32;
    let selection = content.selection;
    let cursor = content.cursor;
    let mut lines: Vec<LineBuilder> = (0..screen_lines).map(|_| LineBuilder::default()).collect();
    let mut cursor_char = ' ';
    for indexed in content.display_iter {
        let Some(line) = usize::try_from(indexed.point.line.0 + offset).ok().and_then(|r| lines.get_mut(r)) else { continue };
        let cell = indexed.cell;
        if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }
        if indexed.point == cursor.point {
            cursor_char = cell.c;
        }
        let selected = selection.is_some_and(|s| s.contains(indexed.point));
        line.push(cell, palette.style(cell, selected), font);
    }
    Screen { lines, cursor: (cursor.point.line.0 + offset, cursor.point.column.0, cursor.shape, cursor_char) }
}

/// One screen line as text and styled runs.
#[derive(Default)]
struct LineBuilder {
    text: String,
    runs: Vec<(usize, Style)>,
    /// Bytes up to the last cell that shows something (trailing blanks are left out).
    shown: usize,
    font: Option<Font>,
}

impl LineBuilder {
    fn push(&mut self, cell: &TermCell, style: Style, font: &Font) {
        if self.font.is_none() {
            self.font = Some(font.clone());
        }
        let before = self.text.len();
        self.text.push(if cell.c == '\0' { ' ' } else { cell.c });
        if let Some(extra) = cell.zerowidth() {
            self.text.extend(extra.iter());
        }
        let len = self.text.len() - before;
        match self.runs.last_mut() {
            Some((run_len, last)) if *last == style => *run_len += len,
            _ => self.runs.push((len, style)),
        }
        if cell.c != ' ' || style.bg.is_some() || style.underline {
            self.shown = self.text.len();
        }
    }

    fn finish(self) -> (SharedString, Vec<TextRun>) {
        let mut text = self.text;
        text.truncate(self.shown);
        let base = self.font.unwrap_or_else(|| font("monospace"));
        let mut left = text.len();
        let mut runs = Vec::new();
        for (len, style) in self.runs {
            if left == 0 {
                break;
            }
            let len = len.min(left);
            left -= len;
            let mut font = base.clone();
            if style.bold {
                font.weight = FontWeight::BOLD;
            }
            if style.italic {
                font.style = FontStyle::Italic;
            }
            runs.push(TextRun {
                len,
                font,
                color: style.fg,
                background_color: style.bg,
                underline: style.underline.then(|| UnderlineStyle { thickness: px(1.), color: Some(style.fg), wavy: false }),
                strikethrough: style.strike.then(|| StrikethroughStyle { thickness: px(1.), color: Some(style.fg) }),
            });
        }
        (text.into(), runs)
    }
}

// ----------------------------------------------------------------------------
// Keys

/// What a terminal sends for a key: text, control characters, escape
/// sequences (`app_cursor`: the arrow keys' application mode).
fn key_bytes(k: &Keystroke, app_cursor: bool) -> Option<Vec<u8>> {
    let m = k.modifiers;
    let ctrl = m.control;
    // xterm's modifier parameter: 1 + shift + 2·alt + 4·ctrl.
    let param = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(ctrl);
    let cursor = |letter: char| -> Vec<u8> {
        if param > 1 {
            format!("\x1b[1;{param}{letter}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{letter}").into_bytes()
        } else {
            format!("\x1b[{letter}").into_bytes()
        }
    };
    let tilde = |code: u8| -> Vec<u8> {
        if param > 1 { format!("\x1b[{code};{param}~").into_bytes() } else { format!("\x1b[{code}~").into_bytes() }
    };
    let bytes = match k.key.as_str() {
        "enter" => b"\r".to_vec(),
        "backspace" if ctrl => vec![0x08],
        "backspace" => vec![0x7f],
        "tab" if m.shift => b"\x1b[Z".to_vec(),
        "tab" => b"\t".to_vec(),
        "escape" => vec![0x1b],
        "up" => cursor('A'),
        "down" => cursor('B'),
        "right" => cursor('C'),
        "left" => cursor('D'),
        "home" => cursor('H'),
        "end" => cursor('F'),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" => b"\x1bOP".to_vec(),
        "f2" => b"\x1bOQ".to_vec(),
        "f3" => b"\x1bOR".to_vec(),
        "f4" => b"\x1bOS".to_vec(),
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        key if ctrl && !m.alt => {
            // Control characters: Ctrl+A … Ctrl+Z and a few signs.
            let c = key.chars().next().filter(|_| key.chars().count() == 1)?;
            match c.to_ascii_lowercase() {
                c @ 'a'..='z' => vec![c as u8 - b'a' + 1],
                '@' | ' ' | '2' => vec![0],
                '[' | '3' => vec![0x1b],
                '\\' | '4' => vec![0x1c],
                ']' | '5' => vec![0x1d],
                '^' | '6' => vec![0x1e],
                '_' | '-' | '7' => vec![0x1f],
                _ => return None,
            }
        }
        _ => {
            let text = k.key_char.clone().filter(|t| !t.is_empty())?;
            // Alt with a key: Escape before it (AltGr arrives as text).
            if m.alt && !ctrl { [vec![0x1b], text.into_bytes()].concat() } else { text.into_bytes() }
        }
    };
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::{key_bytes, palette_rgb};
    use gpui_kit::Keystroke;

    fn keys(text: &'static str, app_cursor: bool) -> Option<Vec<u8>> {
        key_bytes(&Keystroke::parse(text).unwrap(), app_cursor)
    }

    /// [Tab] and Shift+[Tab] in the console come to it (for the shell),
    /// not to the window, which would go to the next control (drawn in a
    /// window never shown, without a shell).
    #[gpui_kit::test]
    fn tab_reaches_the_console(cx: &mut gpui_kit::TestAppContext) {
        use super::ConsolePanel;
        use gpui_kit::{AppContext as _, Focusable as _, VisualTestContext};
        cx.update(gpui_kit::init);
        let console = cx.new(ConsolePanel::new);
        let window = cx.add_window({
            let console = console.clone();
            move |window, cx| gpui_kit::base::Root::new(console, window, cx)
        });
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let focus = |cx: &mut VisualTestContext| cx.update(|window, cx| window.focus(&console.read(cx).focus_handle(cx), cx));
        focus(cx);
        cx.simulate_keystrokes("tab");
        focus(cx);
        cx.simulate_keystrokes("shift-tab");
        assert_eq!(console.read_with(cx, |c, _| c.tabs.clone()), [false, true]);
    }

    /// On Linux "Open terminal" takes the desktop's own terminal, started
    /// in the folder (each told it its own way), else the one Debian has
    /// chosen, else the first one there – nothing is started here.
    #[test]
    fn the_desktops_own_terminal() {
        use std::ffi::OsStr;
        use std::path::{Path, PathBuf};
        let dir = Path::new("/home/jan/Daten, alt");
        let there = |names: &'static [&'static str]| {
            move |name: &str| names.contains(&name).then(|| PathBuf::from(format!("/usr/bin/{name}")))
        };
        let all = there(&["xterm", "konsole", "kgx", "x-terminal-emulator", "wezterm"]);
        let args = |c: &std::process::Command| c.get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>();

        let gnome = super::linux_terminal(dir, "ubuntu:GNOME", &all).unwrap();
        assert_eq!(gnome.get_program(), OsStr::new("/usr/bin/kgx"));
        assert_eq!(args(&gnome), ["--working-directory=/home/jan/Daten, alt"]);
        assert_eq!(gnome.get_current_dir(), Some(dir));

        let kde = super::linux_terminal(dir, "KDE", &all).unwrap();
        assert_eq!(kde.get_program(), OsStr::new("/usr/bin/konsole"));
        assert_eq!(args(&kde), ["--workdir", "/home/jan/Daten, alt"]);

        let elsewhere = super::linux_terminal(dir, "i3", &all).unwrap();
        assert_eq!(elsewhere.get_program(), OsStr::new("/usr/bin/x-terminal-emulator"));
        assert!(args(&elsewhere).is_empty());
        assert_eq!(elsewhere.get_current_dir(), Some(dir));

        let wezterm = super::linux_terminal(dir, "", &there(&["wezterm"])).unwrap();
        assert_eq!(args(&wezterm), ["start", "--cwd", "/home/jan/Daten, alt"]);
        assert!(super::linux_terminal(dir, "GNOME", &|_: &str| None).is_none());
    }

    #[test]
    fn keys_as_a_terminal_sends_them() {
        assert_eq!(keys("enter", false).unwrap(), b"\r");
        assert_eq!(keys("ctrl-c", false).unwrap(), [3]);
        assert_eq!(keys("ctrl-[", false).unwrap(), [0x1b]);
        assert_eq!(keys("up", false).unwrap(), b"\x1b[A");
        assert_eq!(keys("up", true).unwrap(), b"\x1bOA");
        assert_eq!(keys("ctrl-right", true).unwrap(), b"\x1b[1;5C");
        assert_eq!(keys("shift-tab", false).unwrap(), b"\x1b[Z");
        assert_eq!(keys("delete", false).unwrap(), b"\x1b[3~");
        assert_eq!(keys("f5", false).unwrap(), b"\x1b[15~");
        assert_eq!(keys("backspace", false).unwrap(), [0x7f]);
    }

    #[gpui_kit::test]
    fn palette(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            let cube = palette_rgb(16 + 36 * 5 + 1, true, cx);
            assert_eq!((cube.r, cube.g, cube.b), (255, 0, 95));
            let gray = palette_rgb(232, true, cx);
            assert_eq!(gray.r, 8);
        });
    }

    /// Colors, a line break and the cursor, as the screen is built for drawing.
    #[gpui_kit::test]
    fn screen_from_escape_sequences(cx: &mut gpui_kit::TestAppContext) {
        use super::{Listener, Palette, Size, build_screen};
        use alacritty_terminal::term::{Config, Term};
        use alacritty_terminal::vte::ansi::Processor;
        cx.update(|cx| {
            gpui_kit::init(cx);
            let (tx, _rx) = async_channel::unbounded();
            let size = Size { columns: 20, lines: 3 };
            let mut term = Term::new(Config::default(), &size, Listener(tx));
            let mut parser: Processor = Processor::new();
            parser.advance(&mut term, b"\x1b[31mrot\x1b[0m normal\r\nzwei");
            let foreground = gpui_kit::hsla(0., 0., 0., 1.);
            let palette = Palette {
                colors: term.colors(),
                dark: true,
                foreground,
                background: gpui_kit::hsla(0., 0., 1., 1.),
                selection: gpui_kit::hsla(0.6, 0.5, 0.5, 1.),
                cx,
            };
            let screen = build_screen(&term, 3, &palette, &gpui_kit::font("Consolas"));
            let lines: Vec<_> = screen.lines.into_iter().map(|l| l.finish()).collect();
            assert_eq!(lines[0].0.as_ref(), "rot normal");
            assert_eq!(lines[0].1.len(), 2);
            assert_eq!(lines[0].1[0].len, 3);
            assert_ne!(lines[0].1[0].color, foreground);
            assert_eq!(lines[0].1[1].color, foreground);
            assert_eq!(lines[1].0.as_ref(), "zwei");
            assert_eq!(lines[2].0.as_ref(), "");
            assert_eq!((screen.cursor.0, screen.cursor.1), (1, 4));
        });
    }
}

#[cfg(all(test, windows))]
mod session_tests {
    use super::{Shell, Size, spawn_shell};
    use alacritty_terminal::event::WindowSize;
    use alacritty_terminal::grid::Dimensions as _;
    use alacritty_terminal::index::{Column, Line};
    use std::path::PathBuf;

    /// A Command Prompt runs in a pseudo console (no window appears) in the
    /// folder asked for; what it prints arrives on the terminal's screen.
    #[test]
    fn runs_a_shell_in_a_pseudo_console() {
        let dir = std::env::temp_dir().join(format!("platzwart-console-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let system = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        let cmd = Shell { name: "cmd".into(), program: system.join(r"System32\cmd.exe"), args: Vec::new() };
        let size = Size { columns: 100, lines: 20 };
        let cells = WindowSize { num_lines: 20, num_cols: 100, cell_width: 8, cell_height: 16 };
        let (term, sender, _events) = spawn_shell(&cmd, &dir, size, cells, 1).unwrap();
        let screen = || {
            let term = term.lock();
            let grid = term.grid();
            (0..grid.screen_lines())
                .map(|line| {
                    let row = &grid[Line(line as i32)];
                    (0..grid.columns()).map(|c| row[Column(c)].c).collect::<String>().trim_end().to_string()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let wait_for = |text: &str| {
            (0..200).any(|_| {
                std::thread::sleep(std::time::Duration::from_millis(50));
                screen().contains(text)
            })
        };
        let folder = dir.file_name().unwrap().to_string_lossy().into_owned();
        assert!(wait_for(&folder), "no prompt in {folder}:\n{}", screen());
        let _ = sender.send(alacritty_terminal::event_loop::Msg::Input(b"echo platzwart-%OS%\r".to_vec().into()));
        assert!(wait_for("platzwart-Windows_NT"), "{}", screen());
        let _ = sender.send(alacritty_terminal::event_loop::Msg::Shutdown);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A shell in a folder with a space in its name starts – not a program
    /// put where the name breaks (`…\Programme.exe` beside `…\Programme
    /// Ordner\`), as Windows takes an unquoted command line.
    #[test]
    fn a_path_with_a_space_starts_that_program() {
        let dir = std::env::temp_dir().join(format!("platzwart-console-space-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Programme Ordner")).unwrap();
        let system = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from).join("System32");
        std::fs::copy(system.join("cmd.exe"), dir.join(r"Programme Ordner\cmd.exe")).unwrap();
        // What would start instead: prints the computer's name and ends.
        std::fs::copy(system.join("hostname.exe"), dir.join("Programme.exe")).unwrap();
        let shell = Shell { name: "cmd".into(), program: dir.join(r"Programme Ordner\cmd.exe"), args: Vec::new() };
        let size = Size { columns: 100, lines: 20 };
        let cells = WindowSize { num_lines: 20, num_cols: 100, cell_width: 8, cell_height: 16 };
        let (term, sender, _events) = spawn_shell(&shell, &dir, size, cells, 2).unwrap();
        let screen = || {
            let term = term.lock();
            let grid = term.grid();
            (0..grid.screen_lines())
                .map(|line| (0..grid.columns()).map(|c| grid[Line(line as i32)][Column(c)].c).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let _ = sender.send(alacritty_terminal::event_loop::Msg::Input(b"echo platzwart-%OS%\r".to_vec().into()));
        let found = (0..200).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            screen().contains("platzwart-Windows_NT")
        });
        let _ = sender.send(alacritty_terminal::event_loop::Msg::Shutdown);
        let shown = screen();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(found, "the shell did not start:\n{}", shown.trim_end());
    }
}


/// The Command Prompt, for tests: on every Windows, quick to start.
#[cfg(all(test, windows))]
pub(crate) fn command_prompt() -> Shell {
    let system = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    Shell { name: "cmd".into(), program: system.join(r"System32\cmd.exe"), args: Vec::new() }
}

#[cfg(all(test, windows))]
mod detach_tests {
    use super::{ConsoleEvent, ConsolePanel, command_prompt};
    use gpui_kit::component::dock::Panel as _;
    use gpui_kit::{Entity, TestAppContext};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    /// A tab made a panel of its own takes its shell along: gone from the
    /// console, running in the new one, which now hears what the shell
    /// tells (a title of its own, also the panel's name); its last tab
    /// closed, it asks to go (a Command Prompt in a pseudo console, drawn
    /// in a window never shown).
    #[gpui_kit::test]
    fn a_tab_becomes_a_panel_of_its_own(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // The shell answers from threads of its own.
        cx.executor().allow_parking();
        let dir = std::env::temp_dir().join(format!("platzwart-console-own-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (console, cx) = cx.add_window_view(|_, cx| ConsolePanel::new(cx));
        let detached: Rc<RefCell<Vec<Entity<ConsolePanel>>>> = Rc::default();
        let record = detached.clone();
        cx.update(|_, cx| {
            cx.subscribe(&console, move |_, event: &ConsoleEvent, _| {
                if let ConsoleEvent::Detached(panel) = event {
                    record.borrow_mut().push(panel.clone());
                }
            })
            .detach();
        });
        console.update_in(cx, |c, window, cx| c.start(command_prompt(), dir.clone(), window, cx));
        assert!(console.read_with(cx, |c, _| c.has_sessions()), "a Command Prompt started");
        console.update(cx, |c, cx| c.detach(0, cx));
        cx.run_until_parked();
        let own = detached.borrow().first().cloned().expect("a panel of its own");
        assert!(!console.read_with(cx, |c, _| c.has_sessions()), "gone from the console");
        assert!(own.read_with(cx, |c, _| c.own && c.sessions.len() == 1));

        own.update(cx, |c, _| c.sessions[0].write(b"title platzwart-eigen\r".to_vec()));
        let titled = (0..200).any(|_| {
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(50));
            own.read_with(cx, |c, _| c.sessions[0].title.contains("platzwart-eigen"))
        });
        assert!(titled, "the title reached the panel of its own: {:?}", own.read_with(cx, |c, _| c.sessions[0].title.clone()));
        let name = own.read_with(cx, |c, cx| c.tab_name(cx)).unwrap_or_default();
        assert!(name.contains("platzwart-eigen"), "{name}");

        let emptied = Rc::new(Cell::new(false));
        let flag = emptied.clone();
        cx.update(|_, cx| {
            cx.subscribe(&own, move |_, event: &ConsoleEvent, _| {
                if matches!(event, ConsoleEvent::Emptied) {
                    flag.set(true);
                }
            })
            .detach();
        });
        own.update(cx, |c, cx| c.close(0, cx));
        cx.run_until_parked();
        assert!(emptied.get(), "its last tab closed: it asks to go");
        std::fs::remove_dir_all(&dir).ok();
    }
}
