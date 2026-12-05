//! The text of office documents, without Office: read straight from the XML
//! inside their ZIP container, for a preview. Word (`.docx` …), PowerPoint
//! (`.pptx` …), Excel (`.xlsx` …) and OpenDocument (`.odt`, `.ods`, `.odp` …).
//!
//! The result is a list of [`Block`]s: headings, paragraphs, list items
//! with their labels ("1.", "a)", "•"), tables, and where slides or sheets
//! begin. Deleted text (tracked changes), hidden text, field codes, notes
//! and comments are left out; so are headers and footers.

mod odf;
mod sheets;
mod slides;
mod word;
mod xml;

use std::fs::File;
use std::io::{self, BufReader, Read as _};
use std::path::Path;

use xml::{Event, Events, attr, local, resolve, unescape};

/// A part (an XML file inside the container) is read up to this size.
const MAX_PART: u64 = 64 * 1024 * 1024;
/// Table columns beyond this are left out.
const MAX_COLUMNS: usize = 64;
/// A row repeated (OpenDocument) is shown at most this often.
const MAX_REPEAT: usize = 100;

/// A piece of a document. Text may hold tabs and line breaks (`\n`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// A heading, `level` 1 to 6.
    #[allow(missing_docs)]
    Heading { level: u8, text: String },
    /// A paragraph of text.
    Paragraph(String),
    /// `level` 0 is the outermost; `label` is "1.", "a)", "•" or empty.
    #[allow(missing_docs)]
    ListItem { level: u8, label: String, text: String },
    /// Rows of cells; the cells' paragraphs are joined by spaces.
    Table(Vec<Vec<String>>),
    /// A slide begins (counted from 1), with its title.
    #[allow(missing_docs)]
    Slide { number: usize, title: Option<String> },
    /// A sheet of a workbook begins, with its name.
    Sheet(String),
}

impl Block {
    fn len(&self) -> usize {
        match self {
            Block::Heading { text, .. } | Block::Paragraph(text) | Block::Sheet(text) => text.len(),
            Block::ListItem { label, text, .. } => label.len() + text.len(),
            Block::Table(rows) => rows.iter().flatten().map(String::len).sum(),
            Block::Slide { title, .. } => title.as_ref().map_or(0, String::len),
        }
    }
}

/// What [`read_document`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// Headings, paragraphs, lists, tables, slides and sheets, in document order.
    pub blocks: Vec<Block>,
    /// The document goes on beyond the limit.
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    Slides,
    Sheets,
    Odf(odf::Kind),
}

const ENDINGS: &[(&str, Kind)] = &[
    ("docx", Kind::Word),
    ("docm", Kind::Word),
    ("dotx", Kind::Word),
    ("dotm", Kind::Word),
    ("pptx", Kind::Slides),
    ("pptm", Kind::Slides),
    ("potx", Kind::Slides),
    ("potm", Kind::Slides),
    ("ppsx", Kind::Slides),
    ("ppsm", Kind::Slides),
    ("xlsx", Kind::Sheets),
    ("xlsm", Kind::Sheets),
    ("xltx", Kind::Sheets),
    ("xltm", Kind::Sheets),
    ("odt", Kind::Odf(odf::Kind::Text)),
    ("ott", Kind::Odf(odf::Kind::Text)),
    ("ods", Kind::Odf(odf::Kind::Sheets)),
    ("ots", Kind::Odf(odf::Kind::Sheets)),
    ("odp", Kind::Odf(odf::Kind::Slides)),
    ("otp", Kind::Odf(odf::Kind::Slides)),
];

fn kind_of(path: &Path) -> Option<Kind> {
    let ext = path.extension()?;
    ENDINGS.iter().find(|(ending, _)| ext.eq_ignore_ascii_case(ending)).map(|&(_, kind)| kind)
}

/// Whether [`read_document`] can read the file (by its ending).
pub fn is_document(path: &Path) -> bool {
    kind_of(path).is_some()
}

/// The document at `path`, up to about `limit` bytes of text.
pub fn read_document(path: &Path, limit: usize) -> io::Result<Document> {
    let kind = kind_of(path).ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "not an office document"))?;
    let mut package = Package::open(path)?;
    let mut out = Collector::new(limit);
    match kind {
        Kind::Word => word::read(&mut package, &mut out)?,
        Kind::Slides => slides::read(&mut package, &mut out)?,
        Kind::Sheets => sheets::read(&mut package, &mut out)?,
        Kind::Odf(kind) => odf::read(&mut package, kind, &mut out)?,
    }
    Ok(Document { blocks: out.blocks, truncated: out.truncated })
}

fn missing(part: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("the document has no part {part}"))
}

// ----------------------------------------------------------------------------
// The ZIP container ("package") and the relationships between its parts.

struct Relationship {
    id: String,
    /// The last word of the type: `officeDocument`, `styles`, `slide`, …
    kind: String,
    /// The part's name, resolved.
    target: String,
}

struct Package {
    zip: zip::ZipArchive<BufReader<File>>,
}

impl Package {
    fn open(path: &Path) -> io::Result<Self> {
        let zip = zip::ZipArchive::new(BufReader::new(File::open(path)?)).map_err(io::Error::other)?;
        Ok(Self { zip })
    }

    /// A part as text; `None` if it is missing or unreadable.
    fn part(&mut self, name: &str) -> Option<String> {
        let name = name.trim_start_matches('/');
        // Part names are case-insensitive.
        let index = self
            .zip
            .index_for_name(name)
            .or_else(|| self.zip.file_names().position(|n| n.is_ok_and(|n| n.eq_ignore_ascii_case(name))))?;
        let entry = self.zip.by_index(index).ok()?;
        let mut bytes = Vec::new();
        entry.take(MAX_PART).read_to_end(&mut bytes).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn names(&self) -> Vec<String> {
        self.zip.file_names().filter_map(|n| n.ok().map(|n| n.into_owned())).collect()
    }

    /// The relationships of `part` ("" for the package itself); external
    /// targets (web addresses) are left out.
    fn relationships(&mut self, part: &str) -> Vec<Relationship> {
        let (folder, file) = part.rsplit_once('/').unwrap_or(("", part));
        let rels = match (folder, file) {
            (_, "") => "_rels/.rels".to_string(),
            ("", file) => format!("_rels/{file}.rels"),
            (folder, file) => format!("{folder}/_rels/{file}.rels"),
        };
        let Some(xml) = self.part(&rels) else { return Vec::new() };
        Events::new(&xml)
            .filter_map(|event| match event {
                Event::Start { name, attrs, .. } if local(name) == "Relationship" => {
                    if attr(attrs, "TargetMode").is_some_and(|mode| mode.eq_ignore_ascii_case("External")) {
                        return None;
                    }
                    Some(Relationship {
                        id: attr(attrs, "Id")?.to_string(),
                        kind: attr(attrs, "Type")?.rsplit('/').next()?.to_string(),
                        target: resolve(folder, &unescape(attr(attrs, "Target")?)),
                    })
                }
                _ => None,
            })
            .collect()
    }

    /// The main part the package names, else `default`.
    fn main_part(&mut self, default: &str) -> String {
        self.relationships("").into_iter().find(|r| r.kind == "officeDocument").map_or_else(|| default.into(), |r| r.target)
    }
}

// ----------------------------------------------------------------------------
// Collecting blocks: paragraphs go into table cells while one is open.

struct Collector {
    limit: usize,
    /// Bytes of text in `blocks`.
    size: usize,
    blocks: Vec<Block>,
    truncated: bool,
    /// Tables being read, with their rows so far.
    tables: Vec<Vec<Vec<String>>>,
    /// Table rows being read, with their cells so far.
    rows: Vec<Vec<String>>,
    /// Table cells being read.
    cells: Vec<String>,
}

impl Collector {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            size: 0,
            blocks: Vec::new(),
            truncated: false,
            tables: Vec::new(),
            rows: Vec::new(),
            cells: Vec::new(),
        }
    }

    fn in_cell(&self) -> bool {
        !self.cells.is_empty()
    }

    fn table_start(&mut self) {
        self.tables.push(Vec::new());
    }

    fn row_start(&mut self) {
        self.rows.push(Vec::new());
    }

    fn cell_start(&mut self) {
        self.cells.push(String::new());
    }

    /// Ends a cell, standing for `repeat` equal cells.
    fn cell_end(&mut self, repeat: usize) {
        if let (Some(cell), Some(row)) = (self.cells.pop(), self.rows.last_mut()) {
            let room = MAX_COLUMNS.saturating_sub(row.len());
            row.extend(std::iter::repeat_n(cell, repeat.min(room)));
        }
    }

    /// Ends a row, standing for `repeat` equal rows; empty rows are left out.
    fn row_end(&mut self, repeat: usize) {
        if let (Some(mut row), Some(table)) = (self.rows.pop(), self.tables.last_mut()) {
            while row.last().is_some_and(String::is_empty) {
                row.pop();
            }
            if !row.is_empty() {
                table.extend(std::iter::repeat_n(row, repeat.clamp(1, MAX_REPEAT)));
            }
        }
    }

    fn table_end(&mut self) {
        if let Some(table) = self.tables.pop().filter(|rows| !rows.is_empty()) {
            self.add(Block::Table(table));
        }
    }

    /// Adds a block to the document, or, inside a table cell, its text to the cell.
    fn add(&mut self, block: Block) {
        if let Some(cell) = self.cells.last_mut() {
            let text = match block {
                Block::Heading { text, .. } | Block::Paragraph(text) => text,
                Block::ListItem { label, text, .. } if !label.is_empty() => format!("{label} {text}"),
                Block::ListItem { text, .. } => text,
                Block::Table(rows) => rows.iter().flatten().filter(|c| !c.is_empty()).cloned().collect::<Vec<_>>().join(" "),
                Block::Slide { .. } | Block::Sheet(_) => return,
            };
            if !cell.is_empty() {
                cell.push(' ');
            }
            cell.extend(text.chars().map(|c| if c == '\n' || c == '\t' { ' ' } else { c }));
            return;
        }
        if self.size >= self.limit {
            self.truncated = true;
            return;
        }
        self.size += block.len();
        self.blocks.push(block);
    }
}

// ----------------------------------------------------------------------------
// Numbers of list items.

/// `n` written in a number format: `decimal`, `decimalZero`, `lowerLetter`,
/// `upperLetter`, `lowerRoman`, `upperRoman` (Word's names).
fn number(n: u32, format: &str) -> String {
    match format {
        "lowerLetter" | "upperLetter" => {
            // a … z, then aa … zz, aaa …
            let letter = char::from(b'a' + ((n.max(1) - 1) % 26) as u8);
            let text = letter.to_string().repeat(((n.max(1) - 1) / 26 + 1) as usize);
            if format == "upperLetter" { text.to_ascii_uppercase() } else { text }
        }
        "lowerRoman" => roman(n).to_ascii_lowercase(),
        "upperRoman" => roman(n),
        "decimalZero" => format!("{n:02}"),
        _ => n.to_string(),
    }
}

fn roman(mut n: u32) -> String {
    const DIGITS: [(u32, &str); 13] = [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut out = String::new();
    for (value, digits) in DIGITS {
        while n >= value {
            out.push_str(digits);
            n -= value;
        }
    }
    out
}

#[cfg(test)]
pub(super) mod tests {
    use super::{Block, is_document, number, read_document};
    use std::io::Write as _;
    use std::path::{Path, PathBuf};

    /// A ZIP container with the given parts.
    pub(crate) fn package(dir: &Path, name: &str, parts: &[(&str, &str)]) -> PathBuf {
        let path = dir.join(name);
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for (part, content) in parts {
            zip.start_file(*part, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    pub(crate) fn item(level: u8, label: &str, text: &str) -> Block {
        Block::ListItem { level, label: label.into(), text: text.into() }
    }

    #[test]
    fn endings_and_numbers() {
        assert!(is_document(Path::new("a/Vorlage.DOTX")) && is_document(Path::new("x.ods")));
        assert!(!is_document(Path::new("a.doc")) && !is_document(Path::new("a.zip")));
        assert_eq!(
            (number(28, "lowerLetter"), number(14, "upperRoman"), number(3, "decimalZero")),
            ("bb".into(), "XIV".into(), "03".into())
        );
    }

    /// A file that is no ZIP is an error, not a panic.
    #[test]
    fn broken_files() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["kaputt.docx", "kaputt.xlsx", "kaputt.odp"] {
            let broken = dir.path().join(name);
            std::fs::write(&broken, "kein zip").unwrap();
            assert!(read_document(&broken, 1000).is_err(), "{name}");
        }
        let empty = package(dir.path(), "leer.pptx", &[("x.txt", "")]);
        assert_eq!(read_document(&empty, 1000).map(|d| d.blocks).unwrap_or_default(), []);
    }
}
