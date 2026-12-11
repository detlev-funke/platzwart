//! The clipboard at a glance. A small field in the command bar tells what
//! is on it: files and folders (how many files, how large – and whether a
//! paste takes only what was shown, see `clip_plan`), or other content (its
//! MIME type and size). A click unfolds a card below the bar, like the
//! search's: every form the clipboard holds its content in, as a table
//! (format, MIME type, size), and the one picked, rendered or as source.
//!
//! The clipboard is watched by its sequence number, which costs next to
//! nothing; only when that changes is it read, off the UI thread. Tests
//! never read the real one: they hand in the forms and a reader of their own.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::{ActiveTheme as _, Icon, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::format;
use platzwart_shell::{ClipboardFiles, ClipboardFormat, VirtualFile};

use crate::clip_plan::Clip;
use crate::model::{SharedTree, TreeHandle};
use crate::value_filter::{self, Chosen, Popup};

/// Bytes shown as hex at most.
const MAX_HEX: usize = 64 * 1024;
/// How often the clipboard's sequence number is asked.
const WATCH: Duration = Duration::from_millis(400);

/// Reads the first bytes of a form (the real clipboard, or a test's).
pub type Reader = fn(u32, usize) -> io::Result<Vec<u8>>;

/// One form of the content, with the MIME type it goes by.
#[derive(Clone, Debug, PartialEq)]
pub struct Form {
    pub id: u32,
    pub name: String,
    pub mime: Option<String>,
    pub size: Option<usize>,
}

impl Form {
    pub fn new(format: ClipboardFormat) -> Self {
        Self { mime: mime_of(&format.name), id: format.id, name: format.name, size: format.size }
    }

    /// The MIME type, or else the format's name.
    fn kind(&self) -> &str {
        self.mime.as_deref().unwrap_or(&self.name)
    }

    /// What column `col`'s value filter compares: the format, the MIME type
    /// ("–" without one), the size in ranges.
    fn value(&self, col: usize) -> String {
        match col {
            0 => self.name.clone(),
            1 => value_filter::or_dash(self.mime.clone().unwrap_or_default()),
            _ => self.size.map_or_else(|| value_filter::or_dash(""), |size| value_filter::size_bucket(size as u64)),
        }
    }
}

/// The table's columns: format, MIME type, size.
const COLUMNS: [usize; 3] = [0, 1, 2];

fn column_title(col: usize) -> &'static str {
    match col {
        0 => tr!("Format"),
        1 => tr!("MIME type"),
        _ => tr!("Size"),
    }
}

/// Whether `form` has one of the values chosen for each column filtered.
fn passes(form: &Form, filters: &HashMap<usize, HashSet<String>>) -> bool {
    filters.iter().all(|(&col, chosen)| chosen.contains(&form.value(col)))
}

/// The MIME type a clipboard format's content has, where it is known.
pub fn mime_of(name: &str) -> Option<String> {
    let mime = match name {
        "CF_UNICODETEXT" | "CF_TEXT" | "CF_OEMTEXT" | "CF_DSPTEXT" | "FileNameW" | "FileName" => "text/plain",
        "HTML Format" => "text/html",
        "Rich Text Format" | "Rich Text Format Without Objects" | "RTF As Text" => "text/rtf",
        "CSV" | "Csv" => "text/csv",
        "PNG" => "image/png",
        "JFIF" | "JPEG" | "JPG" => "image/jpeg",
        "GIF" => "image/gif",
        "CF_DIB" | "CF_DIBV5" | "CF_BITMAP" | "CF_DSPBITMAP" => "image/bmp",
        "CF_TIFF" | "TIFF" => "image/tiff",
        "CF_ENHMETAFILE" | "CF_DSPENHMETAFILE" => "image/emf",
        "CF_METAFILEPICT" | "CF_DSPMETAFILEPICT" => "image/wmf",
        "CF_WAVE" => "audio/wav",
        "CF_HDROP" | "UniformResourceLocatorW" | "UniformResourceLocator" => "text/uri-list",
        "XML Spreadsheet" => "application/xml",
        // macOS names its pasteboard types by UTI.
        "public.utf8-plain-text" | "public.utf16-plain-text" | "public.utf16-external-plain-text" | "NSStringPboardType" => "text/plain",
        "public.html" | "Apple HTML pasteboard type" => "text/html",
        "public.rtf" | "NeXT Rich Text Format v1.0 pasteboard type" => "text/rtf",
        "public.png" => "image/png",
        "public.jpeg" => "image/jpeg",
        "com.compuserve.gif" => "image/gif",
        "public.tiff" | "NeXT TIFF v4.0 pasteboard type" => "image/tiff",
        "public.svg-image" => "image/svg+xml",
        "public.file-url" | "public.url" | "NSFilenamesPboardType" => "text/uri-list",
        // Some programs name their formats by MIME type already.
        _ if name.contains('/') && !name.contains(char::is_whitespace) => return Some(name.to_lowercase()),
        _ => return None,
    };
    Some(mime.to_string())
}

/// The forms that list files: on a drive, or handed over when pasted.
fn is_file_list(name: &str) -> bool {
    matches!(name, "CF_HDROP" | "FileGroupDescriptorW" | "public.file-url")
}

/// The form that tells best what the content is: a picture before HTML,
/// HTML before plain text.
fn main_form(forms: &[Form]) -> Option<&Form> {
    const ORDER: [&str; 10] =
        ["image/png", "image/jpeg", "image/gif", "image/svg+xml", "image/bmp", "image/tiff", "text/html", "text/rtf", "text/csv", "text/plain"];
    ORDER.iter().find_map(|mime| forms.iter().find(|f| f.mime.as_deref() == Some(*mime))).or(forms.first())
}

/// The files and folders on the clipboard, counted with the index.
#[derive(Clone, Debug, PartialEq)]
pub struct Files {
    pub cut: bool,
    pub entries: Vec<FileEntry>,
    /// Files in all of them, and their bytes.
    pub files: u64,
    pub bytes: u64,
    /// Folders the index does not know (not counted).
    pub unknown: usize,
    /// Not on a drive yet: another program or computer hands them over when
    /// they are pasted (see [`count_virtual`]).
    pub virtual_files: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileEntry {
    pub path: PathBuf,
    pub is_dir: bool,
    /// Files and bytes in it; `None` if not known.
    pub count: Option<(u64, u64)>,
}

/// Counts what `clipboard` holds, by the index where it knows the entries,
/// else on disk (the view does the two apart, see
/// [`ClipboardView::count_on_disk_soon`]).
#[cfg(test)]
pub fn count(clipboard: &ClipboardFiles, tree: Option<&TreeHandle>) -> Files {
    count_on_disk(count_known(clipboard, tree))
}

/// Counts what `clipboard` holds by the index where it knows the entries
/// – those in one folder in one go (copied from a folder of many thousand,
/// it is gone through once) –; the others are left to [`count_on_disk`].
pub fn count_known(clipboard: &ClipboardFiles, tree: Option<&TreeHandle>) -> Files {
    let known: Vec<Option<(bool, u64, u64)>> = match tree {
        Some(handle) => {
            let whole = handle.whole();
            let view = whole.view(handle.lens());
            whole
                .find_paths(&clipboard.paths)
                .into_iter()
                .map(|node| {
                    let node = view.node(node?);
                    (!node.removed).then(|| (node.is_dir(), if node.is_dir() { node.files } else { 1 }, node.size))
                })
                .collect()
        }
        None => vec![None; clipboard.paths.len()],
    };
    let entries = clipboard
        .paths
        .iter()
        .zip(known)
        .map(|(path, known)| match known {
            Some((is_dir, files, bytes)) => FileEntry { path: path.clone(), is_dir, count: Some((files, bytes)) },
            None => FileEntry { path: path.clone(), is_dir: false, count: None },
        })
        .collect();
    totals(clipboard.cut, entries)
}

/// Those the index does not know, looked at on disk – perhaps on the
/// network, so on a thread: a file counts, a folder stays unknown.
pub fn count_on_disk(files: Files) -> Files {
    let entries = files
        .entries
        .into_iter()
        .map(|entry| {
            if entry.count.is_some() {
                return entry;
            }
            let meta = std::fs::metadata(&entry.path).ok();
            let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
            FileEntry { count: meta.filter(|m| m.is_file()).map(|m| (1, m.len())), is_dir, path: entry.path }
        })
        .collect();
    totals(files.cut, entries)
}

fn totals(cut: bool, entries: Vec<FileEntry>) -> Files {
    let files = entries.iter().filter_map(|e| e.count).map(|(files, _)| files).sum();
    let bytes = entries.iter().filter_map(|e| e.count).map(|(_, bytes)| bytes).sum();
    let unknown = entries.iter().filter(|e| e.count.is_none()).count();
    Files { cut, entries, files, bytes, unknown, virtual_files: false }
}

/// Counts files that are not on a drive yet (copied on another computer,
/// attachments of a mail …) by what the program that has them says: the
/// entries at the top, each with the files in it.
pub fn count_virtual(list: &[VirtualFile]) -> Files {
    let mut entries: Vec<FileEntry> = Vec::new();
    for file in list {
        let name = file.path.to_string_lossy();
        let top = name.split(['\\', '/']).next().unwrap_or_default();
        let nested = top.len() < name.len();
        let ix = match entries.iter().position(|e| e.path.as_os_str() == top) {
            Some(ix) => ix,
            None => {
                entries.push(FileEntry { path: top.into(), is_dir: false, count: Some((0, 0)) });
                entries.len() - 1
            }
        };
        let entry = &mut entries[ix];
        entry.is_dir |= nested || file.is_dir;
        if !file.is_dir {
            let (files, bytes) = entry.count.unwrap_or_default();
            entry.count = Some((files + 1, bytes + file.size.unwrap_or(0)));
        }
    }
    let files = entries.iter().filter_map(|e| e.count).map(|(files, _)| files).sum();
    let bytes = entries.iter().filter_map(|e| e.count).map(|(_, bytes)| bytes).sum();
    Files { cut: false, entries, files, bytes, unknown: 0, virtual_files: true }
}

/// What the field in the command bar says.
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    pub icon: IconName,
    pub label: String,
    pub tooltip: String,
    /// Only what was shown goes along (exclusions or a search).
    pub only_shown: bool,
}

pub fn summary(forms: &[Form], files: Option<&Files>, note: Option<&Clip>) -> Summary {
    if let Some(files) = files {
        let n = files.entries.len();
        let mut tooltip = if files.cut {
            trn!(n, "{n} item cut – paste with Ctrl+V", "{n} items cut – paste with Ctrl+V")
        } else {
            trn!(n, "{n} item copied – paste with Ctrl+V", "{n} items copied – paste with Ctrl+V")
        };
        let paths: Vec<PathBuf> = files.entries.iter().map(|e| e.path.clone()).collect();
        let note = note.filter(|clip| clip.is_on(&paths));
        let (count, bytes) = note.map_or((files.files, files.bytes), |clip| (clip.files, clip.bytes));
        let mut label = format!("{} · {}", trn!(count, "{n} file", "{n} files"), format::bytes(bytes));
        if let Some(clip) = note {
            label = format!("{label} · {}", tr!("only what is shown"));
            let size = format::bytes(clip.kept_bytes);
            tooltip.push('\n');
            tooltip.push_str(&if files.cut {
                trn!(clip.kept_files, "Only what is shown goes along: {n} hidden file ({size}) stays.", "Only what is shown goes along: {n} hidden files ({size}) stay.", size = size)
            } else {
                trn!(clip.kept_files, "Only what is shown goes along: {n} hidden file ({size}) is left out.", "Only what is shown goes along: {n} hidden files ({size}) are left out.", size = size)
            });
        }
        if files.unknown > 0 {
            tooltip.push('\n');
            tooltip.push_str(tr!("Not every folder is known to the index yet."));
        }
        if files.virtual_files {
            tooltip.push('\n');
            tooltip.push_str(tr!("They come from another program or computer and are fetched when pasted."));
        }
        let icon = if files.cut { IconName::Scissors } else { IconName::Copy };
        return Summary { icon, label, tooltip, only_shown: note.is_some() };
    }
    let Some(main) = main_form(forms) else {
        return Summary { icon: IconName::Clipboard, label: tr!("Clipboard empty").into(), tooltip: tr!("Clipboard empty").into(), only_shown: false };
    };
    let label = match main.size {
        Some(size) => format!("{} · {}", main.kind(), format::bytes(size as u64)),
        None => main.kind().to_string(),
    };
    let kinds: Vec<&str> = forms.iter().map(Form::kind).collect();
    let tooltip = tr!("On the clipboard: {forms}", forms = kinds.join(", "));
    let icon = if main.mime.as_deref().is_some_and(|m| m.starts_with("image/")) { IconName::Image } else { IconName::ClipboardList };
    Summary { icon, label, tooltip, only_shown: false }
}

/// A form's content, ready to be shown.
#[derive(Clone)]
pub enum Shown {
    /// Text; `html`: the part of it to render, if it is HTML.
    Text { text: String, language: &'static str, html: Option<String>, truncated: bool },
    Image { image: Arc<Image>, hex: String },
    /// The files on the clipboard (from [`Files`]).
    Files,
    /// Bytes without a preview.
    Hex(String),
    Failed(String),
}

impl Shown {
    fn has_rendering(&self) -> bool {
        matches!(self, Shown::Text { html: Some(_), .. } | Shown::Image { .. } | Shown::Files)
    }
}

/// Decodes the bytes of `form`.
pub fn decode(form: &Form, bytes: &[u8]) -> Shown {
    let name = form.name.as_str();
    let mime = form.mime.as_deref().unwrap_or_default();
    let image = |format: ImageFormat, bytes: Vec<u8>| Shown::Image { hex: hex_dump(&bytes), image: Arc::new(Image::from_bytes(format, bytes)) };
    match name {
        "CF_UNICODETEXT" | "FileNameW" | "UniformResourceLocatorW" | "public.utf16-plain-text" => return text(utf16(bytes), "text", None),
        "HTML Format" => {
            let source = utf8(bytes);
            let html = fragment(&source).map(str::to_string);
            return text(source, "html", html);
        }
        "CF_DIB" | "CF_DIBV5" => {
            return match dib_to_bmp(bytes) {
                Some(bmp) => image(ImageFormat::Bmp, bmp),
                None => Shown::Hex(hex_dump(bytes)),
            };
        }
        "CF_LOCALE" if bytes.len() >= 4 => {
            let id = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            return text(format!("LCID 0x{id:04X}"), "text", None);
        }
        "Preferred DropEffect" if bytes.len() >= 4 => {
            let effect = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            let names: Vec<&str> = [(1, "copy"), (2, "move"), (4, "link")].into_iter().filter(|(bit, _)| effect & bit != 0).map(|(_, n)| n).collect();
            return text(format!("{effect} ({})", names.join(", ")), "text", None);
        }
        _ => {}
    }
    let picture = match mime {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" => Some(ImageFormat::Jpeg),
        "image/gif" => Some(ImageFormat::Gif),
        "image/webp" => Some(ImageFormat::Webp),
        "image/tiff" => Some(ImageFormat::Tiff),
        "image/bmp" => Some(ImageFormat::Bmp),
        "image/svg+xml" => Some(ImageFormat::Svg),
        _ => None,
    };
    if let Some(format) = picture {
        return image(format, bytes.to_vec());
    }
    if mime.starts_with("text/") || mime.ends_with("xml") || mime.ends_with("json") || name.ends_with("Text") {
        let language = match mime {
            "text/html" => "html",
            "application/xml" | "text/xml" | "image/svg+xml" => "xml",
            "application/json" => "json",
            _ => "text",
        };
        let html = (mime == "text/html").then(|| utf8(bytes));
        return text(utf8(bytes), language, html);
    }
    Shown::Hex(hex_dump(bytes))
}

fn text(text: String, language: &'static str, html: Option<String>) -> Shown {
    Shown::Text { text, language, html, truncated: false }
}

/// UTF-16 (little endian) up to the first NUL.
fn utf16(bytes: &[u8]) -> String {
    let words: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|w| u16::from_le_bytes(*w)).take_while(|&w| w != 0).collect();
    String::from_utf16_lossy(&words)
}

/// UTF-8 (or what comes close) up to the first NUL.
fn utf8(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// The HTML in Windows' "HTML Format": its header tells where it starts
/// and ends (offsets in bytes).
fn fragment(source: &str) -> Option<&str> {
    let offset = |key: &str| -> Option<usize> {
        let line = source.lines().take(12).find_map(|line| line.strip_prefix(key))?;
        line.trim().parse::<i64>().ok().filter(|&n| n >= 0).map(|n| n as usize)
    };
    let (start, end) = (offset("StartHTML:")?, offset("EndHTML:")?);
    source.get(start..end.min(source.len())).filter(|html| !html.trim().is_empty())
}

/// A device-independent bitmap (`CF_DIB`, `CF_DIBV5`) as a BMP file: the
/// 14 bytes of file header in front.
fn dib_to_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    let read32 = |at: usize| dib.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let header = read32(0)? as usize;
    if header < 12 || dib.len() < header {
        return None;
    }
    let (bits, compression, used) = if header == 12 {
        (u16::from_le_bytes([dib[10], dib[11]]) as usize, 0, 0)
    } else {
        (u16::from_le_bytes([*dib.get(14)?, *dib.get(15)?]) as usize, read32(16)?, read32(32)? as usize)
    };
    let entry = if header == 12 { 3 } else { 4 };
    let palette = if bits <= 8 { if used > 0 { used } else { 1 << bits } } else { used } * entry;
    // BI_BITFIELDS with the small header: the three masks follow it.
    let masks = if header == 40 && compression == 3 { 12 } else { 0 };
    let offset = 14 + header + masks + palette;
    let size = 14 + dib.len();
    let mut bmp = Vec::with_capacity(size);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(size as u32).to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&(offset as u32).to_le_bytes());
    bmp.extend_from_slice(dib);
    Some(bmp)
}

/// Bytes as a hex dump: offset, 16 bytes, what they read as.
pub fn hex_dump(bytes: &[u8]) -> String {
    let mut out = String::new();
    for (row, chunk) in bytes[..bytes.len().min(MAX_HEX)].chunks(16).enumerate() {
        let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02X}")).collect();
        let ascii: String = chunk.iter().map(|&b| if b.is_ascii_graphic() || b == b' ' { b as char } else { '.' }).collect();
        out.push_str(&format!("{:08X}  {:<47}  {ascii}\n", row * 16, hex.join(" ")));
    }
    if bytes.len() > MAX_HEX {
        out.push_str("…\n");
    }
    out
}

pub struct ClipboardView {
    reader: Reader,
    tree: Option<SharedTree>,
    /// A thread looking on disk at the files the index does not know.
    counting: Option<Task<()>>,
    /// What copying noted last (only what was shown).
    note: Option<Clip>,
    sequence: Option<u32>,
    forms: Vec<Form>,
    files: Option<Files>,
    error: Option<String>,
    expanded: bool,
    selected: Option<usize>,
    shown: Option<Shown>,
    /// Counts the forms loaded, so a late answer for another is dropped.
    loading: u64,
    source: bool,
    /// Made when first shown (they need the window).
    editor: Option<Entity<EditorState>>,
    view: Option<Entity<TextViewState>>,
    /// The values each filtered column of the forms' table is narrowed to
    /// (see `value_filter`); they stay when the clipboard changes.
    filters: HashMap<usize, HashSet<String>>,
    /// The value filter open, if any.
    value_popup: Option<Popup<usize>>,
    /// The card's: where the keys go back when the value filter closes.
    focus: FocusHandle,
    _watch: Option<Task<()>>,
}

impl ClipboardView {
    /// `watch`: follow the real clipboard (tests do not).
    pub fn new(reader: Reader, watch: bool, cx: &mut Context<Self>) -> Self {
        let watch = watch.then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    let sequence = platzwart_shell::clipboard_sequence();
                    let Ok(changed) = this.update(cx, |this, _| this.sequence != Some(sequence)) else { return };
                    if changed {
                        let read = cx.background_executor().spawn(async move {
                            let forms = platzwart_shell::clipboard_formats();
                            let files = platzwart_shell::files_from_clipboard();
                            // Files not on a drive yet (from another computer): their names.
                            let elsewhere = files.is_none().then(platzwart_shell::virtual_files_from_clipboard).flatten();
                            (forms, files, elsewhere)
                        });
                        let (forms, files, elsewhere) = read.await;
                        let ok = this.update(cx, |this, cx| {
                            match forms {
                                Ok(forms) => {
                                    this.sequence = Some(sequence);
                                    this.show(forms.into_iter().map(Form::new).collect(), files, elsewhere, cx);
                                }
                                // Another program holds it open: read again on the next round.
                                Err(err) => {
                                    this.error = Some(err.to_string());
                                    cx.notify();
                                }
                            }
                        });
                        if ok.is_err() {
                            return;
                        }
                    }
                    cx.background_executor().timer(WATCH).await;
                }
            })
        });
        Self {
            reader,
            tree: None,
            counting: None,
            note: None,
            sequence: None,
            forms: Vec::new(),
            files: None,
            error: None,
            expanded: false,
            selected: None,
            shown: None,
            loading: 0,
            source: false,
            editor: None,
            view: None,
            filters: HashMap::new(),
            value_popup: None,
            focus: cx.focus_handle(),
            _watch: watch,
        }
    }

    fn set_filter(&mut self, col: usize, chosen: Chosen, cx: &mut Context<Self>) {
        match chosen {
            Some(chosen) => self.filters.insert(col, chosen),
            None => self.filters.remove(&col),
        };
        cx.notify();
    }

    /// Opens the value filter of column `col` at `at`, the values of the
    /// forms the other columns' filters let through counted.
    fn open_value_filter(&mut self, col: usize, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        fn slot(view: &mut ClipboardView) -> &mut Option<Popup<usize>> {
            &mut view.value_popup
        }
        let chosen = self.filters.get(&col).cloned();
        let apply = |view: &mut Self, col, chosen, cx: &mut Context<Self>| view.set_filter(col, chosen, cx);
        let mut popup = Popup::open(col, column_title(col), chosen, at, slot, apply, window, cx);
        let mut others = self.filters.clone();
        others.remove(&col);
        let forms = self.forms.clone();
        let on_thread = forms.len() >= value_filter::THREAD_FROM;
        let count = move || value_filter::count(forms.iter().filter(|form| passes(form, &others)).map(|form| form.value(col)));
        popup.count(on_thread, count, |counts| counts, cx);
        self.value_popup = Some(popup);
        cx.notify();
    }

    pub fn set_tree(&mut self, tree: SharedTree, cx: &mut Context<Self>) {
        self.tree = Some(tree);
        self.recount(cx);
    }

    pub fn set_note(&mut self, note: Option<Clip>, cx: &mut Context<Self>) {
        self.note = note;
        cx.notify();
    }

    pub fn expanded(&self) -> bool {
        self.expanded
    }

    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.expanded = !self.expanded;
        if self.expanded {
            self.recount(cx);
            if self.shown.is_none() {
                self.load(cx);
            }
        }
        cx.notify();
    }

    pub fn summary(&self) -> Summary {
        summary(&self.forms, self.files.as_ref(), self.note.as_ref())
    }

    /// The clipboard holds `forms` now (and `files`, if those are files on a
    /// drive, or `elsewhere`, files another program hands over when pasted).
    pub fn show(&mut self, forms: Vec<Form>, files: Option<ClipboardFiles>, elsewhere: Option<Vec<VirtualFile>>, cx: &mut Context<Self>) {
        let before = self.selected.and_then(|ix| self.forms.get(ix)).map(|f| f.name.clone());
        self.error = None;
        self.forms = forms;
        self.files = match (files, elsewhere) {
            (Some(files), _) => Some(count_known(&files, self.tree.as_ref().map(|t| t.handle()).as_ref())),
            (None, Some(list)) => Some(count_virtual(&list)),
            (None, None) => None,
        };
        self.count_on_disk_soon(cx);
        // The same form as before, else the one that tells most.
        self.selected = before
            .and_then(|name| self.forms.iter().position(|f| f.name == name))
            .or_else(|| self.forms.iter().position(|f| is_file_list(&f.name)).filter(|_| self.files.is_some()))
            .or_else(|| main_form(&self.forms).and_then(|main| self.forms.iter().position(|f| f == main)));
        self.shown = None;
        self.editor = None;
        self.view = None;
        if self.expanded {
            self.load(cx);
        }
        cx.notify();
    }

    fn recount(&mut self, cx: &mut Context<Self>) {
        if let Some(files) = self.files.as_ref().filter(|files| !files.virtual_files) {
            let clipboard = ClipboardFiles { paths: files.entries.iter().map(|e| e.path.clone()).collect(), cut: files.cut };
            self.files = Some(count_known(&clipboard, self.tree.as_ref().map(|t| t.handle()).as_ref()));
            self.count_on_disk_soon(cx);
            cx.notify();
        }
    }

    /// The files the index does not know are looked at on disk on a
    /// thread (another program copied them, perhaps from the network);
    /// meanwhile they are not counted.
    fn count_on_disk_soon(&mut self, cx: &mut Context<Self>) {
        self.counting = None;
        let Some(files) = self.files.clone().filter(|files| !files.virtual_files && files.unknown > 0) else { return };
        let work = cx.background_executor().spawn(async move { count_on_disk(files) });
        self.counting = Some(cx.spawn(async move |this, cx| {
            let counted = work.await;
            this.update(cx, |this, cx| {
                this.counting = None;
                // Still the same clipboard.
                if this.files.as_ref().is_some_and(|files| files.entries.iter().map(|e| &e.path).eq(counted.entries.iter().map(|e| &e.path))) {
                    this.files = Some(counted);
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.selected == Some(ix) {
            return;
        }
        self.selected = Some(ix);
        self.shown = None;
        self.editor = None;
        self.view = None;
        self.load(cx);
        cx.notify();
    }

    fn set_source(&mut self, source: bool, cx: &mut Context<Self>) {
        self.source = source;
        self.editor = None;
        cx.notify();
    }

    /// Reads and decodes the form picked, off the UI thread.
    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.selected.and_then(|ix| self.forms.get(ix)).cloned() else { return };
        self.loading += 1;
        if is_file_list(&form.name) && self.files.is_some() {
            self.shown = Some(Shown::Files);
            return;
        }
        let (reader, loading) = (self.reader, self.loading);
        // As much as the preview reads of a file (a setting).
        let limit = crate::preview_limit::bytes(cx) as usize;
        let work = cx.background_executor().spawn(async move {
            match reader(form.id, limit) {
                Ok(bytes) => {
                    let mut shown = decode(&form, &bytes);
                    if let Shown::Text { truncated, .. } = &mut shown {
                        *truncated = form.size.is_some_and(|size| size > bytes.len());
                    }
                    shown
                }
                Err(err) if err.kind() == io::ErrorKind::Unsupported => Shown::Failed(tr!("This form is handed over as a drawing object; its picture is in CF_DIB.").into()),
                Err(err) => Shown::Failed(tr!("Could not read the clipboard: {error}", error = err)),
            }
        });
        cx.spawn(async move |this, cx| {
            let shown = work.await;
            this.update(cx, |this, cx| {
                if this.loading == loading {
                    this.shown = Some(shown);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The forms' table: a right-click on a column's title opens its value
    /// filter, a funnel marks a filtered one.
    fn render_table(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let cell = |text: String, width: f32| div().w(px(width)).flex_shrink_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(text);
        let open = self.value_popup.as_ref().map(|popup| popup.key);
        let title = |col: usize| {
            let title = h_flex()
                .id(("clipboard-head", col))
                .debug_selector(move || format!("clipboard-head-{col}"))
                .gap_1()
                .overflow_hidden()
                .when(open == Some(col), |this| this.text_color(theme.primary))
                .child(column_title(col))
                .when(self.filters.contains_key(&col), |this| this.child(Icon::new(IconName::Funnel).xsmall().text_color(theme.primary)))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_value_filter(col, event.position, window, cx);
                    }),
                );
            match col {
                0 => title.w(px(150.)).flex_shrink_0(),
                1 => title.w(px(110.)).flex_shrink_0(),
                _ => title.flex_1().justify_end(),
            }
        };
        let head = h_flex()
            .px_2()
            .py_1()
            .gap_2()
            .text_xs()
            .text_color(theme.muted_foreground)
            .border_b_1()
            .border_color(theme.border)
            .children(COLUMNS.map(title));
        let shown = self.forms.iter().enumerate().filter(|(_, form)| passes(form, &self.filters));
        let rows = shown.map(|(ix, form)| {
            let selected = self.selected == Some(ix);
            h_flex()
                .id(("clipboard-form", ix))
                .debug_selector(move || format!("clipboard-form-{ix}"))
                .px_2()
                .py_0p5()
                .gap_2()
                .text_sm()
                .rounded_sm()
                .cursor_pointer()
                .when(selected, |row| row.bg(theme.accent).text_color(theme.accent_foreground))
                .when(!selected, |row| row.hover(|row| row.bg(theme.muted)))
                .child(cell(form.name.clone(), 150.))
                .child(cell(form.mime.clone().unwrap_or_else(|| "–".into()), 110.))
                .child(div().flex_1().text_right().whitespace_nowrap().child(form.size.map(|s| format::bytes(s as u64)).unwrap_or_else(|| "–".into())))
                .on_click(cx.listener(move |this, _, _, cx| this.select(ix, cx)))
        });
        let body = if self.forms.is_empty() {
            div().p_2().text_sm().text_color(theme.muted_foreground).child(match &self.error {
                Some(error) => tr!("Could not read the clipboard: {error}", error = error),
                None => tr!("Clipboard empty").to_string(),
            })
        } else {
            div()
        };
        v_flex()
            .w(px(360.))
            .flex_shrink_0()
            .h_full()
            .border_r_1()
            .border_color(theme.border)
            .child(head)
            .child(div().id("clipboard-forms").flex_1().min_h_0().overflow_y_scroll().p_1().children(rows).child(body))
            // A column's value filter, over everything.
            .children(self.value_popup.as_ref().map(|popup| popup.render()))
            .when(!self.forms.is_empty(), |this| {
                // What the field says, with the hint on exclusions.
                let summary = self.summary();
                this.child(
                    v_flex()
                        .debug_selector(|| "clipboard-summary".into())
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .gap_0p5()
                        .border_t_1()
                        .border_color(theme.border)
                        .text_xs()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(summary.label))
                        .children(summary.tooltip.lines().map(|line| div().text_color(theme.muted_foreground).child(line.to_string()))),
                )
            })
            .into_any_element()
    }

    fn render_content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let Some(form) = self.selected.and_then(|ix| self.forms.get(ix)).cloned() else {
            return div().into_any_element();
        };
        let Some(shown) = self.shown.clone() else {
            return div().p_3().text_sm().text_color(theme.muted_foreground).child(tr!("Loading …")).into_any_element();
        };
        let source = self.source || !shown.has_rendering();
        let switch = shown.has_rendering().then(|| {
            h_flex()
                .gap_0p5()
                .child(
                    Button::new("clipboard-rendered")
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(IconName::Eye))
                        .label(tr!("Rendered"))
                        .selected(!source)
                        .on_click(cx.listener(|this, _, _, cx| this.set_source(false, cx))),
                )
                .child(
                    Button::new("clipboard-source")
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(IconName::Code))
                        .label(tr!("Source"))
                        .selected(source)
                        .on_click(cx.listener(|this, _, _, cx| this.set_source(true, cx))),
                )
        });
        let size = form.size.map(|s| format::bytes(s as u64)).unwrap_or_default();
        let header = h_flex()
            .flex_shrink_0()
            .px_2()
            .py_0p5()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .text_xs()
            .child(div().flex_1().overflow_hidden().text_ellipsis().whitespace_nowrap().child(format!("{} · {} · {size}", form.name, form.kind())))
            .children(switch);
        let body: AnyElement = match (&shown, source) {
            (Shown::Text { html: Some(html), .. }, false) => {
                let view = self.view.get_or_insert_with(|| {
                    let html = html.clone();
                    cx.new(|cx| TextViewState::html(&html, cx))
                });
                div()
                    .debug_selector(|| "clipboard-rendered".into())
                    .flex_1()
                    .min_h_0()
                    .px_3()
                    .child(TextView::new(view).scrollable(true).selectable(true).size_full())
                    .into_any_element()
            }
            (Shown::Image { image, .. }, false) => div()
                .debug_selector(|| "clipboard-picture".into())
                .flex_1()
                .min_h_0()
                .p_2()
                .child(img(image.clone()).size_full().object_fit(ObjectFit::Contain))
                .into_any_element(),
            (Shown::Files, false) => self.render_files(cx),
            (Shown::Failed(message), _) => div().p_3().text_sm().text_color(theme.muted_foreground).child(message.clone()).into_any_element(),
            (shown, _) => {
                let (text, language, wrap) = match shown {
                    Shown::Text { text, language, .. } => (text.clone(), *language, *language == "text"),
                    Shown::Image { hex, .. } | Shown::Hex(hex) => (hex.clone(), "text", false),
                    Shown::Files => {
                        let paths: Vec<String> = self.files.iter().flat_map(|f| &f.entries).map(|e| e.path.display().to_string()).collect();
                        (paths.join("\n"), "text", false)
                    }
                    Shown::Failed(_) => unreachable!("handled above"),
                };
                let editor = self.editor.get_or_insert_with(|| {
                    cx.new(|cx| EditorState::new(window, cx).language(language).line_number(!wrap).soft_wrap(wrap).default_value(text))
                });
                div()
                    .debug_selector(|| "clipboard-source".into())
                    .flex_1()
                    .min_h_0()
                    .child(Editor::new(editor).readonly(true).bordered(false).size_full())
                    .into_any_element()
            }
        };
        let truncated = matches!(shown, Shown::Text { truncated: true, .. });
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(header)
            .child(body)
            .when(truncated, |this| {
                this.child(div().px_2().py_0p5().text_xs().text_color(theme.muted_foreground).child(tr!("Only the beginning is shown.")))
            })
            .into_any_element()
    }

    fn render_files(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let Some(files) = &self.files else { return div().into_any_element() };
        let rows = files.entries.iter().map(|entry| {
            let count = match entry.count {
                Some((files, bytes)) if entry.is_dir => format!("{} · {}", trn!(files, "{n} file", "{n} files"), format::bytes(bytes)),
                Some((_, bytes)) => format::bytes(bytes),
                None => "?".into(),
            };
            h_flex()
                .gap_2()
                .px_2()
                .py_0p5()
                .text_sm()
                .child(Icon::new(if entry.is_dir { IconName::Folder } else { IconName::File }).small().text_color(theme.muted_foreground))
                .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(entry.path.display().to_string()))
                .child(div().flex_shrink_0().text_color(theme.muted_foreground).child(count))
        });
        div()
            .id("clipboard-files")
            .debug_selector(|| "clipboard-files".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .py_1()
            .children(rows)
            .into_any_element()
    }
}

impl Focusable for ClipboardView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ClipboardView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let table = self.render_table(cx);
        let content = self.render_content(window, cx);
        div().px_2().pb_2().border_b_1().border_color(theme.border).child(
            h_flex()
                .debug_selector(|| "clipboard-card".into())
                .track_focus(&self.focus)
                .h(crate::zoom::scaled(280., cx))
                .items_stretch()
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .bg(theme.secondary)
                .overflow_hidden()
                .child(table)
                .child(content),
        )
    }
}

/// The field in the command bar; a click unfolds the card.
pub fn field(view: &Entity<ClipboardView>, cx: &App) -> Button {
    let (summary, expanded) = {
        let view = view.read(cx);
        (view.summary(), view.expanded)
    };
    let view = view.clone();
    let label: SharedString = summary.label.into();
    Button::new("clipboard-field")
        .ghost()
        .icon(Icon::new(if summary.only_shown { IconName::Funnel } else { summary.icon }))
        .label(label)
        .dropdown_caret(true)
        .selected(expanded)
        .tooltip(summary.tooltip)
        .on_click(move |_, _, cx| view.update(cx, |view, cx| view.toggle(cx)))
}

#[cfg(test)]
mod tests {
    use super::{ClipboardView, FileEntry, Form, Shown, count, count_virtual, decode, dib_to_bmp, field, fragment, hex_dump, is_file_list, main_form, mime_of, summary};
    use crate::clip_plan::Clip;
    use gpui_kit::{AppContext as _, Modifiers, MouseButton, ParentElement as _, Render, Styled as _, TestAppContext, div, px, size};
    use platzwart_core::format;
    use platzwart_shell::{ClipboardFiles, VirtualFile};

    fn host_zip() -> Vec<VirtualFile> {
        vec![VirtualFile { path: "Platzwart-retour.zip".into(), is_dir: false, size: Some(34_489_401) }]
    }

    fn form(id: u32, name: &str, size: usize) -> Form {
        Form { id, name: name.into(), mime: mime_of(name), size: Some(size) }
    }

    const HTML: &str = "Version:0.9\r\nStartHTML:0000000105\r\nEndHTML:0000000142\r\nStartFragment:0000000117\r\nEndFragment:0000000128\r\n<html><body><b>Fett</b></body></html>";

    /// Formats get MIME types; the one telling most leads.
    #[test]
    fn forms_and_their_types() {
        assert_eq!(mime_of("CF_UNICODETEXT").as_deref(), Some("text/plain"));
        assert_eq!(mime_of("HTML Format").as_deref(), Some("text/html"));
        assert_eq!(mime_of("PNG").as_deref(), Some("image/png"));
        assert_eq!(mime_of("image/SVG+xml").as_deref(), Some("image/svg+xml"));
        assert_eq!(mime_of("Chromium internal source URL"), None);
        // macOS' types.
        assert_eq!(mime_of("public.utf8-plain-text").as_deref(), Some("text/plain"));
        assert_eq!(mime_of("public.png").as_deref(), Some("image/png"));
        assert_eq!(mime_of("public.file-url").as_deref(), Some("text/uri-list"));
        assert!(is_file_list("public.file-url"));
        let mac = [form(1, "public.utf8-plain-text", 10), form(2, "public.html", 400), form(3, "public.tiff", 9000)];
        assert_eq!(main_form(&mac).unwrap().name, "public.tiff");
        assert_eq!(main_form(&mac[..2]).unwrap().name, "public.html");
        let forms = [form(13, "CF_UNICODETEXT", 10), form(49_000, "HTML Format", 500), form(49_001, "PNG", 2000)];
        assert_eq!(main_form(&forms).unwrap().name, "PNG");
        assert_eq!(main_form(&forms[..2]).unwrap().name, "HTML Format");

        let s = summary(&forms[..2], None, None);
        assert_eq!(s.label, "text/html · 500 bytes");
        assert!(s.tooltip.contains("text/plain") && s.tooltip.contains("text/html"));
        assert_eq!(summary(&[], None, None).label, "Clipboard empty");
    }

    /// Files are counted by the index (or the disk); with a note of what
    /// was shown, that counts, and the field says so.
    #[test]
    fn files_on_the_clipboard() {
        let dir = std::env::temp_dir().join(format!("platzwart-clipboard-view-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(dir.join("ordner")).unwrap();
        std::fs::write(dir.join("a.txt"), vec![0u8; 300]).unwrap();
        std::fs::write(dir.join("ordner").join("b.txt"), vec![0u8; 700]).unwrap();
        let tree = platzwart_core::scan(&dir).unwrap();
        let paths = vec![dir.join("a.txt"), dir.join("ordner")];
        let clipboard = ClipboardFiles { paths: paths.clone(), cut: false };

        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        let files = count(&clipboard, Some(&tree.handle()));
        assert_eq!((files.files, files.bytes, files.unknown), (2, 1000, 0));
        let s = summary(&[], Some(&files), None);
        assert_eq!(s.label, "2 files · 1000 bytes");
        assert!(!s.only_shown);
        // Without the index: the file from the disk, the folder unknown.
        let unindexed = count(&clipboard, None);
        assert_eq!((unindexed.files, unindexed.unknown), (1, 1));
        assert!(summary(&[], Some(&unindexed), None).tooltip.contains("index"));

        let note = Clip { sources: paths.clone(), entries: Vec::new(), files: 1, bytes: 300, kept_files: 1, kept_bytes: 700 };
        let s = summary(&[], Some(&files), Some(&note));
        assert_eq!(s.label, "1 file · 300 bytes · only what is shown");
        assert!(s.only_shown && s.tooltip.contains("left out"));
        let other = Clip { sources: vec![dir.join("a.txt")], ..note };
        assert!(!summary(&[], Some(&files), Some(&other)).only_shown, "another clipboard");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Files copied on another computer (not on a drive yet) count by what
    /// their program says: the entries at the top, with what is in them.
    #[test]
    fn files_from_another_computer() {
        let mut list = host_zip();
        list.extend([
            VirtualFile { path: "Ordner".into(), is_dir: true, size: None },
            VirtualFile { path: r"Ordner\a.txt".into(), is_dir: false, size: Some(300) },
            VirtualFile { path: r"Ordner\Unter\b.txt".into(), is_dir: false, size: None },
            VirtualFile { path: "Neu/c.txt".into(), is_dir: false, size: Some(7) },
        ]);
        let files = count_virtual(&list);
        assert_eq!(
            files.entries,
            [
                FileEntry { path: "Platzwart-retour.zip".into(), is_dir: false, count: Some((1, 34_489_401)) },
                FileEntry { path: "Ordner".into(), is_dir: true, count: Some((2, 300)) },
                FileEntry { path: "Neu".into(), is_dir: true, count: Some((1, 7)) },
            ]
        );
        assert_eq!((files.files, files.bytes, files.unknown, files.cut), (4, 34_489_708, 0, false));
        let s = summary(&[], Some(&files), None);
        assert_eq!(s.label, format!("4 files · {}", format::bytes(34_489_708)));
        assert!(s.tooltip.contains("another program or computer"), "{}", s.tooltip);
        // Files on a drive don't say so.
        let on_a_drive = count(&ClipboardFiles { paths: Vec::new(), cut: false }, None);
        assert!(!summary(&[], Some(&on_a_drive), None).tooltip.contains("another program"));
    }

    /// Files the index does not know are looked at on disk on a thread:
    /// not counted right away, then counted.
    #[gpui_kit::test]
    fn files_unknown_counted_on_a_thread(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(format!("platzwart-clipboard-disk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), vec![0u8; 300]).unwrap();
        let view = cx.new(|cx| ClipboardView::new(fake_reader, false, cx));
        let clipboard = ClipboardFiles { paths: vec![dir.join("a.txt")], cut: false };
        view.update(cx, |v, cx| v.show(Vec::new(), Some(clipboard), None, cx));
        let counted = |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.files.as_ref().map(|f| (f.files, f.bytes, f.unknown)));
        assert_eq!(counted(cx), Some((0, 0, 1)), "not yet");
        cx.run_until_parked();
        assert_eq!(counted(cx), Some((1, 300, 0)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Text, HTML, pictures and the rest decode for showing.
    #[test]
    fn decoding_forms() {
        let unicode: Vec<u8> = "Grüße\0Rest".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let Shown::Text { text, html: None, .. } = decode(&form(13, "CF_UNICODETEXT", 0), &unicode) else { panic!("text") };
        assert_eq!(text, "Grüße");

        assert_eq!(fragment(HTML), Some("<html><body><b>Fett</b></body></html>"));
        let Shown::Text { html: Some(html), language: "html", .. } = decode(&form(1, "HTML Format", 0), HTML.as_bytes()) else { panic!("html") };
        assert!(html.contains("<b>Fett</b>"));

        // A 1×1 picture, 24 bits, as a DIB: becomes a BMP file.
        let mut dib = Vec::new();
        for value in [40u32, 1, 1] {
            dib.extend_from_slice(&value.to_le_bytes());
        }
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&24u16.to_le_bytes());
        dib.extend_from_slice(&[0; 24]);
        dib.extend_from_slice(&[0, 0, 255, 0]);
        let bmp = dib_to_bmp(&dib).unwrap();
        assert_eq!(&bmp[..2], b"BM");
        assert_eq!(u32::from_le_bytes(bmp[2..6].try_into().unwrap()) as usize, bmp.len());
        assert_eq!(u32::from_le_bytes(bmp[10..14].try_into().unwrap()), 54, "pixels after both headers");
        assert!(matches!(decode(&form(8, "CF_DIB", 0), &dib), Shown::Image { .. }));
        assert!(dib_to_bmp(&[1, 2]).is_none());

        assert!(matches!(decode(&form(2, "Ole Private Data", 0), &[1, 2, 3]), Shown::Hex(_)));
        assert_eq!(hex_dump(b"AB\x00"), format!("00000000  {:<47}  AB.\n", "41 42 00"));
        let effect = decode(&form(3, "Preferred DropEffect", 0), &5u32.to_le_bytes());
        assert!(matches!(effect, Shown::Text { text, .. } if text == "5 (copy, link)"));
    }

    fn fake_reader(id: u32, _: usize) -> std::io::Result<Vec<u8>> {
        Ok(match id {
            13 => "Hallo".encode_utf16().flat_map(u16::to_le_bytes).collect(),
            _ => HTML.as_bytes().to_vec(),
        })
    }

    /// The field unfolds the card: the forms as a table, the one telling
    /// most shown rendered, another picked shown as source (in a window
    /// never shown; the real clipboard stays untouched).
    #[gpui_kit::test]
    fn the_card(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        struct Root(gpui_kit::Entity<ClipboardView>);
        impl Render for Root {
            fn render(&mut self, _: &mut gpui_kit::Window, cx: &mut gpui_kit::Context<Self>) -> impl gpui_kit::IntoElement {
                let expanded = self.0.read(cx).expanded();
                div().size_full().child(field(&self.0, cx)).children(expanded.then(|| self.0.clone()))
            }
        }
        let view = cx.new(|cx| ClipboardView::new(fake_reader, false, cx));
        let (_, cx) = cx.add_window_view(|_, cx| {
            cx.observe(&view, |_, _, cx| cx.notify()).detach();
            Root(view.clone())
        });
        cx.simulate_resize(size(px(1000.), px(700.)));
        view.update(cx, |v, cx| v.show(vec![form(13, "CF_UNICODETEXT", 12), form(49_000, "HTML Format", 141)], None, None, cx));
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |v, _| v.summary().label), "text/html · 141 bytes");

        let click = |cx: &mut gpui_kit::VisualTestContext, selector: &'static str| {
            let at = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} drawn")).center();
            cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
        };
        view.update(cx, |v, cx| v.toggle(cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("clipboard-card").is_some());
        assert!(cx.debug_bounds("clipboard-rendered").is_some(), "HTML rendered");
        assert!(cx.debug_bounds("clipboard-summary").is_some(), "the summary below the table");

        click(cx, "clipboard-form-0");
        assert!(cx.debug_bounds("clipboard-source").is_some(), "plain text as source");
        assert!(matches!(view.read_with(cx, |v, _| v.shown.clone()), Some(Shown::Text { ref text, .. }) if text == "Hallo"));

        // A ZIP file copied on the host of a virtual machine: listed as a file.
        let forms = vec![form(49_300, "DataObject", 8), form(49_311, "FileGroupDescriptorW", 596), form(49_312, "FileContents", 0)];
        view.update(cx, |v, cx| v.show(forms, None, Some(host_zip()), cx));
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |v, _| v.summary().label), format!("1 file · {}", format::bytes(34_489_401)));
        assert!(cx.debug_bounds("clipboard-files").is_some(), "the descriptor shown as the files it names");

        view.update(cx, |v, cx| v.toggle(cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("clipboard-card").is_none());
    }

    /// A right-click on a column's title of the forms' table opens its value
    /// filter – here the MIME types, with how many forms have each. Checked,
    /// only those forms are listed, at once; the filter stays when the
    /// clipboard changes, "Show all" lists them all again.
    #[gpui_kit::test]
    fn the_forms_filter_by_value(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        struct Root(gpui_kit::Entity<ClipboardView>);
        impl Render for Root {
            fn render(&mut self, _: &mut gpui_kit::Window, _: &mut gpui_kit::Context<Self>) -> impl gpui_kit::IntoElement {
                div().size_full().child(self.0.clone())
            }
        }
        let view = cx.new(|cx| ClipboardView::new(fake_reader, false, cx));
        let (_, cx) = cx.add_window_view(|_, cx| {
            cx.observe(&view, |_, _, cx| cx.notify()).detach();
            Root(view.clone())
        });
        cx.simulate_resize(size(px(1000.), px(700.)));
        let forms = || vec![form(13, "CF_UNICODETEXT", 12), form(1, "CF_TEXT", 6), form(49_000, "HTML Format", 141), form(49_161, "Ole Private Data", 8)];
        view.update(cx, |v, cx| v.show(forms(), None, None, cx));
        cx.run_until_parked();
        let listed = |cx: &mut gpui_kit::VisualTestContext| (0..4).filter(|ix| cx.debug_bounds(format!("clipboard-form-{ix}").leak()).is_some()).collect::<Vec<_>>();
        assert_eq!(listed(cx), [0, 1, 2, 3]);

        let head = cx.debug_bounds("clipboard-head-1").expect("the MIME type's title");
        cx.simulate_mouse_down(head.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(head.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        let filter = view.read_with(cx, |v, _| v.value_popup.as_ref().map(|p| p.filter().clone())).expect("open");
        let shown = filter.read_with(cx, |f, cx| f.shown(cx));
        assert_eq!(shown, [("text/plain".to_string(), 2), ("text/html".to_string(), 1), ("–".to_string(), 1)]);

        let row = cx.debug_bounds("value-filter-row-0").expect("text/plain");
        cx.simulate_click(row.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(listed(cx), [0, 1], "live");
        assert!(cx.debug_bounds("clipboard-head-1").is_some());

        cx.simulate_keystrokes("escape");
        assert!(view.read_with(cx, |v, _| v.value_popup.is_none()), "closed");
        view.update(cx, |v, cx| v.show(forms(), None, None, cx));
        cx.run_until_parked();
        assert_eq!(listed(cx), [0, 1], "the clipboard read again: still filtered");

        cx.simulate_mouse_down(head.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(head.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        let all = cx.debug_bounds("value-filter-show-all").expect("Show all");
        cx.simulate_click(all.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(listed(cx), [0, 1, 2, 3]);
    }
}
