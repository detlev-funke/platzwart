//! "Preview": the file selected, as large as the panel. Text and source code
//! in a read-only editor with line numbers and syntax highlighting (about two
//! hundred languages, by the file's ending), images fitted into the panel,
//! Markdown formatted (or, at a click, as its source).
//! Documents (PDF, Office, Outlook messages, web pages, …) the way Explorer's
//! preview pane shows them: through the preview handler installed for the
//! type, in a native window placed over the panel (Windows). Office and
//! OpenDocument files without one (no Office installed) show their text,
//! formatted: Word and Writer documents, slides, sheets.
//! Everything else gets its name and an "Open" button.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::ops::Range;

use platzwart_archive::{Block, Contents, Document};
use platzwart_core::format;
use platzwart_shell::{PreviewPane, PreviewStatus};

use crate::explorer_menu;

dock_panel!(PreviewPanel, "preview", tr!("Preview"), {
    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        // Another tab in front: the native window must not stay on top.
        self.active = active;
        cx.notify();
    }

    fn on_removed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.active = false;
        if let Some(pane) = &self.pane {
            pane.clear();
        }
        cx.notify();
    }
});

/// Text is shown up to this size; the rest is left out.
const MAX_TEXT: u64 = 4 * 1024 * 1024;
/// Formatted text (Markdown, documents) up to this size: laying it out
/// takes longer than plain text.
const MAX_FORMATTED: u64 = 256 * 1024;
/// Waits this long after the selection changed, so that arrowing through a
/// list stays quick.
const SETTLE: Duration = Duration::from_millis(120);
/// How often the native window checks its place and whether something covers it.
const WATCH: Duration = Duration::from_millis(40);
/// Endings shown as images.
const IMAGES: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "webp", "ico", "tif", "tiff", "tga", "qoi"];
/// Endings never shown as text, even if they look like it at first.
const NOT_TEXT: &[&str] = &[
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "zip", "7z", "rar", "gz", "exe", "dll", "msg",
];
/// Text formats better shown rendered, where a previewer is installed.
const RENDERED: &[&str] = &["html", "htm", "mht", "mhtml", "xps", "svg"];
/// Endings of Markdown files, shown formatted.
const MARKDOWN: &[&str] = &["md", "markdown", "mdown", "mkd", "mkdn"];

enum Content {
    /// Nothing selected, or a folder.
    Hint(&'static str),
    Loading,
    Image(PathBuf),
    Text {
        text: SharedString,
        language: SharedString,
        /// Left out beyond [`MAX_TEXT`] (formatted: [`MAX_FORMATTED`]).
        truncated: bool,
        /// Markdown: `Some(true)` shown formatted, `Some(false)` as source.
        formatted: Option<bool>,
        /// Made when first shown (they need the window).
        editor: Option<Entity<EditorState>>,
        view: Option<Entity<TextViewState>>,
    },
    /// Drawn by the installed preview handler in a native window.
    Native(PathBuf),
    /// What an archive holds.
    Archive(Contents),
    /// No preview for this kind of file.
    Other(PathBuf),
}

/// Archives list at most this many entries.
const MAX_ENTRIES: usize = 20_000;

pub struct PreviewPanel {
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
    /// Markdown is shown as source (the user switched to it).
    markdown_source: bool,
    archive_scroll: UniformListScrollHandle,
    _task: Option<Task<()>>,
    _watch: Option<Task<()>>,
}

impl PreviewPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            shown: None,
            content: Content::Hint(tr!("Select a file to see it here.")),
            active: true,
            covered: false,
            pane: None,
            start_native: false,
            area: Rc::new(Cell::new(None)),
            placed: None,
            markdown_source: false,
            archive_scroll: UniformListScrollHandle::new(),
            _task: None,
            _watch: None,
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
        self.leave_native();
        let Some(path) = path.filter(|_| !is_dir) else {
            self.shown = None;
            self._task = None;
            self.content =
                Content::Hint(if is_dir { tr!("Folders have no preview – select a file.") } else { tr!("Select a file to see it here.") });
            return cx.notify();
        };
        self.shown = Some(path.clone());
        let ending = ending(&path);
        if IMAGES.contains(&ending.as_str()) {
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

    /// Reads the file in the background, after a moment: arrowing through a
    /// list, only the file kept selected is read (a newer selection drops
    /// this task). With `native` its previewer may show it.
    fn load(&mut self, path: PathBuf, native: bool, cx: &mut Context<Self>) {
        self._task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let read = cx.background_executor().spawn({
                let path = path.clone();
                async move { find(&path, native) }
            });
            let found = read.await;
            this.update(cx, |this, cx| {
                if this.shown.as_deref() != Some(path.as_path()) {
                    return;
                }
                this.content = match found {
                    Found::Text { text, truncated, markdown } => Content::Text {
                        text: text.into(),
                        language: if markdown { "markdown".into() } else { language_of(&path).into() },
                        truncated,
                        formatted: markdown.then_some(!this.markdown_source),
                        editor: None,
                        view: None,
                    },
                    Found::Native => {
                        this.start_native = true;
                        Content::Native(path)
                    }
                    Found::Archive(contents) => Content::Archive(contents),
                    Found::Nothing => Content::Other(path),
                };
                cx.notify();
            })
            .ok();
        }));
    }

    /// Markdown: switches between formatted and source (kept for the next files).
    fn toggle_markdown(&mut self, cx: &mut Context<Self>) {
        if let Content::Text { formatted: Some(formatted), .. } = &mut self.content {
            *formatted = !*formatted;
            self.markdown_source = !*formatted;
            cx.notify();
        }
    }

    /// The native pane stops showing (another file or none).
    fn leave_native(&mut self) {
        if let Some(pane) = &self.pane {
            pane.clear();
        }
        self.start_native = false;
        self.placed = None;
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
        if pane.status() == PreviewStatus::Failed {
            // Read without previewer: an office document still shows its text.
            let path = path.clone();
            pane.clear();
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

fn ending(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// What reading a file found.
enum Found {
    /// `markdown`: shown formatted (a Markdown file, an office document's text).
    Text { text: String, truncated: bool, markdown: bool },
    /// Its previewer shows it.
    Native,
    /// An archive's entries.
    Archive(Contents),
    Nothing,
}

/// Reads the file (blocking): as text, else through its previewer (if
/// `native` and one is installed), else an office document's text.
fn find(path: &Path, native: bool) -> Found {
    let ending = ending(path);
    let previewer = native && PreviewPane::has_handler(path);
    let as_text = !NOT_TEXT.contains(&ending.as_str()) && !(previewer && RENDERED.contains(&ending.as_str()));
    let markdown = MARKDOWN.contains(&ending.as_str());
    if as_text && let Some((text, truncated)) = read_text(path, if markdown { MAX_FORMATTED } else { MAX_TEXT }) {
        return Found::Text { text, truncated, markdown };
    }
    if previewer {
        return Found::Native;
    }
    if platzwart_archive::is_document(path)
        && let Ok(document) = platzwart_archive::read_document(path, MAX_FORMATTED as usize)
        && !document.blocks.is_empty()
    {
        return Found::Text { text: document_markdown(&document), truncated: document.truncated, markdown: true };
    }
    if platzwart_archive::ExtractKind::of(path).is_some()
        && let Ok(contents) = platzwart_archive::list(path, MAX_ENTRIES)
    {
        return Found::Archive(contents);
    }
    Found::Nothing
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

/// An image of a Markdown file: a path relative to the file's folder (or
/// absolute), else a web address.
fn image_source(uri: &SharedUri, folder: Option<&Path>) -> ImageSource {
    let url: &str = uri.as_ref();
    let path = url.strip_prefix("file:///").or_else(|| url.strip_prefix("file://")).unwrap_or(url);
    if path.contains("://") || path.starts_with("data:") {
        return ImageSource::from(uri.clone());
    }
    let path = percent_decoded(path.split(['#', '?']).next().unwrap_or_default());
    let path = Path::new(&path);
    ImageSource::from(match folder {
        Some(folder) if path.is_relative() => folder.join(path),
        _ => path.to_path_buf(),
    })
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

/// The start of a text file (up to `limit`) and whether there is more;
/// `None` for binary files (a NUL byte early on) or unreadable ones.
fn read_text(path: &Path, limit: u64) -> Option<(String, bool)> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut bytes = Vec::with_capacity(len.min(limit) as usize);
    file.take(limit).read_to_end(&mut bytes).ok()?;
    let text = decode(&bytes)?;
    Some((text, len > limit))
}

/// UTF-8 (with or without BOM) or UTF-16 with BOM; `None` for binary data.
fn decode(bytes: &[u8]) -> Option<String> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).collect();
        return Some(String::from_utf16_lossy(&units));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|&c| u16::from_be_bytes(c)).collect();
        return Some(String::from_utf16_lossy(&units));
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(bytes).into_owned())
}

/// An archive's entries: a line with what it holds, then path and size of
/// each (folders muted).
fn render_archive(contents: &Contents, scroll: &UniformListScrollHandle, theme: &gpui_kit::component::Theme) -> AnyElement {
    let files = contents.entries.iter().filter(|e| !e.is_dir).count();
    let bytes: u64 = contents.entries.iter().map(|e| e.size).sum();
    let summary = trn!(files, "{n} file, {size} unpacked", "{n} files, {size} unpacked", size = format::bytes(bytes));
    let summary = if contents.truncated { format!("{summary} · {}", tr!("only the first {n} entries", n = format::count(MAX_ENTRIES as u64))) } else { summary };
    let rows: Rc<Vec<(SharedString, String, bool)>> = Rc::new(
        contents
            .entries
            .iter()
            .map(|e| (SharedString::from(e.path.trim_end_matches('/').to_string()), if e.is_dir { String::new() } else { format::bytes(e.size) }, e.is_dir))
            .collect(),
    );
    let (muted, fg, border) = (theme.muted_foreground, theme.foreground, theme.border);
    let count = rows.len();
    v_flex()
        .size_full()
        .child(div().px_2().py_1().text_xs().text_color(muted).border_b_1().border_color(border).child(summary))
        .child(
            uniform_list("archive-entries", count, move |range: Range<usize>, _, _| {
                range
                    .filter_map(|ix| rows.get(ix).cloned())
                    .map(|(path, size, is_dir)| {
                        h_flex()
                            .px_2()
                            .h(px(22.))
                            .gap_2()
                            .text_xs()
                            .child(Icon::new(if is_dir { IconName::Folder } else { IconName::File }).xsmall().text_color(muted))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_color(if is_dir { muted } else { fg })
                                    .child(path),
                            )
                            .child(div().flex_shrink_0().text_color(muted).child(size))
                            .into_any_element()
                    })
                    .collect()
            })
            .track_scroll(scroll)
            .flex_1(),
        )
        .into_any_element()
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
        let body: AnyElement = match &mut self.content {
            Content::Hint(text) => centered(div().child(*text).into_any_element()).into_any_element(),
            Content::Loading => centered(div().child(tr!("Loading …")).into_any_element()).into_any_element(),
            Content::Image(path) => div()
                .size_full()
                .p_2()
                .child(img(path.clone()).size_full().object_fit(ObjectFit::Contain))
                .into_any_element(),
            Content::Text { text, language, truncated, formatted, editor, view } => {
                let shown: AnyElement = if *formatted == Some(true) {
                    let view = view
                        .get_or_insert_with(|| {
                            let text = text.clone();
                            cx.new(|cx| TextViewState::markdown(&text, cx))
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
                    let markdown = formatted.is_some();
                    let editor = editor
                        .get_or_insert_with(|| {
                            let (text, language) = (text.clone(), language.clone());
                            cx.new(|cx| {
                                EditorState::new(window, cx)
                                    .language(language)
                                    .line_number(!markdown)
                                    .soft_wrap(markdown)
                                    .default_value(text)
                            })
                        })
                        .clone();
                    Editor::new(&editor).readonly(true).bordered(false).flex_1().min_h_0().into_any_element()
                };
                v_flex()
                    .size_full()
                    .child(shown)
                    .when(*truncated || formatted.is_some(), |this| {
                        this.child(
                            h_flex()
                                .px_2()
                                .py_1()
                                .gap_2()
                                .text_xs()
                                .text_color(muted)
                                .when(*truncated, |this| {
                                    let limit = if formatted.is_some() { MAX_FORMATTED } else { MAX_TEXT };
                                    this.child(tr!("Only the first {size} are shown.", size = format::bytes(limit)))
                                })
                                .child(div().flex_1())
                                .when_some(*formatted, |this, formatted| {
                                    this.child(
                                        Button::new("preview-markdown")
                                            .xsmall()
                                            .ghost()
                                            .label(if formatted { tr!("Show source") } else { tr!("Show formatted") })
                                            .on_click(cx.listener(|this, _, _, cx| this.toggle_markdown(cx))),
                                    )
                                }),
                        )
                    })
                    .into_any_element()
            }
            Content::Native(_) => {
                // The native window lies over this area; it is measured here.
                let area = self.area.clone();
                div()
                    .size_full()
                    .relative()
                    .child(centered(div().child(tr!("Loading …")).into_any_element()))
                    // At the top left: without, it would sit below the text.
                    .child(canvas(move |bounds, _, _| area.set(Some(bounds)), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                    .into_any_element()
            }
            Content::Archive(contents) => render_archive(contents, &self.archive_scroll, &theme),
            Content::Other(path) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let open = path.clone();
                centered(
                    v_flex()
                        .items_center()
                        .gap_2()
                        .child(Icon::new(IconName::File).large())
                        .child(div().text_color(theme.foreground).child(name))
                        .child(tr!("No preview for this kind of file."))
                        .child(
                            Button::new("preview-open")
                                .small()
                                .primary()
                                .label(tr!("Open"))
                                .on_click(move |_, _, cx| cx.open_with_system(&open)),
                        )
                        .into_any_element(),
                )
                .into_any_element()
            }
        };
        div().id("preview-panel").track_focus(&self.focus).size_full().child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::{Content, Found, PreviewPanel, SETTLE, decode, document_markdown, find, language_of, percent_decoded};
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
        assert!(matches!(find(&docx, false), Found::Text { text, markdown: true, truncated: false } if text == "Hallo Welt\n"));

        let readme = dir.join("README.md");
        std::fs::write(&readme, "# Titel\n").unwrap();
        assert!(matches!(find(&readme, false), Found::Text { markdown: true, .. }));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn text_and_languages() {
        assert_eq!(decode(b"\xEF\xBB\xBFHallo").as_deref(), Some("Hallo"));
        assert_eq!(decode(&[0xFF, 0xFE, b'H', 0, b'i', 0]).as_deref(), Some("Hi"));
        assert_eq!(decode(b"PNG\0\0binary"), None);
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
        panel.read_with(cx, |p, _| assert!(matches!(&p.content, Content::Other(path) if *path == binary)));

        panel.update(cx, |p, cx| p.show(Some(dir.clone()), true, cx));
        panel.read_with(cx, |p, _| assert!(matches!(p.content, Content::Hint(_))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Markdown comes formatted; switched to its source, the next Markdown
    /// file comes as source too.
    #[gpui_kit::test]
    fn markdown_formatted_or_source(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-preview-md-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (first, second) = (dir.join("a.md"), dir.join("b.markdown"));
        std::fs::write(&first, "# A\n").unwrap();
        std::fs::write(&second, "# B\n").unwrap();
        let panel = cx.new(PreviewPanel::new);
        let formatted = |panel: &PreviewPanel| match &panel.content {
            Content::Text { formatted, language, .. } => {
                assert_eq!(language.as_ref(), "markdown");
                *formatted
            }
            _ => panic!("not shown as text"),
        };

        panel.update(cx, |p, cx| p.show(Some(first.clone()), false, cx));
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        assert_eq!(panel.read_with(cx, |p, _| formatted(p)), Some(true));
        panel.update(cx, |p, cx| p.toggle_markdown(cx));
        assert_eq!(panel.read_with(cx, |p, _| formatted(p)), Some(false));

        panel.update(cx, |p, cx| p.show(Some(second.clone()), false, cx));
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        assert_eq!(panel.read_with(cx, |p, _| formatted(p)), Some(false));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The native previewer is placed over the whole panel, from its top –
    /// not below the "Loading" text (drawn in a window that is never shown;
    /// no previewer is started).
    #[gpui_kit::test]
    fn native_area_covers_the_panel(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (panel, cx) = cx.add_window_view(|_, cx| PreviewPanel::new(cx));
        cx.simulate_resize(gpui_kit::size(gpui_kit::px(400.), gpui_kit::px(600.)));
        panel.update(cx, |p, cx| {
            p.content = Content::Native(std::path::PathBuf::from("bericht.pdf"));
            cx.notify();
        });
        cx.run_until_parked();
        let area = panel.read_with(cx, |p, _| p.area.get()).expect("measured");
        assert_eq!(area.origin.y, gpui_kit::px(0.));
        assert_eq!(area.size.height, gpui_kit::px(600.));
    }

    /// An archive shows what it holds.
    #[test]
    fn archives_list_their_entries() {
        let dir = std::env::temp_dir().join(format!("platzwart-preview-zip-{}", std::process::id()));
        let source = dir.join("inhalt");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("liesmich.txt"), "Hallo").unwrap();
        let zip = dir.join("paket.zip");
        let spec = platzwart_archive::ArchiveSpec {
            output: zip.clone(),
            format: platzwart_archive::Format::Zip,
            level: 6,
            base: dir.clone(),
            entries: vec![source.clone()],
        };
        platzwart_archive::create(&spec, None, &platzwart_archive::Progress::new()).unwrap();
        match find(&zip, false) {
            Found::Archive(contents) => assert!(contents.entries.iter().any(|e| e.path == "inhalt/liesmich.txt" && e.size == 5)),
            _ => panic!("not listed"),
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
