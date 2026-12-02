//! "Preview": the file selected, as large as the panel. Text and source code
//! in a read-only editor with line numbers and syntax highlighting (about two
//! hundred languages, by the file's ending), images fitted into the panel.
//! Everything else gets its name and an "Open" button.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::format;

dock_panel!(PreviewPanel, "preview", tr!("Preview"));

/// Text is shown up to this size; the rest is left out.
const MAX_TEXT: u64 = 4 * 1024 * 1024;
/// Waits this long after the selection changed, so that arrowing through a
/// list stays quick.
const SETTLE: Duration = Duration::from_millis(120);
/// Endings shown as images.
const IMAGES: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "webp", "svg", "ico", "tif", "tiff", "tga", "qoi"];
/// Endings never shown as text, even if they look like it at first.
const NOT_TEXT: &[&str] = &[
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "zip", "7z", "rar", "gz", "exe", "dll",
];

enum Content {
    /// Nothing selected, or a folder.
    Hint(&'static str),
    Loading,
    Image(PathBuf),
    Text {
        text: SharedString,
        language: SharedString,
        /// Left out beyond [`MAX_TEXT`].
        truncated: bool,
        /// Made on the first render (it needs the window).
        editor: Option<Entity<EditorState>>,
    },
    /// No preview for this kind of file.
    Other(PathBuf),
}

pub struct PreviewPanel {
    focus: FocusHandle,
    /// The file shown (or being loaded).
    shown: Option<PathBuf>,
    content: Content,
    _task: Option<Task<()>>,
}

impl PreviewPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self { focus: cx.focus_handle(), shown: None, content: Content::Hint(tr!("Select a file to see it here.")), _task: None }
    }

    /// Shows the file at `path` (`None`: nothing selected; a folder: a hint).
    pub fn show(&mut self, path: Option<PathBuf>, is_dir: bool, cx: &mut Context<Self>) {
        if path == self.shown && !matches!(self.content, Content::Hint(_)) {
            return;
        }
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
        self._task = Some(cx.spawn(async move |this, cx| {
            // Arrowing through a list: only the file kept selected is read
            // (a newer selection drops this task).
            cx.background_executor().timer(SETTLE).await;
            let text = cx.background_executor().spawn({
                let path = path.clone();
                async move { read_text(&path) }
            });
            let text = text.await;
            this.update(cx, |this, cx| {
                if this.shown.as_deref() != Some(path.as_path()) {
                    return;
                }
                this.content = match text {
                    Some((text, truncated)) if !NOT_TEXT.contains(&ending.as_str()) => Content::Text {
                        text: text.into(),
                        language: language_of(&path).into(),
                        truncated,
                        editor: None,
                    },
                    _ => Content::Other(path),
                };
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

fn ending(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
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

/// The start of a text file (up to [`MAX_TEXT`]) and whether there is more;
/// `None` for binary files (a NUL byte early on) or unreadable ones.
fn read_text(path: &Path) -> Option<(String, bool)> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut bytes = Vec::with_capacity(len.min(MAX_TEXT) as usize);
    file.take(MAX_TEXT).read_to_end(&mut bytes).ok()?;
    let text = decode(&bytes)?;
    Some((text, len > MAX_TEXT))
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

impl Focusable for PreviewPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PreviewPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            Content::Text { text, language, truncated, editor } => {
                let editor = editor
                    .get_or_insert_with(|| {
                        let (text, language) = (text.clone(), language.clone());
                        cx.new(|cx| EditorState::new(window, cx).language(language).line_number(true).soft_wrap(false).default_value(text))
                    })
                    .clone();
                v_flex()
                    .size_full()
                    .child(Editor::new(&editor).readonly(true).bordered(false).h_full())
                    .when(*truncated, |this| {
                        this.child(div().px_2().py_1().text_xs().text_color(muted).child(tr!(
                            "Only the first {size} are shown.",
                            size = format::bytes(MAX_TEXT)
                        )))
                    })
                    .into_any_element()
            }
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
    use super::{Content, PreviewPanel, SETTLE, decode, language_of};
    use gpui_kit::{AppContext as _, TestAppContext};
    use std::path::Path;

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
    /// a binary file as "no preview".
    #[gpui_kit::test]
    fn shows_files_by_kind(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (code, binary) = (dir.join("main.rs"), dir.join("data.bin"));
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
}
