//! "Preview": the file selected, as large as the panel. Text and source code
//! in a read-only editor with line numbers and syntax highlighting (about two
//! hundred languages, by the file's ending), images fitted into the panel.
//! Markdown, web pages and SVG drawings rendered, JSON and XML laid out.
//! Archives as a table of what they hold.
//! Documents (PDF, Office, Outlook messages, web pages, …) the way Explorer's
//! preview pane shows them: through the preview handler installed for the
//! type, in a native window placed over the panel (Windows); on macOS in
//! Quick Look's view (PDFs, Office and iWork documents, videos). Office and
//! OpenDocument files without one (no Office installed) show their text,
//! formatted: Word and Writer documents, slides, sheets. On Linux what has
//! no other preview shows the picture the desktop's thumbnailers make of it
//! (a PDF's first page, a frame of a video …).
//! Everything else shows its bytes in hex (see `hex_view`).
//! Three buttons at the top right, beside the one for full screen, switch
//! between that preview, the file's text (any file: its source, a binary
//! file's characters) and its bytes; the choice stays for the next files
//! shown in this preview. Text shows its encoding, which can be changed,
//! and its line endings; lines wrap or not.
//! The images next to the one shown in the list are read ahead, so
//! arrowing through pictures shows each at once.
//!
//! Full screen ([Space] or [F], or the button at the top right; [F] or [Esc] leave
//! it): the preview over the whole window, the arrow keys go through the
//! list; holding the left mouse button over a picture shows it at 100 %,
//! moving the mouse moves the part shown; [I] shows what a photo tells
//! (EXIF) at the top right. A double click on the preview goes to full
//! screen and back. What a photo tells also shows while the mouse is at
//! the middle of the picture's right edge.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::table::{TableEvent, TableState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use platzwart_archive::{Block, Contents, Document};
use platzwart_core::format;
use platzwart_core::text::{self, Encoding, LineEnding, SaveError, Stamp};
use platzwart_shell::{PreviewPane, PreviewStatus};

use crate::explorer_menu;
use crate::archive_table::ArchiveTable;
use crate::dialog_choices::{Choice, Choices, Kind, WithChoices as _};
use crate::hex_view::HexView;
use crate::line_view::{LineView, Source};

pub enum PreviewEvent {
    /// In full screen an arrow key: the next (1) or previous (-1) file of the list.
    Step(isize),
    /// Full screen began: the app shows nothing but the preview.
    Entered,
    /// Full screen ended: the keys go back to the list.
    Left,
    /// The file shown was marked on a list (or taken off) – or, with a
    /// message, not.
    Marked(Option<String>),
    /// Clicked, its tab brought to the front or its pin toggled: the files
    /// selected next come here (unless it is pinned).
    Activated,
    /// The button for another preview in its tab row.
    Another,
}

impl EventEmitter<PreviewEvent> for PreviewPanel {}

impl gpui_kit::EventEmitter<gpui_kit::component::dock::PanelEvent> for PreviewPanel {}

impl gpui_kit::component::dock::BasePanel for PreviewPanel {
    fn panel_name(&self) -> &'static str {
        "preview"
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        // Another tab in front: the native window must not stay on top.
        self.active = active;
        if active {
            cx.emit(PreviewEvent::Activated);
        }
        cx.notify();
    }

    fn on_removed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.active = false;
        if let Some(pane) = &self.pane {
            pane.clear();
        }
        cx.notify();
    }
}

impl gpui_kit::component::dock::Panel for PreviewPanel {
    /// "Preview" – with a dot while text edited in it is not saved.
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some(self.name().into())
    }

    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        SharedString::from(self.name())
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    /// Another preview, and the pin (as on the Files panels), in the tab row.
    fn toolbar_buttons(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<Vec<Button>> {
        let another = Button::new("another-preview")
            .debug_selector(|| "another-preview".into())
            .icon(Icon::new(IconName::Plus))
            .tooltip(tr!("Another preview"))
            .on_click(cx.listener(|_, _, _, cx| cx.emit(PreviewEvent::Another)));
        let pin = Button::new("pin-preview")
            .debug_selector(|| "pin-preview".into())
            .icon(Icon::new(if self.pinned { IconName::PinOff } else { IconName::Pin }))
            .selected(self.pinned)
            .tooltip(if self.pinned {
                tr!("Pinned – selected files go to another preview")
            } else {
                tr!("Pin: this preview keeps its file")
            })
            .on_click(cx.listener(|this, _, window, cx| this.click_pin(window, cx)));
        Some(vec![another, pin])
    }
}

/// Text is shown up to the size set (see `preview_limit`); the rest is
/// left out. Formatted text (Markdown, documents) up to this size: laying it out
/// takes longer than plain text.
const MAX_FORMATTED: u64 = 256 * 1024;
/// Waits this long after the selection changed, so that arrowing through a
/// list stays quick.
const SETTLE: Duration = Duration::from_millis(120);
/// How often the native window checks its place and whether something covers it.
const WATCH: Duration = Duration::from_millis(40);
/// A previewer still starting after this long is given up: the file is
/// shown without it (some hang, the old web page previewer for one).
const NATIVE_PATIENCE: Duration = Duration::from_secs(8);
/// Endings shown as images.
const IMAGES: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "webp", "ico", "tif", "tiff", "tga", "qoi"];
/// Endings never shown as text, even if they look like it at first.
const NOT_TEXT: &[&str] = &[
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "zip", "7z", "rar", "gz", "exe", "dll", "msg",
];
/// Formats only their previewer shows well (web archives, XPS).
const RENDERED: &[&str] = &["mht", "mhtml", "xps"];
/// Endings of Markdown files, shown formatted.
const MARKDOWN: &[&str] = &["md", "markdown", "mdown", "mkd", "mkdn"];
/// Endings of web pages, shown rendered (by the app, not a previewer).
const HTML: &[&str] = &["html", "htm", "xhtml"];
/// Endings of JSON files, shown laid out (or as they are).
const JSON: &[&str] = &["json", "jsonc", "json5", "jsonl", "ndjson", "geojson", "webmanifest", "har", "ipynb"];
/// Endings of XML files, shown laid out (or as they are).
const XML: &[&str] = &[
    "xml", "xsd", "xsl", "xslt", "xaml", "csproj", "vcxproj", "fsproj", "vbproj", "props", "targets", "resx", "manifest", "plist",
    "config", "nuspec", "musicxml", "kml", "gpx", "rss", "atom", "wsdl", "xlf", "xliff",
];

/// Text that is shown rendered, and (but documents) as its source too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Form {
    Markdown,
    Html,
    Svg,
    /// An office document's text, as Markdown: rendered only.
    Document,
    /// Code laid out (an entry, an element a line) – or as it is.
    Json,
    Xml,
}

impl Form {
    fn of(path: &Path) -> Option<Self> {
        let ending = ending(path);
        if MARKDOWN.contains(&ending.as_str()) {
            Some(Form::Markdown)
        } else if HTML.contains(&ending.as_str()) {
            Some(Form::Html)
        } else if JSON.contains(&ending.as_str()) {
            Some(Form::Json)
        } else if XML.contains(&ending.as_str()) {
            Some(Form::Xml)
        } else {
            (ending == "svg").then_some(Form::Svg)
        }
    }

    /// The highlighter's language for its source.
    fn language(self) -> &'static str {
        match self {
            Form::Markdown | Form::Document => "markdown",
            Form::Html => "html",
            Form::Svg | Form::Xml => "xml",
            Form::Json => "json",
        }
    }

    /// Laid out rather than rendered: shown as code either way.
    fn is_code(self) -> bool {
        matches!(self, Form::Json | Form::Xml)
    }

    /// The text laid out, for code.
    fn laid_out(self, text: &str) -> Option<String> {
        match self {
            Form::Json => Some(crate::pretty::json(text)),
            Form::Xml => Some(crate::pretty::xml(text)),
            _ => None,
        }
    }

    /// Read up to this much: code up to `limit` (the setting), what is
    /// rendered less (laying it out takes longer).
    fn limit(self, limit: u64) -> u64 {
        if self.is_code() { limit } else { MAX_FORMATTED.min(limit) }
    }
}

/// What a preview shows of a file (switched by the buttons at its top right;
/// it stays for the next files).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewMode {
    /// What suits its kind: a picture, rendered text, a previewer, an
    /// archive's table – the bytes where nothing else does.
    #[default]
    Preview,
    /// Its text: the source of what is rendered, a binary file's characters.
    Text,
    /// Its bytes.
    Hex,
}

/// How a text file is written, and whether it can be edited.
#[derive(Clone, Copy, Debug, PartialEq)]
struct TextInfo {
    encoding: Encoding,
    line_ending: LineEnding,
    bom: bool,
    /// The file as read (or saved last): changed since by someone else?
    stamp: Stamp,
    /// Read whole, written back byte for byte as read, a file that may be
    /// written.
    editable: bool,
}

/// What runs once text edited is saved or given up (see `when_saved`).
type AfterSaving = Box<dyn FnOnce(&mut Window, &mut App)>;

/// Text up to this size (and the size set) goes into the editor; larger
/// text is shown in the line view – read-only, but whole.
const MAX_EDIT: u64 = 8 * 1024 * 1024;
/// How much of a file tells whether it is text.
const SNIFF: u64 = 64 * 1024;
/// How often the file shown as text is looked at: changed by someone else?
const POLL: Duration = Duration::from_secs(2);
/// Height of the strip above a previewer's native window, for the buttons
/// at the top right (the window would cover them).
const NATIVE_STRIP: f32 = 28.0;

enum Content {
    /// Nothing selected, or a folder.
    Hint(&'static str),
    Loading,
    Image(PathBuf),
    Text {
        text: SharedString,
        /// Code laid out (JSON, XML), shown while rendered.
        pretty: Option<SharedString>,
        language: SharedString,
        /// Left out beyond `limit`.
        truncated: bool,
        limit: u64,
        /// Rendered (code: laid out) rather than as source; plain text
        /// (no `form`) never.
        rendered: bool,
        form: Option<Form>,
        /// How the file is written (not for an office document's text or
        /// a binary file's characters).
        info: Option<TextInfo>,
        /// Made when first shown (they need the window).
        editor: Option<Entity<EditorState>>,
        view: Option<Entity<TextViewState>>,
    },
    /// Drawn by the installed preview handler in a native window.
    Native(PathBuf),
    /// What an archive holds (shown in `archive_table`).
    Archive(Rc<Contents>),
    /// An archive whose names are encrypted: a button asks for the
    /// password, then it is read again.
    Locked { path: PathBuf, lock: platzwart_archive::Lock },
    /// The bytes, in hex (the view is made when first shown: it needs the window).
    Hex { path: PathBuf, len: u64, view: Option<Entity<HexView>> },
    /// Text too large for the editor, or a binary file's characters: in
    /// the line view (made when first shown).
    Lines { source: Source, view: Option<Entity<LineView>> },
    /// Not readable.
    Other(PathBuf),
}

/// Archives list at most this many entries.
const MAX_ENTRIES: usize = 20_000;
/// Images kept decoded: the one shown and those read ahead (photos are
/// large once decoded).
const IMAGES_KEPT: usize = 8;
/// How large a picture of a file with no other preview is asked for
/// (Linux: a PDF's first page, a video's frame – see `find`).
const PICTURE: u32 = 1024;

pub struct PreviewPanel {
    /// A pinned preview keeps its file: the files selected go to another.
    pub pinned: bool,
    /// When it was last clicked or brought to the front (the app's count):
    /// of the unpinned previews, the latest shows the files selected.
    pub focused_at: u64,
    focus: FocusHandle,
    /// The file shown (or being loaded).
    shown: Option<PathBuf>,
    content: Content,
    /// The tab is in front (not hidden behind another one, not removed).
    active: bool,
    /// Something of the app's own is open over the panel (the settings).
    covered: bool,
    /// The native pane, made when first needed.
    pane: Option<Rc<PreviewPane>>,
    /// The native pane still has to be given the file (needs the window).
    start_native: bool,
    /// Where the panel's content area was drawn last (window coordinates).
    area: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// What the native pane was last told: rectangle and visibility.
    placed: Option<((i32, i32, i32, i32), bool)>,
    /// Preview, text or bytes (it stays for the next files).
    mode: ViewMode,
    /// The encoding chosen for the file shown (instead of the one found).
    encoding: Option<(PathBuf, Encoding)>,
    /// Lines wrap (`None`: prose does, code not).
    wrap: Option<bool>,
    /// The text shown was changed and not saved yet; `revision` counts the
    /// changes (what was saved is compared with it).
    dirty: bool,
    revision: u64,
    /// Being saved, on a thread.
    saving: Option<Task<()>>,
    /// What saving – or looking at the file – had to say (in the bar).
    note: Option<String>,
    /// Where the text was scrolled to, for it read anew.
    keep_scroll: Option<Point<Pixels>>,
    _edits: Option<Subscription>,
    /// Looks every few seconds whether the file shown as text changed.
    _poll: Option<Task<()>>,
    /// When the native pane was given its file.
    native_since: Option<Instant>,
    /// The table archives show in, made when first needed (it needs the
    /// window) and kept for the next one, with its column widths.
    archive_table: Option<Entity<TableState<ArchiveTable>>>,
    _archive_widths: Option<Subscription>,
    /// The decoded images: the one shown and its neighbours in the list.
    images: Entity<RetainAllImageCache>,
    /// The images in `images`, the one used last at the back.
    images_kept: VecDeque<PathBuf>,
    /// The images next to the one shown, to read ahead.
    ahead: Vec<PathBuf>,
    /// Shown over the whole window.
    fullscreen: bool,
    /// The window was in full screen already then (it stays so after).
    was_fullscreen: bool,
    /// The left mouse button is held over the picture, here: 100 %.
    zoom: Option<Point<Pixels>>,
    /// Where the picture's area was drawn last (for the 100 % view).
    picture_area: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// In full screen, what a photo tells at the top right.
    show_exif: bool,
    /// The mouse is at the middle of the picture's right edge: what the
    /// photo tells shows there.
    exif_hover: bool,
    /// A touchpad's scrolling not yet a step (in full screen).
    wheel_rest: f32,
    /// The file shown's modification time (what photos tell is kept by it).
    shown_modified: Option<(PathBuf, i64)>,
    /// Looking on a thread when this file was last written.
    looking_up: Option<(PathBuf, Task<()>)>,
    _task: Option<Task<()>>,
    _watch: Option<Task<()>>,
}

impl PreviewPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            pinned: false,
            focused_at: 0,
            focus: cx.focus_handle(),
            shown: None,
            content: Content::Hint(tr!("Select a file to see it here.")),
            active: true,
            covered: false,
            pane: None,
            start_native: false,
            area: Rc::new(Cell::new(None)),
            placed: None,
            mode: ViewMode::Preview,
            encoding: None,
            wrap: None,
            dirty: false,
            revision: 0,
            saving: None,
            note: None,
            keep_scroll: None,
            _edits: None,
            _poll: None,
            native_since: None,
            archive_table: None,
            _archive_widths: None,
            images: RetainAllImageCache::new(cx),
            images_kept: VecDeque::new(),
            ahead: Vec::new(),
            fullscreen: false,
            was_fullscreen: false,
            zoom: None,
            picture_area: Rc::new(Cell::new(None)),
            show_exif: false,
            exif_hover: false,
            wheel_rest: 0.,
            shown_modified: None,
            looking_up: None,
            _task: None,
            _watch: None,
        }
    }

    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen
    }

    /// The file shown (or being loaded).
    pub fn shown(&self) -> Option<&Path> {
        self.shown.as_deref()
    }

    /// The table of an archive shown (tests).
    #[cfg(test)]
    pub fn archive_table(&self) -> Option<&Entity<TableState<ArchiveTable>>> {
        self.archive_table.as_ref()
    }

    /// Over the whole window (and the window in full screen), or back.
    pub fn set_fullscreen(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.fullscreen == on {
            return;
        }
        self.fullscreen = on;
        self.zoom = None;
        if on {
            self.was_fullscreen = window.is_fullscreen();
            if !self.was_fullscreen {
                window.toggle_fullscreen();
            }
            self.focus.focus(window, cx);
            cx.emit(PreviewEvent::Entered);
        } else {
            if !self.was_fullscreen && window.is_fullscreen() {
                window.toggle_fullscreen();
            }
            cx.emit(PreviewEvent::Left);
        }
        cx.notify();
    }

    /// The panel's keys: [F] (or [Space]) full screen; in it [Esc] leaves, the arrows
    /// (on text: left and right only) go through the list, [I] shows what
    /// a photo tells.
    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        // Ctrl+S: the text edited saved.
        if (k.modifiers.control || k.modifiers.platform) && !k.modifiers.alt && k.key == "s" && self.dirty {
            self.save(false, None, window, cx);
            return cx.stop_propagation();
        }
        if k.modifiers.control || k.modifiers.alt || k.modifiers.platform {
            return;
        }
        // An archive column's value filter open: the keys are its own.
        if self.archive_table.as_ref().is_some_and(|table| table.read(cx).delegate().filter_open()) {
            return;
        }
        // A field has the keyboard (the hex view's offset): typing is not a key of the panel.
        if let Content::Hex { view: Some(view), .. } = &self.content
            && view.read(cx).typing(window, cx)
        {
            return;
        }
        // Text being edited has the keyboard: the keys are letters there.
        if self.editing(window, cx) {
            return;
        }
        // [^], [1] … [9]: the file shown on that list, or off it.
        if let Some(list) = crate::marks::list_of_key(&k.key) {
            if let Some(path) = self.shown.clone() {
                // Written on a thread; said when done.
                let panel = cx.weak_entity();
                crate::marks::toggle_soon(vec![path], list, cx, move |result, cx| {
                    let error = result.err().map(|err| tr!("Could not write the list: {error}", error = err));
                    panel
                        .update(cx, |_, cx| {
                            cx.emit(PreviewEvent::Marked(error));
                            cx.notify();
                        })
                        .ok();
                });
            }
            cx.stop_propagation();
            return;
        }
        let text = matches!(self.content, Content::Text { .. } | Content::Archive(_) | Content::Hex { .. } | Content::Lines { .. });
        match k.key.as_str() {
            "f" => self.set_fullscreen(!self.fullscreen, window, cx),
            "space" if !self.fullscreen => self.set_fullscreen(true, window, cx),
            "escape" if self.fullscreen => self.set_fullscreen(false, window, cx),
            "i" if self.fullscreen => {
                self.show_exif = !self.show_exif;
                cx.notify();
            }
            "left" | "pageup" if self.fullscreen => cx.emit(PreviewEvent::Step(-1)),
            "right" | "pagedown" if self.fullscreen => cx.emit(PreviewEvent::Step(1)),
            "up" if self.fullscreen && !text => cx.emit(PreviewEvent::Step(-1)),
            "down" | "space" if self.fullscreen && !text => cx.emit(PreviewEvent::Step(1)),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// A picture: fitted into the panel – in full screen, while the left
    /// button is held, at 100 % (one pixel of it per pixel of the screen),
    /// the part shown following the mouse.
    fn render_picture(&mut self, path: &Path, images: &Entity<RetainAllImageCache>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let picture = img(path.to_path_buf()).image_cache(images);
        let area = self.picture_area.clone();
        // In full screen the picture reaches the screen's edges; in the panel
        // it keeps a little room.
        let room = if self.fullscreen { px(0.) } else { px(8.) };
        let fitted = || {
            let picture = img(path.to_path_buf()).image_cache(images);
            let picture = picture.debug_selector(|| "preview-image".into()).size_full().object_fit(ObjectFit::Contain);
            div().size_full().p(room).child(picture).into_any_element()
        };
        let natural = images
            .update(cx, |images, cx| images.load(&Resource::Path(path.into()), window, cx))
            .and_then(Result::ok)
            .map(|image| image.size(0));
        let shown: AnyElement = match (self.zoom.filter(|_| self.fullscreen), area.get(), natural) {
            (Some(pointer), Some(bounds), Some(natural)) => {
                let scale = window.scale_factor();
                let (w, h) = (px(natural.width.0 as f32 / scale), px(natural.height.0 as f32 / scale));
                let left = zoom_offset(pointer.x, bounds.origin.x, bounds.size.width, w);
                let top = zoom_offset(pointer.y, bounds.origin.y, bounds.size.height, h);
                div()
                    .size_full()
                    .relative()
                    .overflow_hidden()
                    .child(picture.absolute().left(left).top(top).w(w).h(h))
                    .into_any_element()
            }
            _ => fitted(),
        };
        div()
            .id("preview-picture")
            .debug_selector(|| "preview-picture".into())
            .size_full()
            .relative()
            .child(canvas(move |bounds, _, _| area.set(Some(bounds)), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
            .child(shown)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    // Held in full screen: 100 % (a double click is the panel's).
                    if this.fullscreen && event.click_count < 2 {
                        this.zoom = Some(event.position);
                        this.exif_hover = false;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.zoom.is_some() {
                    this.zoom = (event.pressed_button == Some(MouseButton::Left)).then_some(event.position);
                    cx.notify();
                    return;
                }
                let hover = this.picture_area.get().is_some_and(|bounds| at_exif_edge(bounds, event.position));
                if hover != this.exif_hover {
                    this.exif_hover = hover;
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered && this.exif_hover {
                    this.exif_hover = false;
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| {
                this.zoom = None;
                cx.notify();
            }))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| {
                this.zoom = None;
                cx.notify();
            }))
            .into_any_element()
    }

    /// At the top right: full screen on or off, and in it what a photo
    /// tells – over the content, or at the end of its bar (`None` then).
    fn render_controls(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.has_bar() {
            return None;
        }
        let backdrop = cx.theme().background.opacity(0.75);
        Some(
            h_flex()
                .absolute()
                .top_1()
                .right_1()
                .gap_0p5()
                // On the black of full screen the buttons keep a ground of their own.
                .when(self.fullscreen, |this| this.rounded_md().bg(backdrop))
                .children(self.control_buttons(cx))
                .into_any_element(),
        )
    }

    /// The content has a bar of its own at the top (the buttons are at its end).
    fn has_bar(&self) -> bool {
        matches!(self.content, Content::Hex { .. } | Content::Text { .. } | Content::Lines { .. })
    }

    /// The bar above text: its encoding (another can be chosen), how its
    /// lines end, whether they wrap – and the buttons.
    fn render_text_bar(&self, info: Option<TextInfo>, form: Option<Form>, rendered: bool, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut items = Vec::new();
        if let Some(info) = info {
            items.push(self.encoding_button(info.encoding, cx));
            if info.line_ending != LineEnding::None {
                items.push(line_ending_label(info.line_ending, muted));
            }
        }
        // The editor (not what is rendered) wraps its lines or not.
        if !rendered || form.is_some_and(Form::is_code) {
            items.push(
                Button::new("preview-wrap")
                    .debug_selector(|| "preview-wrap".into())
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(IconName::TextWrap))
                    .selected(self.wraps(form))
                    .tooltip(tr!("Wrap lines"))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_wrap(window, cx)))
                    .into_any_element(),
            );
        }
        if self.editable() {
            items.push(
                Button::new("preview-save")
                    .debug_selector(|| "preview-save".into())
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(IconName::Save))
                    .disabled(!self.dirty || self.saving.is_some())
                    .tooltip(tr!("Save (Ctrl+S)"))
                    .on_click(cx.listener(|this, _, window, cx| this.save(false, None, window, cx)))
                    .into_any_element(),
            );
        } else if info.is_some() && !rendered {
            items.push(div().debug_selector(|| "preview-read-only".into()).text_color(muted).child(tr!("Read-only")).into_any_element());
        }
        if let Some(note) = &self.note {
            items.push(
                div()
                    .debug_selector(|| "preview-note".into())
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(cx.theme().danger)
                    .child(note.clone())
                    .into_any_element(),
            );
        }
        self.render_bar(items, cx)
    }

    /// The bar above the line view: how its text is written – or that it
    /// is a binary file's – and the buttons.
    fn render_lines_bar(&self, view: &Entity<LineView>, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut items = Vec::new();
        if let Content::Lines { source, .. } = &self.content {
            if source.binary {
                items.push(div().text_color(muted).child(tr!("Binary file: its characters")).into_any_element());
            } else {
                items.push(self.encoding_button(source.encoding, cx));
                let ending = view.read(cx).line_ending();
                if ending != LineEnding::None {
                    items.push(line_ending_label(ending, muted));
                }
            }
        }
        self.render_bar(items, cx)
    }

    /// The encoding text is read as; another can be chosen (for the file shown).
    fn encoding_button(&self, current: Encoding, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        Button::new("preview-encoding")
            .debug_selector(|| "preview-encoding".into())
            .xsmall()
            .ghost()
            .label(current.name())
            .dropdown_caret(true)
            .tooltip(tr!("Read as another encoding"))
            .dropdown_menu(move |menu, _, _| {
                Encoding::choices().into_iter().fold(menu, |menu, encoding| {
                    let weak = weak.clone();
                    menu.item(PopupMenuItem::new(encoding.name()).checked(encoding == current).on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.set_encoding(encoding, cx)).ok();
                    }))
                })
            })
            .into_any_element()
    }

    /// Preview, text, bytes: what of the file shown this preview shows.
    fn mode_buttons(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.shown.is_none() {
            return Vec::new();
        }
        [
            (ViewMode::Preview, IconName::Eye, tr!("Preview"), "preview-mode-preview"),
            (ViewMode::Text, IconName::FileText, tr!("Text"), "preview-mode-text"),
            (ViewMode::Hex, IconName::Binary, tr!("Bytes (hex)"), "preview-mode-hex"),
        ]
        .into_iter()
        .map(|(mode, icon, tip, id)| {
            Button::new(id)
                .debug_selector(move || id.into())
                .xsmall()
                .ghost()
                .icon(Icon::new(icon))
                .selected(self.mode == mode)
                .tooltip(tip)
                .on_click(cx.listener(move |this, _, _, cx| this.set_mode(mode, cx)))
                .into_any_element()
        })
        .collect()
    }

    /// A bar above the content: `items` at the left, the buttons at the right.
    fn render_bar(&self, items: Vec<AnyElement>, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .id("preview-bar")
            .debug_selector(|| "preview-bar".into())
            .flex_shrink_0()
            .px_2()
            .py_0p5()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .children(items)
            .child(div().flex_1())
            .child(h_flex().gap_0p5().children(self.control_buttons(cx)))
            .into_any_element()
    }

    /// Preview, text or bytes; full screen on or off, and in it what a
    /// photo tells.
    fn control_buttons(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let photo = self.fullscreen && self.shown.as_deref().is_some_and(is_photo_path);
        let mut buttons = self.mode_buttons(cx);
        if !buttons.is_empty() {
            buttons.push(div().w_1().into_any_element());
        }
        if photo {
            buttons.push(
                Button::new("preview-exif")
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(IconName::Info))
                    .selected(self.show_exif)
                    .tooltip(tr!("Photo details (I)"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_exif = !this.show_exif;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        buttons.push(
            Button::new("preview-fullscreen")
                .xsmall()
                .ghost()
                .icon(Icon::new(if self.fullscreen { IconName::Minimize } else { IconName::Maximize }))
                .tooltip(if self.fullscreen { tr!("Leave full screen (F or Esc)") } else { tr!("Full screen (Space)") })
                .on_click(cx.listener(|this, _, window, cx| this.set_fullscreen(!this.fullscreen, window, cx)))
                .into_any_element(),
        );
        buttons
    }

    /// Looks on a thread when `path` was last written (once while it is
    /// looked for) – what a photo tells is kept by it –, then draws again.
    fn look_up_modified(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.looking_up.as_ref().is_some_and(|(at, _)| *at == path) {
            return;
        }
        let stat = cx.background_executor().spawn({
            let path = path.clone();
            async move { modified_of(&path) }
        });
        let task = cx.spawn({
            let path = path.clone();
            async move |this, cx| {
                let modified = stat.await;
                this.update(cx, |this, cx| {
                    this.looking_up = None;
                    this.shown_modified = Some((path, modified));
                    cx.notify();
                })
                .ok();
            }
        });
        self.looking_up = Some((path, task));
    }

    /// In full screen at the top right: what the photo shown tells.
    fn render_exif(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pinned = self.fullscreen && self.show_exif;
        let hovered = self.exif_hover && self.zoom.is_none() && matches!(self.content, Content::Image(_));
        let path = self.shown.clone().filter(|p| (pinned || hovered) && is_photo_path(p))?;
        let modified = match &self.shown_modified {
            Some((at, modified)) if *at == path => *modified,
            _ => {
                // Looked at beside the window (perhaps on the network);
                // shown once it is.
                self.look_up_modified(path, cx);
                return None;
            }
        };
        let photo = crate::photos::get(&path, modified, cx);
        let theme = cx.theme();
        let lines: Vec<String> = match &photo {
            Some(photo) => {
                let exposure = [
                    photo.exposure.map(platzwart_core::photo::exposure_text),
                    photo.aperture.map(|f| format!("f/{}", (f * 10.).round() / 10.)),
                    photo.iso.map(|iso| format!("ISO {iso}")),
                    photo.focal_length.map(|mm| format!("{} mm", mm.round())),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · ");
                [
                    photo.camera.clone(),
                    photo.lens.clone(),
                    photo.taken.and_then(crate::photos::timestamp).map(crate::model::format_date),
                    (!exposure.is_empty()).then_some(exposure),
                    photo.width.zip(photo.height).map(|(w, h)| format!("{w} × {h}")),
                ]
                .into_iter()
                .flatten()
                .collect()
            }
            None => vec![tr!("No details in this photo").to_string()],
        };
        let info = v_flex()
                .id("preview-exif-info")
                .debug_selector(|| "preview-exif-info".into())
                .max_w(px(360.))
                .p_2()
                .gap_0p5()
                .rounded_md()
                .bg(theme.background.opacity(0.85))
                .border_1()
                .border_color(theme.border)
                .text_xs()
                .children(lines.into_iter().map(|line| div().child(line)));
        Some(if pinned {
            div().absolute().top_10().right_2().child(info).into_any_element()
        } else {
            // Where the mouse is: at the middle of the right edge.
            v_flex().absolute().top_0().bottom_0().right_2().justify_center().child(info).into_any_element()
        })
    }

    /// The files next to the one shown in the list (the next ones first):
    /// the images among them are read ahead.
    pub fn set_ahead(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let images: Vec<PathBuf> = paths.into_iter().filter(|p| IMAGES.contains(&ending(p).as_str())).collect();
        if images != self.ahead {
            self.ahead = images;
            cx.notify();
        }
    }

    /// Reads the image shown and those ahead (each starts decoding in the
    /// background); the others are forgotten, beyond [`IMAGES_KEPT`].
    fn keep_images(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = match &self.content {
            Content::Image(path) => Some(path.clone()),
            _ => None,
        };
        let wanted: Vec<PathBuf> = shown.into_iter().chain(self.ahead.iter().cloned()).collect();
        for path in wanted.iter().rev() {
            self.images_kept.retain(|p| p != path);
            self.images_kept.push_back(path.clone());
        }
        let images = self.images.clone();
        images.update(cx, |images, cx| {
            for path in &wanted {
                images.load(&Resource::Path(path.as_path().into()), window, cx);
            }
        });
        while self.images_kept.len() > IMAGES_KEPT {
            let Some(old) = self.images_kept.pop_front() else { break };
            images.update(cx, |images, cx| images.remove(&Resource::Path(old.as_path().into()), window, cx));
        }
    }

    /// Something of the app is open over the panel (the native window hides).
    pub fn set_covered(&mut self, covered: bool) {
        self.covered = covered;
    }

    /// Shows the file at `path` (`None`: nothing selected; a folder: a hint).
    pub fn show(&mut self, path: Option<PathBuf>, is_dir: bool, cx: &mut Context<Self>) {
        if path == self.shown && !matches!(self.content, Content::Hint(_)) {
            return;
        }
        // Text edited stays until saved or given up (see `when_saved`).
        if self.dirty {
            return;
        }
        self.leave_native();
        let Some(path) = path.filter(|_| !is_dir) else {
            self.shown = None;
            self._task = None;
            self.content =
                Content::Hint(if is_dir { tr!("Folders have no preview – select a file.") } else { tr!("Select a file to see it here.") });
            return cx.notify();
        };
        // An encoding chosen was for that file only.
        if self.encoding.as_ref().is_some_and(|(chosen, _)| *chosen != path) {
            self.encoding = None;
        }
        self.shown = Some(path.clone());
        let ending = ending(&path);
        if self.mode == ViewMode::Preview && IMAGES.contains(&ending.as_str()) {
            self._task = None;
            self.content = Content::Image(path);
            return cx.notify();
        }
        if !matches!(self.content, Content::Text { .. }) {
            self.content = Content::Loading;
        }
        self.load(path, true, cx);
        cx.notify();
    }

    /// Reads the file shown again (another mode or encoding) – not while
    /// text edited is not saved.
    fn reload(&mut self, cx: &mut Context<Self>) {
        if self.dirty {
            return;
        }
        let Some(path) = self.shown.take() else { return cx.notify() };
        self.show(Some(path), false, cx);
    }

    /// The preview, the text or the bytes – of this file and the next ones.
    pub fn set_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            self.reload(cx);
        }
    }

    /// The file shown read as `encoding`.
    fn set_encoding(&mut self, encoding: Encoding, cx: &mut Context<Self>) {
        if let Some(path) = &self.shown {
            self.encoding = Some((path.clone(), encoding));
            self.reload(cx);
        }
    }

    /// Whether lines wrap, for text of `form`: as switched, else prose does.
    fn wraps(&self, form: Option<Form>) -> bool {
        self.wrap.unwrap_or(matches!(form, Some(Form::Markdown | Form::Document)))
    }

    /// Lines wrap or not (for the next files too).
    fn toggle_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Content::Text { form, editor, .. } = &self.content else { return };
        let wrap = !self.wraps(*form);
        if let Some(editor) = editor.clone() {
            editor.update(cx, |e, cx| e.set_soft_wrap(wrap, window, cx));
        }
        self.wrap = Some(wrap);
        cx.notify();
    }

    /// "Preview", with a dot while text edited in it is not saved.
    fn name(&self) -> String {
        if self.dirty { format!("{} •", tr!("Preview")) } else { tr!("Preview").to_string() }
    }

    /// Text edited in it is not saved yet.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// The pin clicked: on or off – off only once text edited is saved or
    /// given up (unpinned, it would show the next file selected).
    fn click_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pinned && self.dirty {
            let weak = cx.entity().downgrade();
            let then = move |window: &mut Window, cx: &mut App| {
                weak.update(cx, |this, cx| this.toggle_pin(window, cx)).ok();
            };
            return self.when_saved(Box::new(then), window, cx);
        }
        self.toggle_pin(window, cx);
    }

    /// Gives the editor the keyboard (tests).
    #[cfg(test)]
    pub fn focus_editor(&self, window: &mut Window, cx: &mut App) {
        if let Content::Text { editor: Some(editor), .. } = &self.content {
            Focusable::focus_handle(editor.read(cx), cx).focus(window, cx);
        }
    }

    fn toggle_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pinned = !self.pinned;
        cx.emit(PreviewEvent::Activated);
        cx.notify();
        // The tab row belongs to the dock, which draws it anew.
        window.refresh();
    }

    /// The text shown can be edited: read whole and as it is (not laid out
    /// or rendered), written back byte for byte, a file that may be written.
    fn editable(&self) -> bool {
        match &self.content {
            Content::Text { info: Some(info), truncated: false, rendered, form, pretty, .. } => {
                info.editable && (!rendered || form.is_some_and(Form::is_code) && pretty.is_none())
            }
            _ => false,
        }
    }

    /// The text shown can be edited and has the keyboard.
    fn editing(&self, window: &Window, cx: &App) -> bool {
        self.editable()
            && matches!(&self.content, Content::Text { editor: Some(editor), .. } if Focusable::focus_handle(editor.read(cx), cx).contains_focused(window, cx))
    }

    /// The text shown was changed: the preview keeps it (it is pinned), its
    /// tab says so.
    fn edited(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        self.revision += 1;
        if self.dirty {
            return;
        }
        self.dirty = true;
        if !self.pinned {
            self.pinned = true;
            cx.emit(PreviewEvent::Activated);
        }
        cx.notify();
        window.refresh();
    }

    /// Writes the text edited over its file, on a thread (as it was
    /// written: encoding, byte order mark, line breaks) – unless someone
    /// changed the file since it was read and not `overwrite`: then asks.
    /// `then` runs once it is saved.
    fn save(&mut self, overwrite: bool, then: Option<AfterSaving>, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(path), Content::Text { info: Some(info), editor: Some(editor), .. }) = (self.shown.clone(), &self.content) else { return };
        if !self.dirty || self.saving.is_some() || !self.editable() {
            return;
        }
        let (info, text, revision) = (*info, editor.read(cx).text().clone(), self.revision);
        self.note = None;
        self.saving = Some(cx.spawn_in(window, async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn({
                    let path = path.clone();
                    async move {
                        if !overwrite && Stamp::of(&path).ok() != Some(info.stamp) {
                            return Err(None);
                        }
                        text::save(&path, &text.to_string(), info.encoding, info.bom, info.line_ending).map_err(Some)
                    }
                })
                .await;
            this.update_in(cx, |this, window, cx| this.saved(&path, revision, saved, then, window, cx)).ok();
        }));
        cx.notify();
    }

    /// Saving `path` (the text as of `revision`) ended.
    fn saved(
        &mut self,
        path: &Path,
        revision: u64,
        saved: Result<Stamp, Option<SaveError>>,
        then: Option<AfterSaving>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.saving = None;
        if self.shown.as_deref() != Some(path) {
            return;
        }
        let encoding = match &mut self.content {
            Content::Text { info: Some(info), .. } => {
                if let Ok(stamp) = &saved {
                    info.stamp = *stamp;
                }
                info.encoding
            }
            _ => return,
        };
        match saved {
            Ok(_) => {
                // Typed on while it was saved: still changed.
                self.dirty = self.revision != revision;
                self.note = None;
                window.refresh();
                if let Some(then) = then {
                    window.defer(cx, then);
                }
            }
            Err(None) => self.ask_overwrite(then, window, cx),
            Err(Some(SaveError::Unwritable)) => {
                self.note = Some(tr!("Not saved: {encoding} has no place for some of the characters.", encoding = encoding.name()));
            }
            Err(Some(SaveError::Io(err))) => self.note = Some(tr!("Not saved: {error}", error = err)),
        }
        cx.notify();
    }

    /// The file was changed by someone else since it was read: overwrite
    /// it with the text here, read it anew – or neither.
    fn ask_overwrite(&mut self, then: Option<AfterSaving>, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.shown_name();
        let weak = cx.entity().downgrade();
        let then = Rc::new(RefCell::new(then));
        let overwrite = {
            let weak = weak.clone();
            move |window: &mut Window, cx: &mut App| {
                let then = then.borrow_mut().take();
                weak.update(cx, |this, cx| this.save(true, then, window, cx)).ok();
            }
        };
        let reload = move |window: &mut Window, cx: &mut App| {
            weak.update(cx, |this, cx| this.discard(window, cx)).ok();
        };
        let choices = Choices::new(
            vec![Choice::cancel(tr!("Cancel")), Choice::new(tr!("Read it anew"), Kind::Plain, reload), Choice::new(tr!("Overwrite"), Kind::Danger, overwrite)],
            0,
            cx,
        );
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog
                .title(tr!("Changed on disk"))
                .w(px(460.))
                .child(div().text_sm().child(tr!(
                    "{name} was changed by someone else since it was read. Overwrite it with the text here, or read it anew and give up the changes here?",
                    name = name.clone()
                )))
                .choices(&choices, window, cx)
        });
    }

    /// Runs `then` once the text edited is saved or given up, asking which
    /// (or neither) – right away (after this) if nothing was changed.
    pub fn when_saved(&mut self, then: AfterSaving, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dirty {
            return window.defer(cx, then);
        }
        let name = self.shown_name();
        let weak = cx.entity().downgrade();
        let then = Rc::new(RefCell::new(Some(then)));
        let save = {
            let (weak, then) = (weak.clone(), then.clone());
            move |window: &mut Window, cx: &mut App| {
                let then = then.borrow_mut().take();
                weak.update(cx, |this, cx| this.save(false, then, window, cx)).ok();
            }
        };
        let discard = move |window: &mut Window, cx: &mut App| {
            weak.update(cx, |this, cx| this.discard(window, cx)).ok();
            if let Some(then) = then.borrow_mut().take() {
                then(window, cx);
            }
        };
        let choices = Choices::new(
            vec![Choice::cancel(tr!("Cancel")), Choice::new(tr!("Discard"), Kind::Danger, discard), Choice::new(tr!("Save"), Kind::Plain, save)],
            2,
            cx,
        );
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog
                .title(tr!("Unsaved changes"))
                .w(px(440.))
                .child(div().text_sm().child(tr!("Save the changes to {name}?", name = name.clone())))
                .choices(&choices, window, cx)
        });
    }

    /// The changes given up: the file is read anew.
    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dirty = false;
        self.note = None;
        self.reload(cx);
        window.refresh();
    }

    fn shown_name(&self) -> String {
        self.shown.as_deref().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// Looks every few seconds (on a thread) whether the file shown as
    /// text was changed by someone else: unchanged here, it is read anew.
    fn watch_file(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.shown.clone() else { return };
        self._poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let now = cx.background_executor().spawn({
                    let path = path.clone();
                    async move { Stamp::of(&path).ok() }
                });
                let now = now.await;
                if !this.update(cx, |this, cx| this.file_looked_at(&path, now, cx)).unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    /// The file shown as text is as `now` (`None`: gone). Whether to look
    /// again.
    fn file_looked_at(&mut self, path: &Path, now: Option<Stamp>, cx: &mut Context<Self>) -> bool {
        let Content::Text { info: Some(info), editor, .. } = &self.content else { return false };
        if self.shown.as_deref() != Some(path) {
            return false;
        }
        if self.saving.is_some() || now == Some(info.stamp) {
            return true;
        }
        if self.dirty || now.is_none() {
            let note = if now.is_none() { tr!("The file is gone.") } else { tr!("Changed on disk since it was read.") };
            if self.note.as_deref() != Some(note) {
                self.note = Some(note.to_string());
                cx.notify();
            }
            return true;
        }
        // Read anew where it was scrolled to.
        self.keep_scroll = editor.as_ref().map(|editor| editor.read(cx).scroll_offset());
        self.reload(cx);
        false
    }

    /// Reads the file in the background, after a moment: arrowing through a
    /// list, only the file kept selected is read (a newer selection drops
    /// this task). With `native` its previewer may show it.
    fn load(&mut self, path: PathBuf, native: bool, cx: &mut Context<Self>) {
        let limit = crate::preview_limit::bytes(cx);
        let mode = self.mode;
        let encoding = self.encoding.as_ref().filter(|(chosen, _)| *chosen == path).map(|(_, encoding)| *encoding);
        self._task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let read = cx.background_executor().spawn({
                let path = path.clone();
                async move {
                    match mode {
                        ViewMode::Preview => find(&path, native, limit, encoding),
                        ViewMode::Text => find_text(&path, limit, encoding),
                        ViewMode::Hex => find_hex(&path),
                    }
                }
            });
            let found = read.await;
            this.update(cx, |this, cx| {
                if this.shown.as_deref() != Some(path.as_path()) {
                    return;
                }
                this.content = match found {
                    Found::Text { text, truncated, form, pretty, limit, info } => Content::Text {
                        text: text.into(),
                        pretty: pretty.map(SharedString::from),
                        limit,
                        language: form.map_or_else(|| language_of(&path), |f| f.language().to_string()).into(),
                        truncated,
                        rendered: mode == ViewMode::Preview && form.is_some(),
                        form,
                        info,
                        editor: None,
                        view: None,
                    },
                    Found::Native => {
                        this.start_native = true;
                        Content::Native(path)
                    }
                    Found::Archive(contents) => Content::Archive(Rc::new(contents)),
                    Found::Locked(lock) => Content::Locked { path, lock },
                    Found::Picture(picture) => Content::Image(picture),
                    Found::Hex { len } => Content::Hex { path, len, view: None },
                    Found::Lines { start, encoding, binary } => Content::Lines { source: Source { path, start, encoding, binary }, view: None },
                    Found::Nothing => Content::Other(path),
                };
                this.dirty = false;
                this.note = None;
                this._edits = None;
                if matches!(this.content, Content::Text { info: Some(_), .. }) {
                    this.watch_file(cx);
                } else {
                    this._poll = None;
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// The native pane stops showing (another file or none).
    fn leave_native(&mut self) {
        if let Some(pane) = &self.pane {
            pane.clear();
        }
        self.start_native = false;
        self.placed = None;
        self.native_since = None;
        self._watch = None;
    }

    /// Gives the native pane the file and keeps it placed over the panel,
    /// hidden while menus, dialogs or the settings cover it.
    fn begin_native(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self
            .pane
            .get_or_insert_with(|| {
                let bg = cx.theme().background.to_rgb();
                let channel = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
                let color = channel(bg.b) << 16 | channel(bg.g) << 8 | channel(bg.r);
                Rc::new(PreviewPane::new(explorer_menu::window_handle(window), color))
            })
            .clone();
        self.placed = None;
        self.native_since = Some(Instant::now());
        pane.show(path);
        self._watch = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(WATCH).await;
                let going = this.update_in(cx, |this, window, cx| this.keep_native_placed(window, cx)).unwrap_or(false);
                if !going {
                    break;
                }
            }
        }));
    }

    /// One step of keeping the native pane in place; false once it is over.
    fn keep_native_placed(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let (Content::Native(path), Some(pane)) = (&self.content, &self.pane) else { return false };
        let status = pane.status();
        let stuck = status == PreviewStatus::Loading && self.native_since.is_some_and(|t| t.elapsed() > NATIVE_PATIENCE);
        if status == PreviewStatus::Failed || stuck {
            // Read without previewer: an office document still shows its text.
            let path = path.clone();
            pane.clear();
            if stuck {
                // Its thread may hang in the previewer: a new pane next time.
                self.pane = None;
            }
            self.content = Content::Loading;
            self.load(path, false, cx);
            cx.notify();
            return false;
        }
        // Menus take the keyboard focus; dialogs are known to the window.
        let menu_open = window.context_stack().iter().any(|context| context.contains("PopupMenu"));
        let visible = self.active && !self.covered && !menu_open && !window.has_active_dialog(cx);
        let Some(area) = self.area.get() else { return true };
        let scale = window.scale_factor();
        let px = |v: Pixels| (f32::from(v) * scale).round() as i32;
        let rect = (px(area.origin.x), px(area.origin.y), px(area.size.width), px(area.size.height));
        if self.placed != Some((rect, visible)) {
            self.placed = Some((rect, visible));
            pane.place(rect, visible);
        }
        true
    }
}

/// How the lines of text end, in the bar above it.
fn line_ending_label(ending: LineEnding, color: Hsla) -> AnyElement {
    div().debug_selector(|| "preview-line-ending".into()).text_color(color).child(ending.name()).into_any_element()
}

fn ending(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// What reading a file found.
enum Found {
    /// `form`: shown rendered (Markdown, a web page, SVG, an office
    /// document's text). `info`: how the file is written (not for a
    /// document's text, a binary file's characters).
    Text { text: String, truncated: bool, form: Option<Form>, pretty: Option<String>, limit: u64, info: Option<TextInfo> },
    /// Its previewer shows it.
    Native,
    /// An archive's entries.
    Archive(Contents),
    /// An archive whose names are encrypted, none of this session's
    /// passwords opening it.
    Locked(platzwart_archive::Lock),
    /// A picture of it, this file (the system's thumbnail of it).
    Picture(PathBuf),
    /// None of these: its bytes, `len` of them.
    Hex { len: u64 },
    /// Text for the line view, from `start`: too large for the editor, or
    /// a binary file's characters.
    Lines { start: u64, encoding: Encoding, binary: bool },
    /// Not readable.
    Nothing,
}

/// Reads the file (blocking): as text (up to `limit`; read as `encoding`
/// if one was chosen), else through its previewer (if `native` and one is
/// installed), else an office document's text.
fn find(path: &Path, native: bool, limit: u64, encoding: Option<Encoding>) -> Found {
    let ending = ending(path);
    let previewer = native && PreviewPane::has_handler(path);
    let as_text = !NOT_TEXT.contains(&ending.as_str()) && !(previewer && RENDERED.contains(&ending.as_str()));
    let form = Form::of(path);
    if as_text && let Some((len, Some((written, start)))) = sniff(path, encoding) {
        // Too large for the editor: whole, in the line view – but what is
        // rendered is rendered from its start.
        if len > limit.min(MAX_EDIT) && form.is_none_or(Form::is_code) {
            return Found::Lines { start, encoding: written, binary: false };
        }
        let limit = form.map_or(limit, |f| f.limit(limit));
        if let Some((decoded, truncated, info)) = read_text(path, limit, encoding) {
            let pretty = form.and_then(|f| f.laid_out(&decoded.text));
            return Found::Text { text: decoded.text, truncated, form, pretty, limit, info: Some(info) };
        }
    }
    if previewer {
        return Found::Native;
    }
    if platzwart_archive::is_document(path)
        && let Ok(document) = platzwart_archive::read_document(path, MAX_FORMATTED as usize)
        && !document.blocks.is_empty()
    {
        return Found::Text {
            text: document_markdown(&document),
            truncated: document.truncated,
            form: Some(Form::Document),
            pretty: None,
            limit: MAX_FORMATTED,
            info: None,
        };
    }
    if platzwart_archive::ExtractKind::of(path).is_some() {
        match platzwart_archive::list(path, MAX_ENTRIES, None) {
            Ok(contents) => return Found::Archive(contents),
            // Its names encrypted: a password of this session may open
            // them – else it says so (the preview never asks by itself).
            Err(platzwart_archive::ArchiveError::PasswordNeeded) => {
                for password in crate::archive_lock::candidates(path) {
                    if let Ok(contents) = platzwart_archive::list(path, MAX_ENTRIES, Some(&password)) {
                        crate::archive_lock::remember(path, &password);
                        return Found::Archive(contents);
                    }
                }
                if let Ok(Some(lock)) = platzwart_archive::lock(path) {
                    return Found::Locked(lock);
                }
            }
            Err(_) => {}
        }
    }
    // What the desktop's thumbnailers draw of it (Linux: PDFs, videos …;
    // macOS: Quick Look's thumbnail).
    if let Some(picture) = platzwart_shell::thumbnail_file(path, PICTURE) {
        return Found::Picture(picture);
    }
    // Everything else: its bytes.
    find_hex(path)
}

/// The file's text (blocking), whatever it is: in the editor up to
/// `limit` (as `encoding`, if one was chosen), larger in the line view; a
/// binary file's characters in the line view, control characters as `·`.
fn find_text(path: &Path, limit: u64, encoding: Option<Encoding>) -> Found {
    let binary = Found::Lines { start: 0, encoding: Encoding::fallback(), binary: true };
    match sniff(path, encoding) {
        Some((len, Some((written, start)))) if len > limit.min(MAX_EDIT) => Found::Lines { start, encoding: written, binary: false },
        Some((_, Some(_))) => match read_text(path, limit, encoding) {
            Some((decoded, truncated, info)) => Found::Text { text: decoded.text, truncated, form: Form::of(path), pretty: None, limit, info: Some(info) },
            None => binary,
        },
        Some((_, None)) => binary,
        None => Found::Nothing,
    }
}

/// What the start of a file tells (blocking): its size, and – if it is text
/// or `encoding` was chosen – how it is written and where its text begins
/// (after a byte order mark). `None` if it cannot be read.
fn sniff(path: &Path, encoding: Option<Encoding>) -> Option<(u64, Option<(Encoding, u64)>)> {
    let (bytes, meta) = read_start(path, SNIFF)?;
    let len = meta.len();
    let found = text::detect(&bytes);
    let bom = |encoding: Encoding| match encoding {
        Encoding::Utf8 => 3,
        Encoding::Utf16Le | Encoding::Utf16Be => 2,
        _ => 0,
    };
    let written = match encoding {
        Some(chosen) => Some((chosen, if found == Some((chosen, true)) { bom(chosen) } else { 0 })),
        None => found.map(|(written, has_bom)| (written, if has_bom { bom(written) } else { 0 })),
    };
    Some((len, written))
}

/// The file's bytes (blocking: its size is looked up).
fn find_hex(path: &Path) -> Found {
    std::fs::File::open(path).and_then(|file| file.metadata()).map_or(Found::Nothing, |meta| Found::Hex { len: meta.len() })
}

/// An office document's text as Markdown, its text kept literally. List
/// items keep their labels ("1.a)"), so they are lines of their own,
/// indented, rather than Markdown lists. Slides are separated by rules.
fn document_markdown(document: &Document) -> String {
    let mut out = String::new();
    let mut after_item = false;
    for block in &document.blocks {
        let item = matches!(block, Block::ListItem { .. });
        let first = out.is_empty();
        if !first {
            // Items of a list follow each other line by line (hard breaks).
            out.push_str(if item && after_item { "\\\n" } else { "\n\n" });
        }
        after_item = item;
        match block {
            Block::Slide { number, title } => {
                if !first {
                    out.push_str("---\n\n");
                }
                out.push_str("## ");
                literal(&mut out, &tr!("Slide {number}", number = number));
                if let Some(title) = title {
                    out.push_str(" – ");
                    literal(&mut out, title);
                }
            }
            Block::Sheet(name) => {
                out.push_str("## ");
                literal(&mut out, name);
            }
            Block::Heading { level, text } => {
                out.push_str(&"#".repeat(usize::from(*level)));
                out.push(' ');
                literal(&mut out, &text.replace('\n', " "));
            }
            Block::Paragraph(text) => literal(&mut out, text),
            Block::ListItem { level, label, text } => {
                // Wide spaces: Markdown keeps them (unlike plain ones).
                out.extend(std::iter::repeat_n('\u{2003}', 2 * usize::from(*level)));
                if !label.is_empty() {
                    literal(&mut out, label);
                    out.push(' ');
                }
                literal(&mut out, text);
            }
            Block::Table(rows) => {
                let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
                for (ix, row) in rows.iter().enumerate() {
                    if ix > 0 {
                        out.push('\n');
                    }
                    out.push('|');
                    for column in 0..columns {
                        out.push(' ');
                        literal(&mut out, row.get(column).map_or("", String::as_str));
                        out.push_str(" |");
                    }
                    if ix == 0 {
                        // The first row is the table's head.
                        out.push_str("\n|");
                        out.push_str(&" --- |".repeat(columns));
                    }
                }
            }
        }
    }
    out.push('\n');
    out
}

#[cfg(test)]
fn literal_string(text: &str) -> String {
    let mut out = String::new();
    literal(&mut out, text);
    out
}

/// Appends `text` so that Markdown shows it as it is: punctuation escaped,
/// line breaks as hard breaks, tabs as wide spaces.
fn literal(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\\n"),
            '\t' => out.push('\u{2003}'),
            c if c.is_ascii_punctuation() => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
}

/// An image of a Markdown or HTML file (see [`image_at`]).
fn image_source(uri: &SharedUri, folder: Option<&Path>) -> ImageSource {
    match image_at(uri.as_ref(), folder, network_drive_server) {
        ImageAt::Web => ImageSource::from(uri.clone()),
        ImageAt::File(path) => ImageSource::from(path),
        // Nothing to load: it stays empty.
        ImageAt::Refused => ImageSource::from(PathBuf::new()),
    }
}

#[derive(Debug, PartialEq)]
enum ImageAt {
    Web,
    File(PathBuf),
    Refused,
}

/// Where an image of a Markdown or HTML file is: a path relative to the
/// file's folder (or absolute), else a web address. On another computer of
/// the network (`\\server\…`, `//server/…`) only if the user is connected
/// there already: the server the file itself lies on, or one a network
/// drive is connected to (`connected`). Never on any other: Windows would
/// sign in there with the user's account on its own – a file shown could
/// send the user's password hash wherever it likes.
fn image_at(url: &str, folder: Option<&Path>, connected: impl Fn(&str) -> bool) -> ImageAt {
    let path = url.strip_prefix("file:///").or_else(|| url.strip_prefix("file://")).unwrap_or(url);
    if path.contains("://") || path.starts_with("data:") {
        return ImageAt::Web;
    }
    let path = percent_decoded(path.split(['#', '?']).next().unwrap_or_default());
    let path = Path::new(&path);
    let path = match folder {
        Some(folder) if path.is_relative() => folder.join(path),
        _ => path.to_path_buf(),
    };
    let Some(server) = server_of(&path) else { return ImageAt::File(path) };
    let own = folder.and_then(server_of);
    if !server.is_empty() && (own.as_deref() == Some(server.as_str()) || connected(&server)) {
        ImageAt::File(path)
    } else {
        ImageAt::Refused
    }
}

/// The computer of the network `path` lies on, in lower case; `None` on a
/// drive of this computer. Other paths of Windows' own (`\\.\…`, `\\?\…`
/// not of a drive) give an empty name: never one connected to.
fn server_of(path: &Path) -> Option<String> {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(prefix)) = path.components().next() else { return None };
    match prefix.kind() {
        Prefix::Disk(_) | Prefix::VerbatimDisk(_) => None,
        Prefix::UNC(server, _) | Prefix::VerbatimUNC(server, _) => Some(server.to_string_lossy().to_lowercase()),
        Prefix::Verbatim(_) | Prefix::DeviceNS(_) => Some(String::new()),
    }
}

/// Whether a network drive is connected to `server` (lower case). The
/// list is read again after a few seconds at most: images are looked up
/// whenever the page is drawn.
fn network_drive_server(server: &str) -> bool {
    use std::sync::{Mutex, PoisonError};
    static SERVERS: Mutex<Option<(Instant, Vec<String>)>> = Mutex::new(None);
    let mut servers = SERVERS.lock().unwrap_or_else(PoisonError::into_inner);
    if !servers.as_ref().is_some_and(|(read, _)| read.elapsed() < Duration::from_secs(5)) {
        *servers = Some((Instant::now(), platzwart_core::browse::network_drive_servers()));
    }
    servers.as_ref().is_some_and(|(_, list)| list.iter().any(|s| s == server))
}

/// `%20` and the like decoded (Markdown links to files with spaces use them).
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut ix = 0;
    while ix < bytes.len() {
        let hex = |b: u8| char::from(b).to_digit(16);
        match (bytes[ix], bytes.get(ix + 1).and_then(|&b| hex(b)), bytes.get(ix + 2).and_then(|&b| hex(b))) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                ix += 3;
            }
            (b, _, _) => {
                out.push(b);
                ix += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The language name for the highlighter: the ending, or well-known names
/// without one (`Makefile`, `Dockerfile`, `CMakeLists.txt`).
fn language_of(path: &Path) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    match name.as_str() {
        "makefile" | "gnumakefile" => "make".into(),
        "dockerfile" => "dockerfile".into(),
        "cmakelists.txt" => "cmake".into(),
        ".gitignore" | ".gitattributes" | ".editorconfig" => "ini".into(),
        _ => match ending(path).as_str() {
            "" => "text".into(),
            "h" | "hh" | "hpp" | "hxx" | "cc" | "cxx" | "ino" => "cpp".into(),
            "csproj" | "vcxproj" | "props" | "targets" | "xaml" | "resx" | "manifest" | "plist" => "xml".into(),
            "ps1" | "psm1" | "psd1" => "powershell".into(),
            "bat" | "cmd" => "bat".into(),
            "log" | "txt" => "text".into(),
            other => other.into(),
        },
    }
}

/// The start of a text file (up to `limit`; read as `encoding` if one is
/// given), whether there is more, and how it is written; `None` for binary
/// files (see `text::detect`) or unreadable ones.
fn read_text(path: &Path, limit: u64, encoding: Option<Encoding>) -> Option<(text::Decoded, bool, TextInfo)> {
    let (bytes, meta) = read_start(path, limit)?;
    // Text by the rule the content search uses too.
    let decoded = match encoding {
        Some(encoding) => text::decode_as(&bytes, encoding),
        None => text::read(&bytes)?,
    };
    let truncated = meta.len() > limit;
    let info = TextInfo {
        encoding: decoded.encoding,
        line_ending: text::line_ending(&decoded.text),
        bom: decoded.bom,
        stamp: Stamp::from(&meta),
        editable: !truncated
            && meta.len() <= MAX_EDIT
            && meta.is_file()
            && !meta.permissions().readonly()
            && text::round_trips(&bytes, &decoded),
    };
    Some((decoded, truncated, info))
}

/// The first `limit` bytes of a file, and what the system tells of it.
fn read_start(path: &Path, limit: u64) -> Option<(Vec<u8>, std::fs::Metadata)> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    let mut bytes = Vec::with_capacity(meta.len().min(limit) as usize);
    file.take(limit).read_to_end(&mut bytes).ok()?;
    Some((bytes, meta))
}

impl PreviewPanel {
    /// An archive's entries as a table like the Files panel's; above it a
    /// line with what it holds.
    fn render_archive(&mut self, contents: Rc<Contents>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let table = match &self.archive_table {
            Some(table) => table.clone(),
            None => {
                let table = cx.new(|cx| {
                    TableState::new(ArchiveTable::default(), window, cx).row_selectable(false).col_selectable(false).col_movable(false)
                });
                // Widths dragged stay when the table reads its columns anew.
                self._archive_widths = Some(cx.subscribe(&table, |_, table, event: &TableEvent, cx| {
                    if let TableEvent::ColumnWidthsChanged(widths) = event {
                        table.update(cx, |t, _| t.delegate_mut().widths = widths.clone());
                    }
                }));
                self.archive_table = Some(table.clone());
                table
            }
        };
        if !table.read(cx).delegate().shows(&contents) {
            table.update(cx, |t, cx| {
                t.delegate_mut().set_contents(contents.clone());
                t.refresh(cx);
            });
        }
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let entries = &contents.entries;
        let files = entries.iter().filter(|e| !e.is_dir).count();
        let bytes: u64 = entries.iter().map(|e| e.size).sum();
        let summary = trn!(files, "{n} file, {size} unpacked", "{n} files, {size} unpacked", size = format::bytes(bytes));
        let summary = if contents.truncated {
            format!("{summary} · {}", tr!("only the first {n} entries", n = format::count(MAX_ENTRIES as u64)))
        } else {
            summary
        };
        let summary = match table.read(cx).delegate().filtered() {
            Some((shown, total)) => {
                let shown = tr!("{n} of {total} shown", n = format::count(shown as u64), total = format::count(total as u64));
                format!("{summary} · {shown}")
            }
            None => summary,
        };
        // Locked: how, beside it.
        let locked = contents.lock.map(|lock| {
            let how = if lock.names {
                tr!("Encrypted with {method}, the names of its files too.", method = lock.method)
            } else {
                tr!("Encrypted with {method}.", method = lock.method)
            };
            h_flex()
                .debug_selector(|| "archive-lock".into())
                .gap_1()
                .child(Icon::new(IconName::Lock).xsmall())
                .child(format!("{how} {}", tr!("Extracting needs the password.")))
        });
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_x_3()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(muted)
                    .border_b_1()
                    .border_color(border)
                    .child(summary)
                    .children(locked),
            )
            .child(crate::tables::table(&table, cx).id("archive-table").flex_1().min_h_0())
            .into_any_element()
    }
}

impl Focusable for PreviewPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PreviewPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.start_native
            && let Content::Native(path) = &self.content
        {
            let path = path.clone();
            self.start_native = false;
            self.begin_native(&path, window, cx);
        }

        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let centered = |child: AnyElement| {
            v_flex().size_full().items_center().justify_center().gap_2().p_4().text_sm().text_color(muted).child(child)
        };
        self.keep_images(window, cx);
        let images = self.images.clone();
        let picture = match &self.content {
            Content::Image(path) => Some(path.clone()),
            _ => None,
        };
        let picture = picture.map(|path| self.render_picture(&path, &images, window, cx));
        let archive = match &self.content {
            Content::Archive(contents) => Some(contents.clone()),
            _ => None,
        };
        let mut archive = archive.map(|contents| self.render_archive(contents, window, cx));
        let hex = match &mut self.content {
            Content::Hex { path, len, view } => Some(
                view.get_or_insert_with(|| {
                    let (path, len) = (path.clone(), *len);
                    cx.new(|cx| HexView::new(path, len, window, cx))
                })
                .clone(),
            ),
            _ => None,
        };
        let mut hex = hex.map(|view| {
            let field = view.read(cx).goto_field().clone();
            let bar = self.render_bar(
                vec![div().w(px(170.)).debug_selector(|| "hex-goto".into()).child(Input::new(&field).xsmall()).into_any_element()],
                cx,
            );
            v_flex().size_full().child(bar).child(div().flex_1().min_h_0().child(view)).into_any_element()
        });
        let lines = match &mut self.content {
            Content::Lines { source, view } => Some(
                view.get_or_insert_with(|| {
                    let source = source.clone();
                    cx.new(|cx| LineView::new(source, cx))
                })
                .clone(),
            ),
            _ => None,
        };
        let mut lines = lines.map(|view| {
            let bar = self.render_lines_bar(&view, cx);
            v_flex().size_full().child(bar).child(div().flex_1().min_h_0().child(view)).into_any_element()
        });
        let (mut text_bar, wrap) = match &self.content {
            Content::Text { info, form, rendered, .. } => (Some(self.render_text_bar(*info, *form, *rendered, cx)), self.wraps(*form)),
            _ => (None, false),
        };
        let editable = self.editable();
        let mut fresh_editor = None;
        let controls = self.render_controls(cx);
        // The lists the file shown is marked for, at the top left.
        let marks = self.shown.as_ref().and_then(|path| crate::marks::badges(&crate::marks::lists_shown(path, cx), cx));
        let exif = self.render_exif(cx);
        let body: AnyElement = match &mut self.content {
            Content::Hint(text) => centered(div().child(*text).into_any_element()).into_any_element(),
            Content::Loading => centered(div().child(tr!("Loading …")).into_any_element()).into_any_element(),
            Content::Image(_) => picture.unwrap_or_else(|| div().into_any_element()),
            Content::Text { text, pretty, language, truncated, limit, rendered, form, editor, view, info: _ } => {
                let rendered = *rendered;
                let code = form.is_some_and(Form::is_code);
                let shown: AnyElement = if rendered && *form == Some(Form::Svg) {
                    let path = self.shown.clone().unwrap_or_default();
                    div().flex_1().min_h_0().p_2().child(img(path).size_full().object_fit(ObjectFit::Contain)).into_any_element()
                } else if rendered && !code {
                    let html = *form == Some(Form::Html);
                    let view = view
                        .get_or_insert_with(|| {
                            let text = text.clone();
                            cx.new(|cx| if html { TextViewState::html(&text, cx) } else { TextViewState::markdown(&text, cx) })
                        })
                        .clone();
                    let folder = self.shown.as_deref().and_then(Path::parent).map(Path::to_path_buf);
                    div()
                        .flex_1()
                        .min_h_0()
                        .pl_3()
                        .pr_1()
                        .child(
                            TextView::new(&view)
                                .scrollable(true)
                                .selectable(true)
                                .size_full()
                                .image_source(move |uri| image_source(uri, folder.as_deref())),
                        )
                        .into_any_element()
                } else {
                    // Prose wraps and needs no line numbers; code the other way.
                    let markdown = matches!(form, Some(Form::Markdown | Form::Document));
                    // Code: laid out while formatted, else as it is.
                    let laid_out = pretty.as_ref().filter(|_| rendered);
                    let fresh = editor.is_none();
                    let editor = editor
                        .get_or_insert_with(|| {
                            let (text, language) = (laid_out.unwrap_or(text).clone(), language.clone());
                            cx.new(|cx| {
                                EditorState::new(window, cx)
                                    .language(language)
                                    .line_number(!markdown)
                                    .soft_wrap(wrap)
                                    .default_value(text)
                            })
                        })
                        .clone();
                    if fresh {
                        fresh_editor = Some(editor.clone());
                    }
                    Editor::new(&editor).readonly(!editable).bordered(false).flex_1().min_h_0().into_any_element()
                };
                v_flex()
                    .size_full()
                    .children(text_bar.take())
                    .child(shown)
                    .when(*truncated, |this| {
                        let limit = *limit;
                        this.child(
                            div()
                                .px_2()
                                .py_1()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("Only the first {size} are shown.", size = format::bytes(limit))),
                        )
                    })
                    .into_any_element()
            }
            Content::Native(_) => {
                // The native window lies over this area; it is measured here.
                // Above it a strip for the buttons, which it would cover.
                let area = self.area.clone();
                v_flex()
                    .size_full()
                    .child(div().flex_shrink_0().h(px(NATIVE_STRIP)))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .relative()
                            .child(centered(div().child(tr!("Loading …")).into_any_element()))
                            // At the top left: without, it would sit below the text.
                            .child(
                                canvas(move |bounds, _, _| area.set(Some(bounds)), |_, _, _, _| {})
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .size_full(),
                            ),
                    )
                    .into_any_element()
            }
            Content::Archive(_) => archive.take().unwrap_or_else(|| div().into_any_element()),
            Content::Locked { path, lock } => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let (path, lock) = (path.clone(), *lock);
                let panel = cx.entity().downgrade();
                centered(
                    v_flex()
                        .items_center()
                        .gap_2()
                        .child(Icon::new(IconName::Lock).large())
                        .child(div().text_color(theme.foreground).child(name))
                        .child(tr!("Encrypted with {method}, the names of its files too.", method = lock.method))
                        .child(
                            div().debug_selector(|| "preview-password".into()).child(
                                Button::new("preview-password")
                                    .small()
                                    .primary()
                                    .label(tr!("Enter password …"))
                                    .on_click(move |_, window, cx| {
                                        let (panel, shown) = (panel.clone(), path.clone());
                                        // Opened: read again – the password is
                                        // this session's now.
                                        let answer: crate::archive_lock::Answer = Box::new(move |password, _, cx| {
                                            if password.is_some() {
                                                panel
                                                    .update(cx, |p, cx| {
                                                        if p.shown.as_deref() == Some(shown.as_path()) {
                                                            p.reload(cx);
                                                        }
                                                    })
                                                    .ok();
                                            }
                                        });
                                        crate::archive_lock::ask(path.clone(), lock, window, cx, answer);
                                    }),
                            ),
                        )
                        .into_any_element(),
                )
                .into_any_element()
            }
            Content::Hex { .. } => hex.take().unwrap_or_else(|| div().into_any_element()),
            Content::Lines { .. } => lines.take().unwrap_or_else(|| div().into_any_element()),
            Content::Other(path) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let open = path.clone();
                centered(
                    v_flex()
                        .items_center()
                        .gap_2()
                        .child(Icon::new(IconName::File).large())
                        .child(div().text_color(theme.foreground).child(name))
                        .child(tr!("This file cannot be read."))
                        .child(
                            Button::new("preview-open")
                                .small()
                                .primary()
                                .label(tr!("Open"))
                                .on_click(move |_, _, cx| crate::shell::open(&open, cx)),
                        )
                        .into_any_element(),
                )
                .into_any_element()
            }
        };
        // A new editor: scrolled as the one before it (the same file read
        // anew), its changes followed.
        if let Some(editor) = fresh_editor {
            if let Some(offset) = self.keep_scroll.take() {
                editor.update(cx, |e, cx| e.set_scroll_offset(offset, cx));
            }
            self._edits = Some(cx.subscribe_in(&editor, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.edited(window, cx);
                }
            }));
        }
        let double_click_toggles = !matches!(self.content, Content::Text { .. } | Content::Archive(_) | Content::Hex { .. } | Content::Lines { .. });
        // Full screen shows pictures on black, as a slide show (text and
        // archive tables keep the theme's ground).
        let ground = if self.fullscreen && double_click_toggles { black() } else { theme.background };
        let panel = div()
            .id("preview-panel")
            .debug_selector(|| "preview-panel".into())
            .track_focus(&self.focus)
            // Clicked: the files selected next come here.
            .capture_any_mouse_down(cx.listener(|_, _, _, cx| cx.emit(PreviewEvent::Activated)))
            .size_full()
            .relative()
            .bg(ground)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.on_key(event, window, cx)))
            // In full screen a notch of the wheel: the next or previous file
            // (text scrolls; a touchpad steps every 60 pixels).
            .when(self.fullscreen && double_click_toggles, |this| {
                this.on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                    if this.zoom.is_some() {
                        return;
                    }
                    let step = match event.delta {
                        ScrollDelta::Lines(lines) => lines.y,
                        ScrollDelta::Pixels(pixels) => {
                            this.wheel_rest += f32::from(pixels.y);
                            let steps = (this.wheel_rest / 60.).trunc();
                            this.wheel_rest -= steps * 60.;
                            steps
                        }
                    };
                    if step != 0. {
                        cx.emit(PreviewEvent::Step(if step > 0. { -1 } else { 1 }));
                        cx.stop_propagation();
                    }
                }))
            })
            // A double click: full screen and back (text keeps its own: words).
            .when(double_click_toggles, |this| {
                this.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        if event.click_count == 2 {
                            this.zoom = None;
                            this.set_fullscreen(!this.fullscreen, window, cx);
                        }
                    }),
                )
            })
            .child(body)
            .children(marks.map(|marks| div().id("preview-marks").debug_selector(|| "preview-marks".into()).absolute().top_1().left_1().child(marks)))
            .children(controls)
            .children(exif);
        // In full screen the app shows nothing else: the panel is the window.
        panel.into_any_element()
    }
}

/// Where a picture `length` long starts in a room `room` long (from `start`)
/// at 100 %: centred if it fits; else the pointer's place in the room tells
/// which part shows – at the left edge the picture's left edge, and so on.
fn zoom_offset(pointer: Pixels, start: Pixels, room: Pixels, length: Pixels) -> Pixels {
    if length <= room {
        (room - length) / 2.
    } else {
        let share = ((pointer - start) / room).clamp(0., 1.);
        -((length - room) * share)
    }
}

/// Whether `pointer` is at the middle of the right edge of `bounds` – where
/// what a photo tells shows.
fn at_exif_edge(bounds: Bounds<Pixels>, pointer: Point<Pixels>) -> bool {
    let edge = px(80.).min(bounds.size.width / 4.);
    bounds.contains(&pointer)
        && pointer.x >= bounds.right() - edge
        && (pointer.y - bounds.center().y).abs() <= bounds.size.height / 4.
}

/// Whether the file may be a photo (it may tell something about itself).
fn is_photo_path(path: &Path) -> bool {
    path.file_name().is_some_and(|name| platzwart_core::photo::is_photo(&name.to_string_lossy()))
}

/// A file's modification time, as the scan keeps it (seconds since 1970).
fn modified_of(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::{Content, Form, Found, PreviewPanel, SETTLE, ViewMode, document_markdown, find, language_of, percent_decoded};

    /// What the preview reads at most, in these tests.
    const LIMIT: u64 = 4 * 1024 * 1024;
    use gpui_kit::{AppContext as _, TestAppContext};
    use platzwart_archive::{Block, Document};
    use std::path::Path;

    /// A Word document's text keeps its characters (no Markdown slips in),
    /// list labels and line breaks; tables get a head.
    #[test]
    fn word_documents_as_markdown() {
        let item = |level, label: &str, text: &str| Block::ListItem { level, label: label.into(), text: text.into() };
        let document = Document {
            blocks: vec![
                Block::Heading { level: 2, text: "1. Ziele".into() },
                Block::Paragraph("Preis: 5 * 3 = 15 <netto>\nzweite Zeile".into()),
                item(0, "1.", "Eins"),
                item(1, "a)", "Unter_punkt"),
                item(0, "•", "# kein Titel"),
                Block::Table(vec![vec!["A|1".into(), "B".into()], vec!["C".into()]]),
            ],
            truncated: false,
        };
        assert_eq!(
            document_markdown(&document),
            "## 1\\. Ziele\n\n\
             Preis\\: 5 \\* 3 \\= 15 \\<netto\\>\\\nzweite Zeile\n\n\
             1\\. Eins\\\n\u{2003}\u{2003}a\\) Unter\\_punkt\\\n• \\# kein Titel\n\n\
             | A\\|1 | B |\n| --- | --- |\n| C |  |\n"
        );
        assert_eq!(percent_decoded("Bilder/mein%20Foto.png%"), "Bilder/mein Foto.png%");
    }

    /// Images of a page: beside it, anywhere on this computer, on the web –
    /// on another computer of the network only if connected there already
    /// (the page's own server, one with a network drive); never on any
    /// other, where Windows would sign in on its own.
    #[cfg(windows)]
    #[test]
    fn images_never_from_another_computer() {
        use super::{ImageAt, image_at};
        use std::path::PathBuf;
        let none = |_: &str| false;
        let drive_to_nas = |server: &str| server == "nas";
        let local = Some(Path::new(r"C:\Doku"));
        assert_eq!(image_at("bild%201.png", local, none), ImageAt::File(PathBuf::from(r"C:\Doku\bild 1.png")));
        assert_eq!(image_at("file:///D:/x.png", local, none), ImageAt::File(PathBuf::from("D:/x.png")));
        assert_eq!(image_at("https://example.org/x.png", local, none), ImageAt::Web);
        for far in [r"\\angreifer\x\bild.png", "//angreifer/x/bild.png", r"file:///\\angreifer\x\bild.png", r"\\.\pipe\x"] {
            assert_eq!(image_at(far, local, none), ImageAt::Refused, "{far}");
            assert_eq!(image_at(far, local, drive_to_nas), ImageAt::Refused, "{far}");
        }
        // Windows' own paths are no server, whatever is connected.
        assert_eq!(image_at(r"\\.\pipe\x", local, |_: &str| true), ImageAt::Refused);
        // Cut at its `?` as a query: nothing of the network is left.
        let verbatim = image_at(r"\\?\UNC\angreifer\x\b.png", local, none);
        assert!(!matches!(&verbatim, ImageAt::File(p) if super::server_of(p).is_some()), "{verbatim:?}");
        // A network drive to the NAS: its images, from any of its shares.
        assert_eq!(image_at(r"\\NAS\Fotos\bild.png", local, drive_to_nas), ImageAt::File(PathBuf::from(r"\\NAS\Fotos\bild.png")));
        assert_eq!(image_at("//nas/fotos/bild.png", local, drive_to_nas), ImageAt::File(PathBuf::from("//nas/fotos/bild.png")));
        assert_eq!(image_at(r"\\NAS\Fotos\bild.png", local, none), ImageAt::Refused);
        // A page on the NAS: images from all its shares, from no other server.
        let shared = Some(Path::new(r"\\NAS\Daten\Doku"));
        assert_eq!(image_at("bild.png", shared, none), ImageAt::File(PathBuf::from(r"\\NAS\Daten\Doku\bild.png")));
        assert_eq!(image_at(r"\\nas\daten\x.png", shared, none), ImageAt::File(PathBuf::from(r"\\nas\daten\x.png")));
        assert_eq!(image_at(r"\\nas\andere\x.png", shared, none), ImageAt::File(PathBuf::from(r"\\nas\andere\x.png")));
        assert_eq!(image_at(r"\\angreifer\daten\x.png", shared, none), ImageAt::Refused);
        assert_eq!(image_at(r"\\angreifer\daten\x.png", shared, drive_to_nas), ImageAt::Refused);
    }

    /// Slides begin with a heading (and, after the first, a rule); sheets
    /// with their name.
    #[test]
    fn slides_and_sheets_as_markdown() {
        let slide = |n: usize| super::literal_string(&tr!("Slide {number}", number = n));
        let document = Document {
            blocks: vec![
                Block::Slide { number: 1, title: Some("Agenda".into()) },
                Block::Paragraph("Text".into()),
                Block::Slide { number: 2, title: None },
                Block::Sheet("Umsatz 2024".into()),
            ],
            truncated: false,
        };
        assert_eq!(
            document_markdown(&document),
            format!("## {} – Agenda\n\nText\n\n---\n\n## {}\n\n## Umsatz 2024\n", slide(1), slide(2))
        );
    }

    /// Without Office (no previewer asked for) a Word document shows its
    /// text as Markdown; a Markdown file is shown formatted.
    #[test]
    fn word_and_markdown_files() {
        let dir = std::env::temp_dir().join(format!("platzwart-preview-docx-{}", std::process::id()));
        let source = dir.join("quelle");
        std::fs::create_dir_all(source.join("word")).unwrap();
        std::fs::write(
            source.join("word/document.xml"),
            r#"<w:document xmlns:w="w"><w:body><w:p><w:r><w:t>Hallo Welt</w:t></w:r></w:p></w:body></w:document>"#,
        )
        .unwrap();
        let zip = dir.join("bericht.zip");
        let spec = platzwart_archive::ArchiveSpec {
            output: zip.clone(),
            format: platzwart_archive::Format::Zip,
            level: platzwart_archive::Format::Zip.default_level(),
            base: source.clone(),
            entries: vec![source.join("word")],
        };
        platzwart_archive::create(&spec, None, &platzwart_archive::Progress::new()).unwrap();
        let docx = dir.join("Bericht.docx");
        std::fs::rename(&zip, &docx).unwrap();
        assert!(matches!(find(&docx, false, LIMIT, None), Found::Text { text, form: Some(Form::Document), truncated: false, .. } if text == "Hallo Welt\n"));

        let readme = dir.join("README.md");
        std::fs::write(&readme, "# Titel\n").unwrap();
        assert!(matches!(find(&readme, false, LIMIT, None), Found::Text { form: Some(Form::Markdown), .. }));
        // Web pages and drawings are the app's to render, previewer or not.
        let (page, drawing) = (dir.join("seite.html"), dir.join("bild.svg"));
        std::fs::write(&page, "<h1>Titel</h1><p>Text</p>").unwrap();
        std::fs::write(&drawing, "<svg xmlns=\"http://www.w3.org/2000/svg\"/>").unwrap();
        assert!(matches!(find(&page, true, LIMIT, None), Found::Text { form: Some(Form::Html), .. }));
        assert!(matches!(find(&drawing, true, LIMIT, None), Found::Text { form: Some(Form::Svg), .. }));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn languages() {
        assert_eq!(language_of(Path::new("src/main.rs")), "rs");
        assert_eq!(language_of(Path::new("a/b.HPP")), "cpp");
        assert_eq!(language_of(Path::new("Makefile")), "make");
        assert_eq!(language_of(Path::new("notes")), "text");
    }

    /// A source file arrives as text, with its language; a folder as a hint;
    /// a binary file without previewer as "no preview".
    #[gpui_kit::test]
    fn shows_files_by_kind(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (code, binary) = (dir.join("main.rs"), dir.join("data.platzwart-bin"));
        std::fs::write(&code, "fn main() {}\n").unwrap();
        std::fs::write(&binary, b"\0\x01\x02").unwrap();
        let panel = cx.new(PreviewPanel::new);

        panel.update(cx, |p, cx| p.show(Some(code.clone()), false, cx));
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        panel.read_with(cx, |p, _| match &p.content {
            Content::Text { text, language, truncated, .. } => {
                assert_eq!((text.as_ref(), language.as_ref(), *truncated), ("fn main() {}\n", "rs", false));
            }
            _ => panic!("not shown as text"),
        });

        panel.update(cx, |p, cx| p.show(Some(binary.clone()), false, cx));
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        panel.read_with(cx, |p, _| assert!(matches!(&p.content, Content::Hex { path, len: 3, .. } if *path == binary)));

        // Gone meanwhile: not readable.
        let gone = dir.join("weg.platzwart-bin");
        panel.update(cx, |p, cx| p.show(Some(gone.clone()), false, cx));
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        panel.read_with(cx, |p, _| assert!(matches!(&p.content, Content::Other(path) if *path == gone)));

        panel.update(cx, |p, cx| p.show(Some(dir.clone()), true, cx));
        panel.read_with(cx, |p, _| assert!(matches!(p.content, Content::Hint(_))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Markdown comes formatted; switched to its text, the next Markdown
    /// file comes as source too, and so does a web page – until switched back.
    #[gpui_kit::test]
    fn markdown_formatted_or_source(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-preview-md-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (first, second) = (dir.join("a.md"), dir.join("b.markdown"));
        std::fs::write(&first, "# A\n").unwrap();
        std::fs::write(&second, "# B\n").unwrap();
        let panel = cx.new(PreviewPanel::new);
        let rendered = |panel: &PreviewPanel| match &panel.content {
            Content::Text { rendered, language, .. } => {
                assert_eq!(language.as_ref(), "markdown");
                *rendered
            }
            _ => panic!("not shown as text"),
        };

        panel.update(cx, |p, cx| p.show(Some(first.clone()), false, cx));
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        assert!(panel.read_with(cx, |p, _| rendered(p)));
        panel.update(cx, |p, cx| p.set_mode(ViewMode::Text, cx));
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        assert!(!panel.read_with(cx, |p, _| rendered(p)));

        panel.update(cx, |p, cx| p.show(Some(second.clone()), false, cx));
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        assert!(!panel.read_with(cx, |p, _| rendered(p)));

        let page = dir.join("c.html");
        std::fs::write(&page, "<p>C</p>").unwrap();
        panel.update(cx, |p, cx| p.show(Some(page.clone()), false, cx));
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        panel.read_with(cx, |p, _| {
            assert!(matches!(&p.content, Content::Text { rendered: false, form: Some(Form::Html), language, .. } if language.as_ref() == "html"));
        });
        // Back to the preview: rendered again.
        panel.update(cx, |p, cx| p.set_mode(ViewMode::Preview, cx));
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        panel.read_with(cx, |p, _| assert!(matches!(&p.content, Content::Text { rendered: true, form: Some(Form::Html), .. })));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// JSON and XML come laid out; switched to the original, the next JSON
    /// file comes as it is too. A file beyond the size set is shown whole,
    /// in the line view.
    #[gpui_kit::test]
    fn json_and_xml_laid_out(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-preview-pretty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (first, second, xml, big) = (dir.join("a.json"), dir.join("b.jsonc"), dir.join("c.musicxml"), dir.join("d.json"));
        std::fs::write(&first, r#"{"a":[1,2]}"#).unwrap();
        std::fs::write(&second, r#"{"b":true}"#).unwrap();
        std::fs::write(&xml, "<score><part><note>C</note></part></score>").unwrap();
        std::fs::write(&big, format!("[{}1]", "1,".repeat(600_000))).unwrap();
        let panel = cx.new(PreviewPanel::new);
        let show = |path: &std::path::Path, cx: &mut TestAppContext| {
            panel.update(cx, |p, cx| p.show(Some(path.to_path_buf()), false, cx));
            cx.executor().advance_clock(SETTLE * 2);
            cx.run_until_parked();
            panel.read_with(cx, |p, _| match &p.content {
                Content::Text { rendered, pretty, language, truncated, limit, .. } => {
                    (*rendered, pretty.as_ref().map(|t| t.to_string()), language.to_string(), *truncated, *limit)
                }
                _ => panic!("not shown as text"),
            })
        };

        let (rendered, pretty, language, truncated, _) = show(&first, cx);
        assert_eq!((rendered, language.as_str(), truncated), (true, "json", false));
        assert_eq!(pretty.as_deref(), Some("{\n  \"a\": [\n    1,\n    2\n  ]\n}"));
        panel.update(cx, |p, cx| p.set_mode(ViewMode::Text, cx));
        assert!(!show(&second, cx).0, "the original kept for the next");
        panel.update(cx, |p, cx| p.set_mode(ViewMode::Preview, cx));

        let (rendered, pretty, language, ..) = show(&xml, cx);
        assert_eq!((rendered, language.as_str()), (true, "xml"));
        assert_eq!(pretty.as_deref(), Some("<score>\n  <part>\n    <note>C</note>\n  </part>\n</score>"));

        cx.update(|cx| crate::preview_limit::set_mb(1, cx));
        panel.update(cx, |p, cx| p.show(Some(big.clone()), false, cx));
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        panel.read_with(cx, |p, _| {
            assert!(matches!(&p.content, Content::Lines { source, .. } if source.path == big && !source.binary && source.start == 0), "in the line view");
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The native previewer is placed over the whole panel, from just below
    /// the strip for the buttons at the top right – not below the "Loading"
    /// text (drawn in a window that is never shown; no previewer is started).
    #[gpui_kit::test]
    fn native_area_covers_the_panel(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (panel, cx) = cx.add_window_view(|_, cx| PreviewPanel::new(cx));
        cx.simulate_resize(gpui_kit::size(gpui_kit::px(400.), gpui_kit::px(600.)));
        panel.update(cx, |p, cx| {
            p.shown = Some(std::path::PathBuf::from("bericht.pdf"));
            p.content = Content::Native(std::path::PathBuf::from("bericht.pdf"));
            cx.notify();
        });
        cx.run_until_parked();
        let area = panel.read_with(cx, |p, _| p.area.get()).expect("measured");
        assert_eq!(area.origin.y, gpui_kit::px(super::NATIVE_STRIP));
        assert_eq!(area.size.height, gpui_kit::px(600. - super::NATIVE_STRIP));
        // The buttons lie in the strip, above the native window.
        let fullscreen = cx.debug_bounds("preview-mode-hex").expect("the buttons drawn");
        assert!(fullscreen.bottom() <= area.origin.y, "{fullscreen:?} above {area:?}");
    }

    /// A web page is drawn rendered – no previewer, no "Loading" – and,
    /// switched, as its source (in a window that is never shown).
    #[gpui_kit::test]
    fn web_pages_rendered_and_as_source(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-preview-html-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let page = dir.join("seite.html");
        std::fs::write(&page, "<html><body><h1>Titel</h1><p>Ein <b>Absatz</b>.</p><table><tr><td>A</td><td>B</td></tr></table><img src=\"bild.png\"></body></html>").unwrap();
        cx.update(gpui_kit::init);
        let (panel, cx) = cx.add_window_view(|_, cx| PreviewPanel::new(cx));
        panel.update(cx, |p, cx| p.show(Some(page.clone()), false, cx));
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        panel.read_with(cx, |p, _| {
            let what = match &p.content { Content::Text { rendered, form, view, .. } => format!("text rendered={rendered} {form:?} view={}", view.is_some()), Content::Loading => "loading".into(), Content::Native(_) => "native".into(), _ => "other".into() };
            assert!(matches!(&p.content, Content::Text { rendered: true, form: Some(Form::Html), view: Some(_), .. }), "rendered: {what}");
        });
        panel.update(cx, |p, cx| p.set_mode(ViewMode::Text, cx));
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        panel.read_with(cx, |p, _| {
            assert!(matches!(&p.content, Content::Text { rendered: false, editor: Some(_), .. }), "source drawn");
        });
        assert!(cx.debug_bounds("preview-encoding").is_some() && cx.debug_bounds("preview-wrap").is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// While an archive column's value filter is open, the keys are its
    /// own: [F] goes into its search field, not to full screen. Escape
    /// closes it, and [F] is the preview's again.
    #[gpui_kit::test]
    fn an_archive_filter_has_the_keys(cx: &mut TestAppContext) {
        use gpui_kit::{Modifiers, MouseButton, px, size};
        use platzwart_archive::{ArchiveEntry, Contents};
        cx.update(gpui_kit::init);
        let (panel, cx) = cx.add_window_view(|_, cx| PreviewPanel::new(cx));
        cx.simulate_resize(size(px(900.), px(500.)));
        let entry = |path: &str| ArchiveEntry { path: path.to_string(), size: 10, is_dir: false, encrypted: false };
        let contents = Contents { entries: vec![entry("foto.png"), entry("film.mp4"), entry("text.txt")], truncated: false, lock: None };
        panel.update(cx, |p, cx| {
            p.content = Content::Archive(std::rc::Rc::new(contents));
            cx.notify();
        });
        cx.run_until_parked();
        let head = cx.debug_bounds("archive-head-2").expect("the type column's title");
        cx.simulate_mouse_down(head.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(head.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        let table = panel.read_with(cx, |p, _| p.archive_table.clone().expect("the table made"));
        let filter = table.read_with(cx, |t, _| t.delegate().popup().map(|p| p.filter().clone())).expect("open");

        cx.simulate_input("f");
        assert!(!panel.read_with(cx, |p, _| p.fullscreen), "no full screen");
        assert_eq!(filter.read_with(cx, |f, cx| f.shown(cx)), [], "searched for \"f\": no type has it");

        cx.simulate_keystrokes("escape");
        assert!(!table.read_with(cx, |t, _| t.delegate().filter_open()));
        assert!(!panel.read_with(cx, |p, _| p.fullscreen));
        cx.simulate_keystrokes("f");
        assert!(panel.read_with(cx, |p, _| p.fullscreen), "the preview's key again");
    }

    /// An archive locked with a password lists what it holds, a line above
    /// saying how it is locked – one that is not has no such line. With its
    /// names encrypted, nothing is listed: a button asks for the password
    /// (the preview itself never does); entered, the archive is listed.
    /// The password is this session's then (see `archive_lock`): this test
    /// locks with passwords of its own.
    #[gpui_kit::test]
    fn locked_archives_say_so(cx: &mut TestAppContext) {
        use gpui_kit::component::WindowExt as _;
        use gpui_kit::{Modifiers, px, size};
        use platzwart_archive::testing::{Locked, locked};
        let dir = std::env::temp_dir().join(format!("platzwart-preview-locked-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let files: &[(&str, &[u8])] = &[("brief.txt", b"Hallo"), ("daten/zahlen.bin", &[3u8; 2000])];
        let akten = dir.join("akten.zip");
        locked(&akten, files, Locked::ZipAes, "Vorschau-geheim-zip");
        let tresor = dir.join("tresor.7z");
        locked(&tresor, files, Locked::SevenZ { names: true }, "Vorschau-geheim-7z");
        let offen = dir.join("offen.zip");
        std::fs::write(dir.join("offen.txt"), "offen").unwrap();
        let spec = platzwart_archive::ArchiveSpec {
            output: offen.clone(),
            format: platzwart_archive::Format::Zip,
            level: 6,
            base: dir.clone(),
            entries: vec![dir.join("offen.txt")],
        };
        platzwart_archive::create(&spec, None, &platzwart_archive::Progress::new()).unwrap();
        match find(&tresor, false, LIMIT, None) {
            Found::Locked(lock) => assert!(lock.names, "{lock:?}"),
            _ => panic!("not locked"),
        }

        cx.update(gpui_kit::init);
        // In a window that can show dialogs.
        let (window, panel) = cx.update(|cx| {
            let options = gpui_kit::WindowOptions::default();
            gpui_kit::open_window(options, cx, |_, cx| cx.new(PreviewPanel::new)).expect("test window")
        });
        let cx = &mut gpui_kit::VisualTestContext::from_window(window, cx);
        cx.simulate_resize(size(px(900.), px(500.)));
        let show = |cx: &mut gpui_kit::VisualTestContext, path: &std::path::Path| {
            panel.update(cx, |p, cx| p.show(Some(path.to_path_buf()), false, cx));
            cx.executor().advance_clock(SETTLE * 2);
            cx.run_until_parked();
        };
        let listed = |cx: &mut gpui_kit::VisualTestContext| {
            panel.read_with(cx, |p, _| match &p.content {
                Content::Archive(contents) => contents.entries.iter().filter(|e| !e.is_dir).count(),
                _ => 0,
            })
        };
        show(cx, &akten);
        assert_eq!(listed(cx), 2, "listed without the password");
        assert!(cx.debug_bounds("archive-lock").is_some(), "the line says how it is locked");
        show(cx, &offen);
        assert_eq!(listed(cx), 1);
        assert!(cx.debug_bounds("archive-lock").is_none(), "not locked: no such line");

        show(cx, &tresor);
        assert!(panel.read_with(cx, |p, _| matches!(p.content, Content::Locked { .. })), "the names encrypted");
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)), "the preview never asks by itself");
        let button = cx.debug_bounds("preview-password").expect("the button drawn");
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)), "asked");
        cx.simulate_input("Vorschau-geheim-7z");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
        assert_eq!(listed(cx), 2, "listed with the password");
        assert!(cx.debug_bounds("archive-lock").is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// An archive shows what it holds in a table like the Files panel's:
    /// sorted by folder, a click on a title sorts by it (sizes largest
    /// first), the cells line up under their titles, and a double-click on
    /// a border fits the column (in a window never shown).
    #[gpui_kit::test]
    fn archives_list_their_entries(cx: &mut TestAppContext) {
        use gpui_kit::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, point, px, size};
        let dir = std::env::temp_dir().join(format!("platzwart-preview-zip-{}", std::process::id()));
        let source = dir.join("inhalt");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("liesmich.txt"), "Hallo").unwrap();
        std::fs::write(source.join("gross.bin"), vec![7u8; 4000]).unwrap();
        let zip = dir.join("paket.zip");
        let spec = platzwart_archive::ArchiveSpec {
            output: zip.clone(),
            format: platzwart_archive::Format::Zip,
            level: 6,
            base: dir.clone(),
            entries: vec![source.clone()],
        };
        platzwart_archive::create(&spec, None, &platzwart_archive::Progress::new()).unwrap();
        match find(&zip, false, LIMIT, None) {
            Found::Archive(contents) => assert!(contents.entries.iter().any(|e| e.path == "inhalt/liesmich.txt" && e.size == 5)),
            _ => panic!("not listed"),
        }

        cx.update(gpui_kit::init);
        let (panel, cx) = cx.add_window_view(|_, cx| PreviewPanel::new(cx));
        cx.simulate_resize(size(px(900.), px(500.)));
        panel.update(cx, |p, cx| p.show(Some(zip.clone()), false, cx));
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        assert!(panel.read_with(cx, |p, _| matches!(p.content, Content::Archive(_))), "an archive");
        let names = |cx: &mut gpui_kit::VisualTestContext| {
            panel.read_with(cx, |p, cx| p.archive_table.as_ref().expect("the table made").read(cx).delegate().paths())
        };
        let first = names(cx);
        assert!(first.windows(2).all(|w| w[0].to_lowercase() <= w[1].to_lowercase()), "{first:?}");
        let head = |cx: &mut gpui_kit::VisualTestContext, col: usize| {
            let selector: &'static str = Box::leak(format!("archive-head-{col}").into_boxed_str());
            cx.debug_bounds(selector).expect("title drawn")
        };
        let size_head = head(cx, 3);
        cx.simulate_click(size_head.center(), Modifiers::none());
        cx.run_until_parked();
        let by_size = names(cx);
        assert_eq!(by_size[0], "inhalt/gross.bin", "largest first");

        // The cells line up under their titles, whatever the names' lengths.
        for row in 0..by_size.len() {
            let cell = |cx: &mut gpui_kit::VisualTestContext, col: usize| {
                let selector: &'static str = Box::leak(format!("archive-cell-{row}-{col}").into_boxed_str());
                cx.debug_bounds(selector).expect("cell drawn")
            };
            assert_eq!(cell(cx, 2).origin.x, head(cx, 2).origin.x, "type, row {row}");
            // (The sorted title shares its cell with the arrow: the left edges.)
            assert_eq!(cell(cx, 3).origin.x, head(cx, 3).origin.x, "size, row {row}");
        }

        // A double-click on the border after "Name": as wide as the longest
        // name needs – narrower here, and so again.
        let fit = |cx: &mut gpui_kit::VisualTestContext| {
            let border = point(head(cx, 1).left() - px(8.), head(cx, 1).center().y);
            for click_count in 1..=2 {
                cx.simulate_event(MouseDownEvent { position: border, button: MouseButton::Left, modifiers: Modifiers::none(), click_count, first_mouse: false });
                cx.simulate_event(MouseUpEvent { position: border, button: MouseButton::Left, modifiers: Modifiers::none(), click_count });
            }
            cx.run_until_parked();
            cx.debug_bounds("archive-cell-0-0").unwrap().size.width
        };
        let before = cx.debug_bounds("archive-cell-0-0").unwrap().size.width;
        let fitted = fit(cx);
        assert!(fitted < before, "narrower for short names: {before:?} → {fitted:?}");
        assert_eq!(fit(cx), fitted, "fitted already");
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod ahead_tests {
    use super::{IMAGES_KEPT, PreviewPanel};
    use gpui_kit::TestAppContext;

    /// Shown an image, its neighbours in the list are read ahead (their
    /// decoding starts); no more than a few images stay decoded (drawn in
    /// a window never shown).
    #[gpui_kit::test]
    fn neighbours_are_read_ahead(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(format!("platzwart-ahead-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let picture = |n: usize| dir.join(format!("bild{n:02}.png"));
        let (panel, cx) = cx.add_window_view(|_, cx| PreviewPanel::new(cx));
        let decoded = |cx: &mut gpui_kit::VisualTestContext| panel.read_with(cx, |p, cx| p.images.read(cx).len());
        panel.update(cx, |p, cx| {
            p.show(Some(picture(0)), false, cx);
            // Not images: not read ahead.
            p.set_ahead(vec![picture(1), picture(2), dir.join("notiz.txt")], cx);
        });
        cx.run_until_parked();
        assert_eq!(decoded(cx), 3, "the image shown and the two images next to it");

        panel.update(cx, |p, cx| {
            p.show(Some(picture(10)), false, cx);
            p.set_ahead((11..30).map(picture).collect(), cx);
        });
        cx.run_until_parked();
        assert!(decoded(cx) <= IMAGES_KEPT, "at most {IMAGES_KEPT} kept, not {}", decoded(cx));
        assert!(panel.read_with(cx, |p, _| p.images_kept.contains(&picture(10))), "the one shown stays");
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod fullscreen_tests {
    use super::{PreviewEvent, PreviewPanel, zoom_offset};
    use gpui_kit::{Focusable as _, Modifiers, MouseButton, TestAppContext, px, size};
    use std::cell::RefCell;
    use std::rc::Rc;

    /// At 100 %: centred where the picture fits; else the pointer's place
    /// in the room shows the same place of the picture.
    #[test]
    fn the_part_shown_follows_the_pointer() {
        assert_eq!(zoom_offset(px(50.), px(0.), px(400.), px(200.)), px(100.), "fits: centred");
        assert_eq!(zoom_offset(px(0.), px(0.), px(400.), px(1000.)), px(0.), "left edge: the picture's left edge");
        assert_eq!(zoom_offset(px(400.), px(0.), px(400.), px(1000.)), px(-600.), "right edge: its right edge");
        assert_eq!(zoom_offset(px(300.), px(100.), px(400.), px(1000.)), px(-300.), "the middle: the middle");
    }

    /// When a photo was last written – what it tells is kept by it – is
    /// looked at on a thread: the info shows once it is known.
    #[gpui_kit::test]
    fn the_photo_date_is_looked_at_on_a_thread(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(format!("platzwart-photo-date-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let photo = dir.join("foto.jpg");
        std::fs::write(&photo, platzwart_core::photo::sample_jpeg("2022:08:01 07:15:00", "Testkamera")).unwrap();
        // Not drawn by itself: only what the test asks for runs.
        let cx = cx.add_empty_window();
        let panel = cx.update(|_, cx| gpui_kit::AppContext::new(cx, PreviewPanel::new));
        panel.update(cx, |p, cx| {
            p.show(Some(photo.clone()), false, cx);
            (p.fullscreen, p.show_exif) = (true, true);
        });
        assert!(panel.update(cx, |p, cx| p.render_exif(cx).is_none()), "not yet: looked at on a thread");
        assert_eq!(panel.read_with(cx, |p, _| p.shown_modified.clone()), None);
        cx.run_until_parked();
        assert_eq!(panel.read_with(cx, |p, _| p.shown_modified.clone()), Some((photo.clone(), super::modified_of(&photo))));
        assert!(panel.update(cx, |p, cx| p.render_exif(cx).is_some()), "then shown");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// [F] puts the preview over the whole window; in it the arrows ask for
    /// the next file, the held mouse button shows 100 %, [I] what the photo
    /// tells, [Esc] leaves and hands the keys back (drawn in a window never
    /// shown).
    #[gpui_kit::test]
    fn full_screen(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(format!("platzwart-fullscreen-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A photo: a picture (PNG) does not need to be real for what it tells,
        // a JPEG with EXIF only is enough.
        let photo = dir.join("foto.jpg");
        std::fs::write(&photo, platzwart_core::photo::sample_jpeg("2022:08:01 07:15:00", "Testkamera")).unwrap();

        let events: Rc<RefCell<Vec<String>>> = Rc::default();
        let (panel, cx) = cx.add_window_view(|_, cx| PreviewPanel::new(cx));
        let log = events.clone();
        cx.update(|_, cx| {
            cx.subscribe(&panel, move |_, event: &PreviewEvent, _| {
                let text = match event {
                    PreviewEvent::Step(d) => format!("step {d}"),
                    PreviewEvent::Left => "left".into(),
                PreviewEvent::Marked(_) => "marked".into(),
                PreviewEvent::Entered => "entered".into(),
                    // Clicks: where the files go (the app's matter).
                    PreviewEvent::Activated | PreviewEvent::Another => return,
                };
                log.borrow_mut().push(text);
            })
            .detach();
        });
        cx.simulate_resize(size(px(1000.), px(700.)));
        panel.update(cx, |p, cx| p.show(Some(photo.clone()), false, cx));
        cx.update(|window, cx| panel.read(cx).focus_handle(cx).focus(window, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("f");
        cx.run_until_parked();
        assert!(panel.read_with(cx, |p, _| p.is_fullscreen()));
        let picture = cx.debug_bounds("preview-picture").expect("the picture drawn");
        assert!(picture.size.width > px(900.) && picture.size.height > px(600.), "over the whole window: {picture:?}");
        // Edge to edge: no room left around it (that showed as a grey frame).
        let image = cx.debug_bounds("preview-image").expect("the image drawn");
        assert_eq!(image, picture, "no frame around the picture in full screen");

        cx.simulate_keystrokes("right down left");
        assert_eq!(*events.borrow(), ["entered", "step 1", "step 1", "step -1"]);

        cx.simulate_mouse_down(picture.center(), MouseButton::Left, Modifiers::none());
        assert!(panel.read_with(cx, |p, _| p.zoom.is_some()), "held: 100 %");
        cx.simulate_mouse_up(picture.center(), MouseButton::Left, Modifiers::none());
        assert!(panel.read_with(cx, |p, _| p.zoom.is_none()));

        cx.simulate_keystrokes("i");
        let mut camera = None;
        for _ in 0..300 {
            cx.executor().advance_clock(crate::photos::tests_poll());
            cx.run_until_parked();
            camera = crate::photos::known(&photo, super::modified_of(&photo)).flatten().and_then(|p| p.camera.clone());
            if camera.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(camera.as_deref(), Some("Testkamera"), "what the photo tells is read for the info");
        panel.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(cx.debug_bounds("preview-exif-info").is_some(), "shown at the top right");

        cx.simulate_keystrokes("escape");
        assert!(!panel.read_with(cx, |p, _| p.is_fullscreen()));
        assert_eq!(events.borrow().last().map(String::as_str), Some("left"));
        cx.run_until_parked();
        // In the panel the picture keeps a little room.
        let (picture, image) = (cx.debug_bounds("preview-picture").unwrap(), cx.debug_bounds("preview-image").unwrap());
        assert_eq!(image.origin.x - picture.origin.x, px(8.), "room in the panel");
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod mark_tests {
    use super::{PreviewEvent, PreviewPanel};
    use gpui_kit::{Focusable as _, TestAppContext};
    use std::cell::Cell;
    use std::rc::Rc;

    /// [2] in the preview puts the file shown on list 2 and shows it at
    /// the top left (drawn in a window never shown).
    #[gpui_kit::test]
    fn keys_mark_the_file_shown(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-mark-preview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let picture = dir.join("bild.png");
        std::fs::write(&picture, "x").unwrap();
        cx.update(gpui_kit::init);
        let (panel, cx) = cx.add_window_view(|_, cx| PreviewPanel::new(cx));
        let marked = Rc::new(Cell::new(false));
        let flag = marked.clone();
        cx.update(|_, cx| {
            cx.subscribe(&panel, move |_, event: &PreviewEvent, _| flag.set(flag.get() || matches!(event, PreviewEvent::Marked(None))))
                .detach();
        });
        panel.update(cx, |p, cx| p.show(Some(picture.clone()), false, cx));
        cx.update(|window, cx| panel.read(cx).focus_handle(cx).focus(window, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("preview-marks").is_none());
        // The key pressed without waiting for what it set off.
        cx.update(|window, cx| window.dispatch_keystroke(gpui_kit::Keystroke::parse("2").unwrap(), cx));
        assert!(!marked.get() && !dir.join("2.filelist").exists(), "written on a thread");
        cx.run_until_parked();
        assert!(marked.get());
        assert_eq!(crate::marks::lists_of(&picture), ["2"]);
        assert!(cx.debug_bounds("preview-marks").is_some(), "shown at the top left");
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod layer_tests {
    use super::{PreviewPanel, at_exif_edge};
    use gpui_kit::{
        AppContext as _, Bounds, Context, Entity, InteractiveElement as _, IntoElement, Modifiers, MouseButton, ParentElement as _, Render,
        Styled as _, TestAppContext, Window, div, point, px, size,
    };
    use std::cell::Cell;
    use std::rc::Rc;

    /// The app below the preview: a field that counts the clicks reaching it.
    struct Host {
        preview: Entity<PreviewPanel>,
        clicks: Rc<Cell<u32>>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            // As the app: in full screen nothing but the preview.
            if self.preview.read(cx).is_fullscreen() {
                return div().size_full().child(self.preview.clone()).into_any_element();
            }
            let clicks = self.clicks.clone();
            div()
                .size_full()
                .relative()
                .child(div().id("below").debug_selector(|| "below".into()).size_full().on_mouse_down(MouseButton::Left, move |_, _, _| clicks.set(clicks.get() + 1)))
                .child(div().absolute().top_0().left_0().w(px(300.)).h(px(200.)).child(self.preview.clone()))
                .into_any_element()
        }
    }

    #[test]
    fn the_right_edges_middle() {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(600.)));
        assert!(at_exif_edge(bounds, point(px(790.), px(300.))));
        assert!(!at_exif_edge(bounds, point(px(790.), px(50.))), "not at the corner");
        assert!(!at_exif_edge(bounds, point(px(400.), px(300.))), "not in the middle");
        assert!(!at_exif_edge(bounds, point(px(900.), px(300.))), "not outside");
    }

    /// In full screen no click reaches the app below; a double click on
    /// the preview goes to full screen and back; at the middle of the
    /// right edge what the photo tells shows (drawn in a window never shown).
    #[gpui_kit::test]
    fn the_layer_and_the_mouse(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(format!("platzwart-layer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let photo = dir.join("foto.jpg");
        std::fs::write(&photo, platzwart_core::photo::sample_jpeg("2021:01:02 03:04:05", "Randkamera")).unwrap();
        let clicks = Rc::new(Cell::new(0));
        let below = clicks.clone();
        let (host, cx) = cx.add_window_view(move |_, cx| {
            let preview = cx.new(PreviewPanel::new);
            cx.subscribe(&preview, |_, _, _: &super::PreviewEvent, cx| cx.notify()).detach();
            Host { preview, clicks: below }
        });
        cx.simulate_resize(size(px(1000.), px(700.)));
        let preview = host.read_with(cx, |h, _| h.preview.clone());
        preview.update(cx, |p, cx| p.show(Some(photo.clone()), false, cx));
        cx.run_until_parked();

        // Below the small preview the app gets its clicks.
        cx.simulate_mouse_down(point(px(800.), px(600.)), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(point(px(800.), px(600.)), MouseButton::Left, Modifiers::none());
        assert_eq!(clicks.get(), 1);

        // At the middle of the picture's right edge: what the photo tells.
        let picture = cx.debug_bounds("preview-picture").expect("the picture drawn");
        let edge = point(picture.right() - px(5.), picture.center().y);
        let mut shown = false;
        for _ in 0..300 {
            cx.simulate_mouse_move(edge, None, Modifiers::none());
            cx.executor().advance_clock(crate::photos::tests_poll());
            cx.run_until_parked();
            shown = cx.debug_bounds("preview-exif-info").is_some();
            if shown {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(shown, "shown at the right edge");
        cx.simulate_mouse_move(picture.center(), None, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("preview-exif-info").is_none(), "gone in the middle");

        // A double click: full screen; now nothing below gets a click.
        cx.simulate_click(picture.center(), Modifiers::none());
        let center = picture.center();
        cx.simulate_event(gpui_kit::MouseDownEvent { button: MouseButton::Left, position: center, modifiers: Modifiers::none(), click_count: 2, first_mouse: false });
        cx.simulate_mouse_up(center, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert!(preview.read_with(cx, |p, _| p.is_fullscreen()), "a double click: full screen");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let before = clicks.get();
        // Where the list and the search field were (not the buttons at the top right).
        for spot in [point(px(300.), px(20.)), point(px(500.), px(350.)), point(px(800.), px(600.))] {
            cx.simulate_mouse_down(spot, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(spot, MouseButton::Left, Modifiers::none());
            cx.executor().advance_clock(std::time::Duration::from_secs(1));
        }
        assert!(preview.read_with(cx, |p, _| p.is_fullscreen()), "single clicks keep full screen");
        cx.run_until_parked();
        assert_eq!(clicks.get(), before, "no click reaches the app below");
        let center = point(px(500.), px(350.));
        cx.simulate_event(gpui_kit::MouseDownEvent { button: MouseButton::Left, position: center, modifiers: Modifiers::none(), click_count: 2, first_mouse: false });
        cx.simulate_mouse_up(center, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert!(!preview.read_with(cx, |p, _| p.is_fullscreen()), "again: back");
        std::fs::remove_dir_all(&dir).ok();
    }
}


#[cfg(test)]
mod wheel_tests {
    use super::{PreviewEvent, PreviewPanel};
    use gpui_kit::{Focusable as _, ScrollDelta, ScrollEvent, TestAppContext, point, px, size};
    use std::cell::RefCell;
    use std::rc::Rc;

    /// In full screen a notch of the wheel goes to the next (down) or
    /// previous (up) file; a touchpad every 60 pixels (in a window never shown).
    #[gpui_kit::test]
    fn the_wheel_steps(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(format!("platzwart-wheel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let picture = dir.join("bild.png");
        std::fs::write(&picture, "x").unwrap();
        let steps: Rc<RefCell<Vec<isize>>> = Rc::default();
        let (panel, cx) = cx.add_window_view(|_, cx| PreviewPanel::new(cx));
        let log = steps.clone();
        cx.update(|_, cx| {
            cx.subscribe(&panel, move |_, event: &PreviewEvent, _| {
                if let PreviewEvent::Step(d) = event {
                    log.borrow_mut().push(*d);
                }
            })
            .detach();
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        panel.update(cx, |p, cx| p.show(Some(picture.clone()), false, cx));
        cx.update(|window, cx| panel.read(cx).focus_handle(cx).focus(window, cx));
        cx.run_until_parked();
        let at = point(px(400.), px(300.));
        let wheel = |cx: &mut gpui_kit::VisualTestContext, delta: ScrollDelta| {
            cx.simulate_event(ScrollEvent { position: at, delta, ..Default::default() });
            cx.run_until_parked();
        };
        wheel(cx, ScrollDelta::Lines(point(0., -1.)));
        assert!(steps.borrow().is_empty(), "not in full screen");
        cx.simulate_keystrokes("f");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        wheel(cx, ScrollDelta::Lines(point(0., -1.)));
        wheel(cx, ScrollDelta::Lines(point(0., 1.)));
        wheel(cx, ScrollDelta::Pixels(point(px(0.), px(-30.))));
        assert_eq!(*steps.borrow(), [1, -1], "a touchpad: not yet");
        wheel(cx, ScrollDelta::Pixels(point(px(0.), px(-40.))));
        assert_eq!(*steps.borrow(), [1, -1, 1]);
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod hex_tests {
    use super::{Content, PreviewPanel, SETTLE};
    use crate::hex_view::HexView;
    use gpui_kit::{Entity, Focusable as _, Modifiers, TestAppContext, VisualTestContext, point, px, size};

    fn hex_view(panel: &Entity<PreviewPanel>, cx: &mut VisualTestContext) -> Entity<HexView> {
        panel.read_with(cx, |p, _| match &p.content {
            Content::Hex { view: Some(view), .. } => view.clone(),
            _ => panic!("not shown in hex"),
        })
    }

    fn focus_view(view: &Entity<HexView>, cx: &mut VisualTestContext) {
        cx.update(|window, cx| view.read(cx).focus_handle(cx).focus(window, cx));
    }

    /// A file of no other kind shows its bytes, below a bar with the field
    /// for an offset; only the blocks shown are read – at the start, at the
    /// end. Keys select, Ctrl+C copies the bytes as hex, a click selects the
    /// byte under it, an offset typed is gone to – the keys typed are the
    /// field's, not the panel's (in a window never shown).
    #[gpui_kit::test]
    fn binary_files_in_hex(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-hex-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("daten.platzwart-bin");
        let bytes: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 256) as u8).collect();
        std::fs::write(&file, &bytes).unwrap();
        cx.update(gpui_kit::init);
        let (panel, cx) = cx.add_window_view(|_, cx| PreviewPanel::new(cx));
        cx.simulate_resize(size(px(700.), px(400.)));
        panel.update(cx, |p, cx| p.show(Some(file.clone()), false, cx));
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        assert!(panel.read_with(cx, |p, _| matches!(p.content, Content::Hex { len: 300_000, .. })));
        cx.run_until_parked();
        let view = hex_view(&panel, cx);
        assert!(cx.debug_bounds("preview-bar").is_some() && cx.debug_bounds("hex-goto").is_some());
        assert!(cx.debug_bounds("hex-rows").is_some() && cx.debug_bounds("hex-track").is_some());
        view.read_with(cx, |v, _| {
            assert_eq!(v.blocks_kept(), 1, "the first block only");
            assert!(v.status().contains("0x0 (0)") && v.status().contains("0x00 = 0"), "{}", v.status());
        });

        focus_view(&view, cx);
        cx.simulate_keystrokes("ctrl-end");
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert_eq!(v.selection(), 299_999..300_000);
            assert!(v.first_row() > 18_000, "scrolled to the end: row {}", v.first_row());
            assert!(v.blocks_kept() < 5, "never the whole file: {} blocks", v.blocks_kept());
            assert!(v.status().contains("0x493DF"), "{}", v.status());
        });

        cx.simulate_keystrokes("ctrl-home shift-right shift-right ctrl-c");
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |v, _| v.selection()), 0..3);
        assert_eq!(cx.read_from_clipboard().and_then(|item| item.text()).as_deref(), Some("00 07 0E"));

        // An offset typed: "f" is a letter there, not full screen.
        cx.update(|window, cx| {
            let field = view.read(cx).goto_field().read(cx).focus_handle(cx);
            window.focus(&field, cx);
        });
        cx.simulate_keystrokes("f f 0 0 enter");
        cx.run_until_parked();
        assert!(!panel.read_with(cx, |p, _| p.is_fullscreen()));
        view.read_with(cx, |v, _| {
            assert_eq!(v.selection(), 0xFF00..0xFF01);
            assert!((0xFF0 - 20..=0xFF0).contains(&v.first_row()), "shown: row {}", v.first_row());
        });

        // A click at the top left: the first byte of the first row shown.
        let rows = cx.debug_bounds("hex-rows").unwrap();
        cx.simulate_click(rows.origin + point(px(9.), px(9.)), Modifiers::none());
        cx.run_until_parked();
        view.read_with(cx, |v, _| assert_eq!(v.selection().start, v.first_row() * 16));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Rows are counted beyond what pixels reach: in a file of 10 GiB the
    /// end is shown, offsets with nine digits (the file here is small: what
    /// lies beyond its end shows as not read).
    #[gpui_kit::test]
    fn rows_beyond_four_gib(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-hex-big-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("gross.platzwart-bin");
        std::fs::write(&file, [0u8; 100]).unwrap();
        cx.update(gpui_kit::init);
        let (panel, cx) = cx.add_window_view(|_, cx| PreviewPanel::new(cx));
        cx.simulate_resize(size(px(700.), px(400.)));
        let len = 10u64 << 30;
        panel.update(cx, |p, cx| {
            p.shown = Some(file.clone());
            p.content = Content::Hex { path: file.clone(), len, view: None };
            cx.notify();
        });
        cx.run_until_parked();
        let view = hex_view(&panel, cx);
        focus_view(&view, cx);
        cx.simulate_keystrokes("ctrl-end");
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert_eq!(v.selection(), len - 1..len);
            assert!(v.first_row() > (1 << 29), "row {}", v.first_row());
            assert!(v.status().contains("0x27FFFFFFF"), "{}", v.status());
        });
        cx.simulate_keystrokes("pageup up");
        cx.run_until_parked();
        let page = view.read_with(cx, |v, _| v.selection().start);
        assert!(page < len - 16 * 5 && page > len - 16 * 100, "a page up: {page}");
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod line_tests {
    use super::{Content, PreviewPanel, SETTLE};
    use crate::line_view::LineView;
    use gpui_kit::{Entity, Focusable as _, TestAppContext, VisualTestContext, px, size};
    use platzwart_core::text::{Encoding, LineEnding};

    fn line_view(panel: &Entity<PreviewPanel>, cx: &mut VisualTestContext) -> Entity<LineView> {
        panel.read_with(cx, |p, _| match &p.content {
            Content::Lines { view: Some(view), .. } => view.clone(),
            _ => panic!("not in the line view"),
        })
    }

    /// Text beyond the size set is shown whole, in the line view: its lines
    /// counted on a thread, how they end told above; Ctrl+End goes to the
    /// last, Ctrl+A and Ctrl+C copy all (in a window never shown).
    #[gpui_kit::test]
    fn large_text_whole(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-preview-lines-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("protokoll.log");
        let text: String = (0..80_000).map(|n| format!("Zeile {n:06}\r\n")).collect();
        std::fs::write(&file, &text).unwrap();
        cx.update(gpui_kit::init);
        cx.update(|cx| crate::preview_limit::set_mb(1, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| PreviewPanel::new(cx));
        cx.simulate_resize(size(px(700.), px(400.)));
        panel.update(cx, |p, cx| p.show(Some(file.clone()), false, cx));
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        cx.run_until_parked();
        panel.read_with(cx, |p, _| {
            assert!(matches!(&p.content, Content::Lines { source, .. } if source.encoding == Encoding::Utf8 && !source.binary));
        });
        let view = line_view(&panel, cx);
        view.read_with(cx, |v, _| {
            assert_eq!(v.counted(), (80_000, true));
            assert_eq!(v.line_ending(), LineEnding::CrLf);
            assert_eq!(v.shown_rows().first().map(|r| (r.text.to_string(), r.line)), Some(("Zeile 000000".into(), Some(0))));
        });
        assert!(cx.debug_bounds("line-rows").is_some() && cx.debug_bounds("preview-line-ending").is_some());
        assert!(cx.debug_bounds("preview-encoding").is_some(), "another encoding can be chosen");

        cx.update(|window, cx| view.read(cx).focus_handle(cx).focus(window, cx));
        cx.simulate_keystrokes("ctrl-end");
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert_eq!(v.selection(), 79_999..80_000);
            assert!(v.first_row() > 79_000, "scrolled to the end: row {}", v.first_row());
            assert_eq!(v.shown_rows().last().map(|r| r.text.to_string()).as_deref(), Some("Zeile 079999"));
        });
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        cx.run_until_parked();
        let copied = cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default();
        assert_eq!(copied.lines().count(), 80_000);
        assert!(copied.starts_with("Zeile 000000\nZeile 000001\n"));
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod mode_tests {
    use super::{Content, PreviewPanel, SETTLE, ViewMode};
    use gpui_kit::{Entity, Modifiers, TestAppContext, VisualTestContext, size, px};
    use platzwart_core::text::{Encoding, LineEnding};

    fn settle(cx: &mut VisualTestContext) {
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
    }

    fn kind(panel: &Entity<PreviewPanel>, cx: &mut VisualTestContext) -> &'static str {
        panel.read_with(cx, |p, _| match &p.content {
            Content::Image(_) => "image",
            Content::Text { rendered: true, .. } => "rendered",
            Content::Text { info: Some(_), .. } => "text",
            Content::Text { info: None, .. } => "document",
            Content::Lines { source, .. } if source.binary => "characters",
            Content::Lines { .. } => "lines",
            Content::Hex { .. } => "hex",
            _ => "other",
        })
    }

    /// The buttons at the top right switch between the preview, the text
    /// and the bytes, for the next files too: a picture in hex, as text; a
    /// binary file's characters; back to the preview, the picture again.
    /// Without a file there are none (in a window never shown).
    #[gpui_kit::test]
    fn preview_text_or_bytes(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-preview-modes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (picture, binary, page) = (dir.join("bild.png"), dir.join("daten.platzwart-bin"), dir.join("a.md"));
        std::fs::write(&picture, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").unwrap();
        std::fs::write(&binary, b"\0\x01ABC\x02").unwrap();
        std::fs::write(&page, "# Titel\r\n\r\nText\r\n").unwrap();
        cx.update(gpui_kit::init);
        let (panel, cx) = cx.add_window_view(|_, cx| PreviewPanel::new(cx));
        cx.simulate_resize(size(px(700.), px(500.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("preview-mode-hex").is_none(), "no file, no buttons");

        panel.update(cx, |p, cx| p.show(Some(picture.clone()), false, cx));
        settle(cx);
        assert_eq!(kind(&panel, cx), "image");
        let hex = cx.debug_bounds("preview-mode-hex").expect("the buttons over the picture");
        cx.simulate_click(hex.center(), Modifiers::none());
        settle(cx);
        assert_eq!(kind(&panel, cx), "hex");
        assert_eq!(panel.read_with(cx, |p, _| p.mode), ViewMode::Hex);

        let text = cx.debug_bounds("preview-mode-text").expect("the buttons in the bar");
        cx.simulate_click(text.center(), Modifiers::none());
        settle(cx);
        assert_eq!(kind(&panel, cx), "characters", "a picture's characters");

        // The next file: still its text – a binary file's characters, control characters as dots.
        panel.update(cx, |p, cx| p.show(Some(binary.clone()), false, cx));
        settle(cx);
        settle(cx);
        let view = panel.read_with(cx, |p, _| match &p.content {
            Content::Lines { source, view: Some(view) } if source.binary => view.clone(),
            _ => panic!("not as characters"),
        });
        let rows: Vec<String> = view.read_with(cx, |v, _| v.shown_rows().iter().map(|r| r.text.to_string()).collect());
        assert_eq!(rows, ["··ABC·"]);
        // Markdown as its source, with its encoding and line endings.
        panel.update(cx, |p, cx| p.show(Some(page.clone()), false, cx));
        settle(cx);
        panel.read_with(cx, |p, _| match &p.content {
            Content::Text { rendered: false, info: Some(info), .. } => {
                assert_eq!((info.encoding, info.line_ending), (Encoding::Utf8, LineEnding::CrLf));
            }
            _ => panic!("not as source"),
        });
        assert!(cx.debug_bounds("preview-line-ending").is_some());

        let preview = cx.debug_bounds("preview-mode-preview").unwrap();
        cx.simulate_click(preview.center(), Modifiers::none());
        settle(cx);
        assert_eq!(kind(&panel, cx), "rendered");
        panel.update(cx, |p, cx| p.show(Some(picture.clone()), false, cx));
        settle(cx);
        assert_eq!(kind(&panel, cx), "image");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Text not in UTF-8 is read in the system's code page; another
    /// encoding chosen reads it anew – for this file only. Lines wrap when
    /// switched, for the next files too.
    #[gpui_kit::test]
    fn encoding_and_wrapping(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-preview-encoding-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (old, other) = (dir.join("alt.txt"), dir.join("neu.txt"));
        std::fs::write(&old, b"K\x94ln \x84\x81\n").unwrap();
        std::fs::write(&other, "Köln\n").unwrap();
        cx.update(gpui_kit::init);
        let (panel, cx) = cx.add_window_view(|_, cx| PreviewPanel::new(cx));
        cx.simulate_resize(size(px(700.), px(500.)));
        let shown = |panel: &Entity<PreviewPanel>, cx: &mut VisualTestContext| {
            panel.read_with(cx, |p, _| match &p.content {
                Content::Text { text, info: Some(info), .. } => (text.to_string(), info.encoding),
                _ => panic!("not as text"),
            })
        };

        panel.update(cx, |p, cx| p.show(Some(old.clone()), false, cx));
        settle(cx);
        assert_eq!(shown(&panel, cx).1, Encoding::fallback());
        panel.update(cx, |p, cx| p.set_encoding(Encoding::Dos850, cx));
        settle(cx);
        assert_eq!(shown(&panel, cx), ("Köln äü\n".to_string(), Encoding::Dos850));

        panel.update(cx, |p, cx| p.show(Some(other.clone()), false, cx));
        settle(cx);
        assert_eq!(shown(&panel, cx), ("Köln\n".to_string(), Encoding::Utf8), "the next file as found");

        assert!(!panel.read_with(cx, |p, _| p.wraps(None)));
        let wrap = cx.debug_bounds("preview-wrap").expect("the switch drawn");
        cx.simulate_click(wrap.center(), Modifiers::none());
        assert!(panel.read_with(cx, |p, _| p.wraps(None)));
        panel.update(cx, |p, cx| p.show(Some(old.clone()), false, cx));
        settle(cx);
        assert!(panel.read_with(cx, |p, _| p.wraps(None)), "kept for the next file");
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod edit_tests {
    use super::{Content, POLL, PreviewPanel, SETTLE};
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::component::input::EditorState;
    use gpui_kit::{AppContext as _, Bounds, Entity, TestAppContext, VisualTestContext, WindowBounds, WindowOptions, point, px, size};
    use platzwart_core::text::{LineEnding, with_line_ending};
    use std::path::{Path, PathBuf};

    fn settle(cx: &mut VisualTestContext) {
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("platzwart-edit-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A window (with what dialogs need) showing `file` in a preview.
    fn shown(file: &Path, cx: &mut TestAppContext) -> (Entity<PreviewPanel>, VisualTestContext) {
        cx.update(gpui_kit::init);
        let (window, panel) = cx.update(|cx| {
            let bounds = Bounds { origin: point(px(0.), px(0.)), size: size(px(700.), px(400.)) };
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, |_, cx| cx.new(PreviewPanel::new)).expect("test window")
        });
        let mut cx = VisualTestContext::from_window(window, cx);
        panel.update(&mut cx, |p, cx| p.show(Some(file.to_path_buf()), false, cx));
        settle(&mut cx);
        (panel, cx)
    }

    fn editor(panel: &Entity<PreviewPanel>, cx: &mut VisualTestContext) -> Entity<EditorState> {
        panel.read_with(cx, |p, _| match &p.content {
            Content::Text { editor: Some(editor), .. } => editor.clone(),
            _ => panic!("no editor"),
        })
    }

    fn text(panel: &Entity<PreviewPanel>, cx: &mut VisualTestContext) -> String {
        let editor = editor(panel, cx);
        editor.read_with(cx, |e, _| e.text().to_string())
    }

    /// Keys typed into the editor (given the keyboard first).
    fn typed(panel: &Entity<PreviewPanel>, keys: &str, cx: &mut VisualTestContext) {
        panel.update_in(cx, |p, window, cx| p.focus_editor(window, cx));
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
    }

    fn dialog_open(cx: &mut VisualTestContext) -> bool {
        cx.run_until_parked();
        cx.update(|window, cx| window.has_active_dialog(cx))
    }

    /// Text shown can be edited: the panel's keys are letters there, the
    /// preview pins itself and its tab says so. Ctrl+S writes it as it was
    /// written – the byte order mark, CRLF lines (the typed ones too).
    #[gpui_kit::test]
    fn edited_and_saved(cx: &mut TestAppContext) {
        let dir = folder("saved");
        let file = dir.join("notiz.txt");
        std::fs::write(&file, b"\xEF\xBB\xBFZeile 1\r\nZeile 2\r\n").unwrap();
        let (panel, mut window) = shown(&file, cx);
        let cx = &mut window;
        panel.read_with(cx, |p, _| assert!(p.editable() && !p.dirty && !p.pinned, "shown, not changed"));
        assert!(cx.debug_bounds("preview-save").is_some() && cx.debug_bounds("preview-read-only").is_none());

        // [F] is full screen elsewhere.
        typed(&panel, "f enter", cx);
        let typed_text = text(&panel, cx);
        assert!(typed_text.contains("Zeile 1\r\nZeile 2") && typed_text.contains('f') && typed_text.len() > 18, "{typed_text:?}");
        panel.read_with(cx, |p, _| {
            assert!(p.dirty && p.pinned && !p.is_fullscreen());
            assert_eq!(p.name(), "Preview •");
        });

        cx.simulate_keystrokes("ctrl-s");
        cx.run_until_parked();
        let saved = String::from_utf8(std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved, format!("\u{feff}{}", with_line_ending(&typed_text, LineEnding::CrLf)));
        assert!(!saved.replace("\r\n", "").contains('\n'), "every line CRLF: {saved:?}");
        panel.read_with(cx, |p, _| assert!(!p.dirty && p.name() == "Preview", "saved"));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Changed by someone else: not edited here, the text is read anew;
    /// edited here, the bar says so and saving asks – overwritten only then.
    #[gpui_kit::test]
    fn changed_by_someone_else(cx: &mut TestAppContext) {
        let dir = folder("changed");
        let file = dir.join("liste.txt");
        std::fs::write(&file, "eins\n").unwrap();
        let (panel, mut window) = shown(&file, cx);
        let cx = &mut window;
        std::fs::write(&file, "eins\nzwei\n").unwrap();
        cx.executor().advance_clock(POLL * 2);
        cx.run_until_parked();
        settle(cx);
        assert_eq!(text(&panel, cx), "eins\nzwei\n", "read anew");

        typed(&panel, "x", cx);
        let ours = text(&panel, cx);
        std::fs::write(&file, "von außen\n").unwrap();
        cx.executor().advance_clock(POLL * 2);
        cx.run_until_parked();
        assert_eq!(text(&panel, cx), ours, "the changes here kept");
        panel.read_with(cx, |p, _| assert_eq!(p.note.as_deref(), Some("Changed on disk since it was read.")));
        assert!(cx.debug_bounds("preview-note").is_some());

        cx.simulate_keystrokes("ctrl-s");
        assert!(dialog_open(cx), "asked first");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "von außen\n", "not overwritten unasked");
        // Cancel, "Read it anew", "Overwrite".
        cx.simulate_keystrokes("right right enter");
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), ours);
        panel.read_with(cx, |p, _| assert!(!p.dirty && p.note.is_none()));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Text that would not be written back as it was read – a stray byte –
    /// and a file that may not be written are only shown.
    #[gpui_kit::test]
    fn some_text_only_shown(cx: &mut TestAppContext) {
        let dir = folder("read-only");
        let (stray, fixed) = (dir.join("kaputt.txt"), dir.join("fest.txt"));
        std::fs::write(&stray, b"Gr\xC3\xBC\xC3\x9Fe \xFF und so weiter\n").unwrap();
        std::fs::write(&fixed, "fest\n").unwrap();
        let mut permissions = std::fs::metadata(&fixed).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&fixed, permissions.clone()).unwrap();
        let (panel, mut window) = shown(&stray, cx);
        let cx = &mut window;
        for file in [&stray, &fixed] {
            panel.update(cx, |p, cx| p.show(Some(file.clone()), false, cx));
            settle(cx);
            let before = text(&panel, cx);
            panel.read_with(cx, |p, _| assert!(!p.editable(), "{file:?}"));
            assert!(cx.debug_bounds("preview-read-only").is_some() && cx.debug_bounds("preview-save").is_none());
            typed(&panel, "x", cx);
            assert_eq!(text(&panel, cx), before);
            panel.read_with(cx, |p, _| assert!(!p.dirty));
        }
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        std::fs::set_permissions(&fixed, permissions).unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Text edited stays until saved or given up: another file is not
    /// shown; the pin off asks – Cancel keeps all, Discard reads the file
    /// anew and unpins.
    #[gpui_kit::test]
    fn unsaved_text_is_asked_for(cx: &mut TestAppContext) {
        let dir = folder("unsaved");
        let (file, other) = (dir.join("a.txt"), dir.join("b.txt"));
        std::fs::write(&file, "alt\n").unwrap();
        std::fs::write(&other, "anders\n").unwrap();
        let (panel, mut window) = shown(&file, cx);
        let cx = &mut window;
        typed(&panel, "n e u", cx);
        panel.update(cx, |p, cx| p.show(Some(other.clone()), false, cx));
        settle(cx);
        assert_eq!(panel.read_with(cx, |p, _| p.shown().map(Path::to_path_buf)), Some(file.clone()), "kept");

        panel.update_in(cx, |p, window, cx| p.click_pin(window, cx));
        assert!(dialog_open(cx));
        cx.simulate_keystrokes("escape");
        assert!(!dialog_open(cx));
        panel.read_with(cx, |p, _| assert!(p.dirty && p.pinned, "cancelled: all kept"));

        panel.update_in(cx, |p, window, cx| p.click_pin(window, cx));
        assert!(dialog_open(cx));
        // Cancel, Discard, Save (the main one).
        cx.simulate_keystrokes("left enter");
        cx.run_until_parked();
        settle(cx);
        panel.read_with(cx, |p, _| assert!(!p.dirty && !p.pinned, "given up, unpinned"));
        assert_eq!(text(&panel, cx), "alt\n", "read anew");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "alt\n");
        std::fs::remove_dir_all(&dir).ok();
    }
}
