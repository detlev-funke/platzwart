//! The text of Word documents (`.docx` and its kin), without Word: read
//! straight from the XML inside the ZIP container, for a preview.
//!
//! The result is a list of [`Block`]s: headings, paragraphs, list items
//! with their labels ("1.", "a)", "•"), tables. Deleted text (tracked
//! changes), hidden text, field codes and the fallback copies of text boxes
//! are left out; headers, footers, notes and comments too.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, Read as _};
use std::path::Path;

/// Endings of Word documents in the Office Open XML format.
const WORD: &[&str] = &["docx", "docm", "dotx", "dotm"];
/// A part (an XML file inside the container) is read up to this size.
const MAX_PART: u64 = 64 * 1024 * 1024;
/// Elements whose content is not part of the text as it is shown: the
/// fallback copy of text boxes, moved-away and deleted text, old formatting
/// of tracked changes.
const SKIPPED: &[&str] = &["Fallback", "moveFrom", "del", "pPrChange", "rPrChange", "sectPrChange", "tblPrChange"];

/// A piece of a document. Text may hold tabs and line breaks (`\n`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// Level 1 to 6.
    Heading { level: u8, text: String },
    Paragraph(String),
    /// `level` 0 is the outermost; `label` is "1.", "a)", "•" or empty.
    ListItem { level: u8, label: String, text: String },
    /// Rows of cells; the cells' paragraphs are joined by spaces.
    Table(Vec<Vec<String>>),
}

impl Block {
    fn len(&self) -> usize {
        match self {
            Block::Heading { text, .. } | Block::Paragraph(text) => text.len(),
            Block::ListItem { label, text, .. } => label.len() + text.len(),
            Block::Table(rows) => rows.iter().flatten().map(String::len).sum(),
        }
    }
}

/// What [`read_word`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    pub blocks: Vec<Block>,
    /// The document goes on beyond the limit.
    pub truncated: bool,
}

/// Whether the file is a Word document [`read_word`] can read (by its ending).
pub fn is_word(path: &Path) -> bool {
    path.extension().is_some_and(|ext| WORD.iter().any(|w| ext.eq_ignore_ascii_case(w)))
}

/// The Word document at `path`, up to about `limit` bytes of text.
pub fn read_word(path: &Path, limit: usize) -> io::Result<Document> {
    let mut zip = zip::ZipArchive::new(BufReader::new(File::open(path)?)).map_err(io::Error::other)?;
    // The package names its main part; the main part its styles and numbering.
    let main = relationships(&mut zip, "", "_rels/.rels")
        .into_iter()
        .find(|(kind, _)| kind == "officeDocument")
        .map(|(_, target)| target)
        .unwrap_or_else(|| "word/document.xml".into());
    let (folder, file) = main.rsplit_once('/').unwrap_or(("", &main));
    let related = relationships(&mut zip, folder, &format!("{folder}/_rels/{file}.rels"));
    let part_of = |kind: &str| related.iter().find(|(k, _)| k == kind).map(|(_, target)| target.clone());
    let styles = part_of("styles").and_then(|name| read_part(&mut zip, &name)).map(|xml| Styles::parse(&xml)).unwrap_or_default();
    let numbering =
        part_of("numbering").and_then(|name| read_part(&mut zip, &name)).map(|xml| Numbering::parse(&xml)).unwrap_or_default();
    let xml = read_part(&mut zip, &main).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no main document part"))?;
    Ok(Writer::new(&styles, numbering, limit).run(&xml))
}

/// A part of the package as text; `None` if it is missing or unreadable.
fn read_part<R: io::Read + io::Seek>(zip: &mut zip::ZipArchive<R>, name: &str) -> Option<String> {
    // Part names are case-insensitive.
    let index = zip.index_for_name(name).or_else(|| zip.file_names().position(|n| n.is_ok_and(|n| n.eq_ignore_ascii_case(name))))?;
    let entry = zip.by_index(index).ok()?;
    let mut bytes = Vec::new();
    entry.take(MAX_PART).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The relationships in the part `rels` as (kind, part name): the kind is
/// the last word of the type (`officeDocument`, `styles`, …), the target is
/// resolved against `folder`. External targets are left out.
fn relationships<R: io::Read + io::Seek>(zip: &mut zip::ZipArchive<R>, folder: &str, rels: &str) -> Vec<(String, String)> {
    let Some(xml) = read_part(zip, rels.trim_start_matches('/')) else { return Vec::new() };
    Events::new(&xml)
        .filter_map(|event| match event {
            Event::Start { name, attrs, .. } if local(name) == "Relationship" => {
                if attr(attrs, "TargetMode").is_some_and(|mode| mode.eq_ignore_ascii_case("External")) {
                    return None;
                }
                let kind = attr(attrs, "Type")?.rsplit('/').next()?.to_string();
                let target = resolve(folder, &unescape(attr(attrs, "Target")?));
                Some((kind, target))
            }
            _ => None,
        })
        .collect()
}

/// `target` relative to `folder` (or absolute, from the package root).
fn resolve(folder: &str, target: &str) -> String {
    let mut parts: Vec<&str> =
        if target.starts_with('/') { Vec::new() } else { folder.split('/').filter(|s| !s.is_empty()).collect() };
    for segment in target.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            segment => parts.push(segment),
        }
    }
    parts.join("/")
}

// ----------------------------------------------------------------------------
// A small XML reader: enough for well-formed Office XML, forgiving otherwise.

#[derive(Debug, PartialEq, Eq)]
enum Event<'a> {
    /// `<name attrs>`, or `<name attrs/>` when `empty`.
    Start { name: &'a str, attrs: &'a str, empty: bool },
    End(&'a str),
    /// Character data, still escaped.
    Text(&'a str),
    /// A CDATA section (not escaped).
    Raw(&'a str),
}

struct Events<'a> {
    xml: &'a str,
}

impl<'a> Events<'a> {
    fn new(xml: &'a str) -> Self {
        Self { xml }
    }

    /// Moves past `marker` (or to the end).
    fn skip_past(&mut self, marker: &str) {
        self.xml = self.xml.find(marker).map_or("", |at| &self.xml[at + marker.len()..]);
    }
}

impl<'a> Iterator for Events<'a> {
    type Item = Event<'a>;

    fn next(&mut self) -> Option<Event<'a>> {
        loop {
            let rest = self.xml;
            if rest.is_empty() {
                return None;
            }
            if !rest.starts_with('<') {
                let end = rest.find('<').unwrap_or(rest.len());
                self.xml = &rest[end..];
                return Some(Event::Text(&rest[..end]));
            }
            if rest.starts_with("<!--") {
                self.skip_past("-->");
                continue;
            }
            if let Some(data) = rest.strip_prefix("<![CDATA[") {
                let end = data.find("]]>").unwrap_or(data.len());
                self.skip_past("]]>");
                return Some(Event::Raw(&data[..end]));
            }
            if rest.starts_with("<?") || rest.starts_with("<!") {
                self.skip_past(">");
                continue;
            }
            // The tag ends at the first `>` outside quotes.
            let mut quote = None;
            let end = rest.bytes().enumerate().skip(1).find_map(|(i, b)| {
                match (quote, b) {
                    (Some(q), b) if b == q => quote = None,
                    (Some(_), _) => {}
                    (None, b'"' | b'\'') => quote = Some(b),
                    (None, b'>') => return Some(i),
                    _ => {}
                }
                None
            });
            let Some(end) = end else {
                // Cut off in the middle of a tag.
                self.xml = "";
                return None;
            };
            self.xml = &rest[end + 1..];
            let inner = &rest[1..end];
            if let Some(name) = inner.strip_prefix('/') {
                return Some(Event::End(name.trim()));
            }
            let (inner, empty) = match inner.strip_suffix('/') {
                Some(inner) => (inner, true),
                None => (inner, false),
            };
            let split = inner.find(|c: char| c.is_ascii_whitespace()).unwrap_or(inner.len());
            return Some(Event::Start { name: &inner[..split], attrs: &inner[split..], empty });
        }
    }
}

/// The name without its namespace prefix.
fn local(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

/// The (still escaped) value of the attribute with the local name `key`.
fn attr<'a>(attrs: &'a str, key: &str) -> Option<&'a str> {
    let mut rest = attrs;
    loop {
        rest = rest.trim_start();
        let eq = rest.find('=')?;
        let name = rest[..eq].trim();
        let after = rest[eq + 1..].trim_start();
        let quote = after.chars().next().filter(|&c| c == '"' || c == '\'')?;
        let close = after[1..].find(quote)? + 1;
        if local(name) == key {
            return Some(&after[1..close]);
        }
        rest = &after[close + 1..];
    }
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    unescape_into(&mut out, text);
    out
}

/// Appends `text` with the predefined entities and character references resolved.
fn unescape_into(out: &mut String, text: &str) {
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let semi = rest.as_bytes().iter().take(12).position(|&b| b == b';');
        let resolved = semi.and_then(|semi| {
            let c = match &rest[1..semi] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                entity => {
                    let number = entity.strip_prefix('#')?;
                    let code = match number.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => number.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((c, semi))
        });
        match resolved {
            Some((c, semi)) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
}

/// An attribute that switches something on: present and not "0"/"false"/"off".
fn switched_on(attrs: &str) -> bool {
    !matches!(attr(attrs, "val"), Some("0" | "false" | "off"))
}

// ----------------------------------------------------------------------------
// Styles: which are headings (and of which level), which make list items.

#[derive(Default)]
struct Style {
    heading: Option<u8>,
    /// Numbering (id, level) the style gives its paragraphs.
    num: Option<String>,
    num_level: Option<u8>,
    based_on: Option<String>,
}

#[derive(Default)]
struct Styles(HashMap<String, Style>);

impl Styles {
    fn parse(xml: &str) -> Self {
        let mut styles = HashMap::new();
        let mut current: Option<(String, Style)> = None;
        for event in Events::new(xml) {
            match event {
                Event::Start { name, attrs, empty } => {
                    let name = local(name);
                    if name == "style" && !empty {
                        current = attr(attrs, "styleId").map(|id| (unescape(id), Style::default()));
                        continue;
                    }
                    let Some((_, style)) = current.as_mut() else { continue };
                    let val = attr(attrs, "val");
                    match name {
                        "name" => {
                            let lower = val.unwrap_or_default().to_ascii_lowercase();
                            if lower == "title" {
                                style.heading = style.heading.or(Some(1));
                            } else if let Some(level) = lower.strip_prefix("heading ").and_then(|n| n.parse::<u8>().ok()) {
                                style.heading = Some(level);
                            }
                        }
                        "outlineLvl" => {
                            if let Some(level) = val.and_then(|v| v.parse::<u8>().ok()).filter(|&l| l < 9) {
                                style.heading = Some(level + 1);
                            }
                        }
                        "basedOn" => style.based_on = val.map(unescape),
                        "numId" => style.num = val.map(str::to_string),
                        "ilvl" => style.num_level = val.and_then(|v| v.parse().ok()),
                        _ => {}
                    }
                }
                Event::End(name) if local(name) == "style" => {
                    if let Some((id, style)) = current.take() {
                        styles.insert(id, style);
                    }
                }
                _ => {}
            }
        }
        Self(styles)
    }

    /// The first value `get` finds along the style and the ones it is based on.
    fn find<T>(&self, id: &str, get: impl Fn(&Style) -> Option<T>) -> Option<T> {
        let mut id = id;
        for _ in 0..16 {
            let style = self.0.get(id)?;
            if let Some(value) = get(style) {
                return Some(value);
            }
            id = style.based_on.as_deref()?;
        }
        None
    }
}

// ----------------------------------------------------------------------------
// Numbering: how list items are numbered ("1.", "a)", "IV.", bullets).

#[derive(Clone)]
struct Level {
    format: String,
    /// The label, with `%1` … `%9` for the counters of the levels.
    text: String,
    start: u32,
}

impl Default for Level {
    fn default() -> Self {
        Self { format: "decimal".into(), text: String::new(), start: 1 }
    }
}

#[derive(Default)]
struct Numbering {
    /// Numbering id → abstract numbering id.
    nums: HashMap<String, String>,
    /// (Abstract numbering id, level) → level.
    levels: HashMap<(String, u8), Level>,
    /// Numbering id → counters of its levels.
    counters: HashMap<String, [u32; 9]>,
}

impl Numbering {
    fn parse(xml: &str) -> Self {
        let mut numbering = Self::default();
        let mut abstract_id: Option<String> = None;
        let mut level: Option<(u8, Level)> = None;
        let mut num: Option<String> = None;
        for event in Events::new(xml) {
            match event {
                Event::Start { name, attrs, empty } => {
                    let val = attr(attrs, "val");
                    match local(name) {
                        "abstractNum" if !empty => abstract_id = attr(attrs, "abstractNumId").map(str::to_string),
                        "lvl" if !empty && abstract_id.is_some() => {
                            level = attr(attrs, "ilvl").and_then(|l| l.parse().ok()).map(|l| (l, Level::default()));
                        }
                        "start" => {
                            if let (Some((_, level)), Some(start)) = (level.as_mut(), val.and_then(|v| v.parse().ok())) {
                                level.start = start;
                            }
                        }
                        "numFmt" => {
                            if let (Some((_, level)), Some(format)) = (level.as_mut(), val) {
                                level.format = format.to_string();
                            }
                        }
                        "lvlText" => {
                            if let (Some((_, level)), Some(text)) = (level.as_mut(), val) {
                                level.text = unescape(text);
                            }
                        }
                        "num" if !empty => num = attr(attrs, "numId").map(str::to_string),
                        "abstractNumId" => {
                            if let (Some(num), Some(id)) = (num.as_ref(), val) {
                                numbering.nums.insert(num.clone(), id.to_string());
                            }
                        }
                        _ => {}
                    }
                }
                Event::End(name) => match local(name) {
                    "lvl" => {
                        if let (Some(id), Some((ix, level))) = (abstract_id.as_ref(), level.take()) {
                            numbering.levels.insert((id.clone(), ix), level);
                        }
                    }
                    "abstractNum" => abstract_id = None,
                    "num" => num = None,
                    _ => {}
                },
                _ => {}
            }
        }
        numbering
    }

    /// Counts the next item of list `num` at `level` and returns its label
    /// ("3.", "b)", "•" for bullets).
    fn next_label(&mut self, num: &str, level: u8) -> String {
        let level = level.min(8);
        let abstract_id = self.nums.get(num).cloned().unwrap_or_default();
        let level_of = |ix: u8| self.levels.get(&(abstract_id.clone(), ix)).cloned().unwrap_or_default();
        let current = level_of(level);
        let counters = self.counters.entry(num.to_string()).or_insert([0; 9]);
        let ix = usize::from(level);
        counters[ix] = if counters[ix] == 0 { current.start } else { counters[ix] + 1 };
        counters[ix + 1..].iter_mut().for_each(|c| *c = 0);
        let counters = *counters;
        match current.format.as_str() {
            "bullet" => return "•".into(),
            "none" => return String::new(),
            _ => {}
        }
        if current.text.is_empty() {
            return format!("{}.", counters[ix]);
        }
        let mut label = current.text.clone();
        for n in (1..=9u8).rev() {
            let placeholder = format!("%{n}");
            if label.contains(&placeholder) {
                let of = level_of(n - 1);
                let count = match counters[usize::from(n - 1)] {
                    0 => of.start,
                    count => count,
                };
                label = label.replace(&placeholder, &number(count, &of.format));
            }
        }
        label
    }
}

/// `n` written in a Word number format.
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

// ----------------------------------------------------------------------------
// The document itself.

#[derive(Default)]
struct Paragraph {
    text: String,
    style: Option<String>,
    /// An outline level set on the paragraph itself (0 = heading 1).
    outline: Option<u8>,
    num: Option<String>,
    num_level: Option<u8>,
}

struct Writer<'s> {
    styles: &'s Styles,
    numbering: Numbering,
    limit: usize,
    /// Bytes of text in `blocks`.
    size: usize,
    blocks: Vec<Block>,
    truncated: bool,
    /// Paragraphs being read (text boxes put paragraphs inside paragraphs).
    paragraphs: Vec<Paragraph>,
    /// Tables being read, with their rows so far.
    tables: Vec<Vec<Vec<String>>>,
    /// Table rows being read, with their cells so far.
    rows: Vec<Vec<String>>,
    /// Table cells being read.
    cells: Vec<String>,
    /// For each run being read: whether it is hidden.
    runs: Vec<bool>,
}

impl<'s> Writer<'s> {
    fn new(styles: &'s Styles, numbering: Numbering, limit: usize) -> Self {
        Self {
            styles,
            numbering,
            limit,
            size: 0,
            blocks: Vec::new(),
            truncated: false,
            paragraphs: Vec::new(),
            tables: Vec::new(),
            rows: Vec::new(),
            cells: Vec::new(),
            runs: Vec::new(),
        }
    }

    fn run(mut self, xml: &str) -> Document {
        // Local names of the open elements.
        let mut open: Vec<&str> = Vec::new();
        // While inside a skipped element: the depth it was opened at.
        let mut skipping: Option<usize> = None;
        for event in Events::new(xml) {
            if self.truncated {
                break;
            }
            match event {
                Event::Start { name, attrs, empty } => {
                    let name = local(name);
                    let parent = open.last().copied().unwrap_or_default();
                    if skipping.is_none() {
                        self.start(name, attrs, empty, parent);
                    }
                    if !empty {
                        open.push(name);
                        if skipping.is_none() && SKIPPED.contains(&name) {
                            skipping = Some(open.len());
                        }
                    }
                }
                Event::End(name) => {
                    if skipping == Some(open.len()) {
                        skipping = None;
                    }
                    open.pop();
                    if skipping.is_none() {
                        self.end(local(name));
                    }
                }
                Event::Text(text) | Event::Raw(text) => {
                    let in_text = matches!(open.last(), Some(&"t"));
                    let hidden = self.runs.last().copied().unwrap_or(false);
                    if skipping.is_none()
                        && in_text
                        && !hidden
                        && let Some(paragraph) = self.paragraphs.last_mut()
                    {
                        if matches!(event, Event::Raw(_)) {
                            paragraph.text.push_str(text);
                        } else {
                            unescape_into(&mut paragraph.text, text);
                        }
                    }
                }
            }
        }
        Document { blocks: self.blocks, truncated: self.truncated }
    }

    fn start(&mut self, name: &str, attrs: &str, empty: bool, parent: &str) {
        let val = attr(attrs, "val");
        match name {
            "p" if !empty => self.paragraphs.push(Paragraph::default()),
            "r" if !empty => self.runs.push(false),
            "tbl" if !empty => self.tables.push(Vec::new()),
            "tr" if !empty => self.rows.push(Vec::new()),
            "tc" if !empty => self.cells.push(String::new()),
            "vanish" if parent == "rPr" && switched_on(attrs) => {
                if let Some(hidden) = self.runs.last_mut() {
                    *hidden = true;
                }
            }
            "tab" | "ptab" if parent == "r" => self.push_char('\t'),
            "br" | "cr" if parent == "r" => self.push_char('\n'),
            "noBreakHyphen" if parent == "r" => self.push_char('-'),
            _ => {
                let Some(paragraph) = self.paragraphs.last_mut() else { return };
                match (name, parent) {
                    ("pStyle", "pPr") => paragraph.style = val.map(unescape),
                    ("outlineLvl", "pPr") => paragraph.outline = val.and_then(|v| v.parse().ok()),
                    ("numId", "numPr") => paragraph.num = val.map(str::to_string),
                    ("ilvl", "numPr") => paragraph.num_level = val.and_then(|v| v.parse().ok()),
                    _ => {}
                }
            }
        }
    }

    fn end(&mut self, name: &str) {
        match name {
            "p" => {
                if let Some(paragraph) = self.paragraphs.pop() {
                    self.paragraph(paragraph);
                }
            }
            "r" => {
                self.runs.pop();
            }
            "tc" => {
                if let (Some(cell), Some(row)) = (self.cells.pop(), self.rows.last_mut()) {
                    row.push(cell);
                }
            }
            "tr" => {
                if let (Some(row), Some(table)) = (self.rows.pop(), self.tables.last_mut())
                    && row.iter().any(|cell| !cell.is_empty())
                {
                    table.push(row);
                }
            }
            "tbl" => {
                if let Some(table) = self.tables.pop().filter(|rows| !rows.is_empty()) {
                    self.add(Block::Table(table));
                }
            }
            _ => {}
        }
    }

    fn push_char(&mut self, c: char) {
        let hidden = self.runs.last().copied().unwrap_or(false);
        if let Some(paragraph) = self.paragraphs.last_mut().filter(|_| !hidden) {
            paragraph.text.push(c);
        }
    }

    fn paragraph(&mut self, paragraph: Paragraph) {
        let text = paragraph.text.trim();
        if text.is_empty() {
            return;
        }
        let style = paragraph.style.as_deref();
        let heading = paragraph
            .outline
            .filter(|&level| level < 9)
            .map(|level| level + 1)
            .or_else(|| style.and_then(|s| self.styles.find(s, |style| style.heading)));
        let num = paragraph.num.or_else(|| style.and_then(|s| self.styles.find(s, |style| style.num.clone())));
        let num = num.filter(|n| n != "0");
        let num_level = paragraph.num_level.or_else(|| style.and_then(|s| self.styles.find(s, |style| style.num_level)));
        let num_level = num_level.unwrap_or(0).min(8);
        let block = match (heading, num) {
            (Some(level), num) => {
                // Numbered headings ("2.1 Aufbau") keep their number.
                let label = num.map(|n| self.numbering.next_label(&n, num_level)).filter(|l| !l.is_empty() && l != "•");
                let text = match label {
                    Some(label) => format!("{label} {text}"),
                    None => text.to_string(),
                };
                Block::Heading { level: level.clamp(1, 6), text }
            }
            (None, Some(num)) => {
                Block::ListItem { level: num_level, label: self.numbering.next_label(&num, num_level), text: text.into() }
            }
            (None, None) => Block::Paragraph(text.into()),
        };
        self.add(block);
    }

    /// Adds a block to the document, or, inside a table cell, its text to the cell.
    fn add(&mut self, block: Block) {
        if let Some(cell) = self.cells.last_mut() {
            let text = match block {
                Block::Heading { text, .. } | Block::Paragraph(text) => text,
                Block::ListItem { label, text, .. } if !label.is_empty() => format!("{label} {text}"),
                Block::ListItem { text, .. } => text,
                Block::Table(rows) => rows.iter().flatten().filter(|c| !c.is_empty()).cloned().collect::<Vec<_>>().join(" "),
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

#[cfg(test)]
mod tests {
    use super::Block::{Heading, ListItem, Paragraph, Table};
    use super::{Event, Events, attr, is_word, number, read_word, resolve, unescape};
    use std::io::Write as _;
    use std::path::Path;

    const NS: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006""#;

    /// A Word document with the given body, packed the way Word does:
    /// relationships, styles (German style ids) and numbering.
    fn docx(dir: &Path, body: &str) -> std::path::PathBuf {
        let path = dir.join("Bericht.docx");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        let mut part = |name: &str, content: &str| {
            zip.start_file(name, options).unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        };
        part("[Content_Types].xml", "<?xml version=\"1.0\"?><Types/>");
        part(
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
        );
        part(
            "word/_rels/document.xml.rels",
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering" Target="numbering.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/?a=1&amp;b=2" TargetMode="External"/></Relationships>"#,
        );
        part(
            "word/styles.xml",
            &format!(
                r#"<w:styles {NS}><w:latentStyles><w:lsdException w:name="heading 1"/></w:latentStyles>
<w:style w:type="paragraph" w:styleId="berschrift1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>
<w:style w:type="paragraph" w:styleId="Kapitel"><w:name w:val="Kapitel"/><w:basedOn w:val="berschrift1"/></w:style>
<w:style w:type="paragraph" w:styleId="Aufzhlung"><w:name w:val="List Bullet"/><w:pPr><w:numPr><w:numId w:val="2"/></w:numPr></w:pPr></w:style>
</w:styles>"#
            ),
        );
        part(
            "word/numbering.xml",
            &format!(
                r#"<w:numbering {NS}>
<w:abstractNum w:abstractNumId="0"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/></w:lvl><w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="lowerLetter"/><w:lvlText w:val="%1.%2)"/></w:lvl></w:abstractNum>
<w:abstractNum w:abstractNumId="1"><w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/><w:lvlText w:val="&#61623;"/></w:lvl></w:abstractNum>
<w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num><w:num w:numId="2"><w:abstractNumId w:val="1"/></w:num>
</w:numbering>"#
            ),
        );
        part(
            "word/document.xml",
            &format!(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document {NS}><w:body>{body}</w:body></w:document>"#),
        );
        zip.finish().unwrap();
        path
    }

    fn p(content: &str) -> String {
        format!("<w:p><w:r><w:t xml:space=\"preserve\">{content}</w:t></w:r></w:p>")
    }

    fn styled(style: &str, content: &str) -> String {
        format!("<w:p><w:pPr><w:pStyle w:val=\"{style}\"/></w:pPr><w:r><w:t>{content}</w:t></w:r></w:p>")
    }

    fn numbered(num: u32, level: u32, content: &str) -> String {
        format!(
            "<w:p><w:pPr><w:numPr><w:ilvl w:val=\"{level}\"/><w:numId w:val=\"{num}\"/></w:numPr></w:pPr><w:r><w:t>{content}</w:t></w:r></w:p>"
        )
    }

    fn item(level: u8, label: &str, text: &str) -> super::Block {
        ListItem { level, label: label.into(), text: text.into() }
    }

    #[test]
    fn xml_pieces() {
        let events: Vec<_> = Events::new(r#"<?xml?><!-- x --><a b="1>2"/>t&amp;<![CDATA[<z>]]></a>"#).collect();
        assert_eq!(
            events,
            [
                Event::Start { name: "a", attrs: r#" b="1>2""#, empty: true },
                Event::Text("t&amp;"),
                Event::Raw("<z>"),
                Event::End("a")
            ]
        );
        assert_eq!(attr(r#" w:val="x" w:styleId='y'"#, "styleId"), Some("y"));
        assert_eq!(attr(r#" w:val="x""#, "styleId"), None);
        assert_eq!(unescape("a &lt;b&gt; &#228;&#x20AC; & c &bogus;"), "a <b> ä€ & c &bogus;");
        assert_eq!(resolve("word", "styles.xml"), "word/styles.xml");
        assert_eq!(resolve("word", "/customXml/item1.xml"), "customXml/item1.xml");
        assert_eq!(resolve("word/sub", "../media/a.png"), "word/media/a.png");
        assert_eq!(
            (number(28, "lowerLetter"), number(14, "upperRoman"), number(3, "decimalZero")),
            ("bb".into(), "XIV".into(), "03".into())
        );
        assert!(is_word(Path::new("a/Vorlage.DOTX")) && !is_word(Path::new("a.doc")));
    }

    /// Headings (by style, also inherited), numbered and bulleted lists,
    /// tables, tabs and breaks; deleted, hidden and fallback text left out.
    #[test]
    fn reads_word_documents() {
        let dir = tempfile::tempdir().unwrap();
        let body = [
            styled("berschrift1", "Einleitung"),
            p("Erster Absatz mit &lt;Zeichen&gt; &amp; Umlauten: äöü."),
            "<w:p/><w:p><w:r><w:t></w:t></w:r></w:p>".into(),
            "<w:p><w:pPr><w:tabs><w:tab w:val=\"left\" w:pos=\"720\"/></w:tabs></w:pPr><w:r><w:t>Spalte</w:t></w:r><w:r><w:tab/><w:t>danach</w:t><w:br/><w:t>neue Zeile</w:t></w:r></w:p>".into(),
            numbered(1, 0, "Eins"),
            numbered(1, 1, "Unterpunkt"),
            numbered(1, 1, "Noch einer"),
            numbered(1, 0, "Zwei"),
            styled("Aufzhlung", "Punkt"),
            styled("Kapitel", "Geerbte Überschrift"),
            "<w:tbl><w:tblPr/><w:tr><w:tc><w:p><w:r><w:t>A1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B1</w:t></w:r></w:p><w:p><w:r><w:t>zwei</w:t></w:r></w:p></w:tc></w:tr><w:tr><w:tc><w:p><w:r><w:t>A2</w:t></w:r></w:p></w:tc><w:tc><w:p/></w:tc></w:tr><w:tr><w:tc><w:p/></w:tc></w:tr></w:tbl>".into(),
            "<w:p><w:r><w:t xml:space=\"preserve\">Sichtbar </w:t></w:r><w:del w:id=\"1\"><w:r><w:delText>gelöscht</w:delText></w:r></w:del><w:ins w:id=\"2\"><w:r><w:t>eingefügt</w:t></w:r></w:ins><w:r><w:rPr><w:vanish/></w:rPr><w:t>versteckt</w:t></w:r><w:r><w:fldChar w:fldCharType=\"begin\"/></w:r><w:r><w:instrText> PAGE </w:instrText></w:r><w:r><w:t>7</w:t></w:r></w:p>".into(),
            "<w:p><w:r><mc:AlternateContent><mc:Choice Requires=\"wps\"><w:drawing><w:txbxContent><w:p><w:r><w:t>Im Textfeld</w:t></w:r></w:p></w:txbxContent></w:drawing></mc:Choice><mc:Fallback><w:pict><w:txbxContent><w:p><w:r><w:t>Im Textfeld</w:t></w:r></w:p></w:txbxContent></w:pict></mc:Fallback></mc:AlternateContent></w:r><w:r><w:t>Ende</w:t></w:r></w:p>".into(),
        ]
        .concat();
        let file = docx(dir.path(), &format!("{body}<w:sectPr><w:pgSz w:w=\"11906\"/></w:sectPr>"));
        let read = read_word(&file, 1 << 20).unwrap();
        assert!(!read.truncated);
        assert_eq!(
            read.blocks,
            [
                Heading { level: 1, text: "Einleitung".into() },
                Paragraph("Erster Absatz mit <Zeichen> & Umlauten: äöü.".into()),
                Paragraph("Spalte\tdanach\nneue Zeile".into()),
                item(0, "1.", "Eins"),
                item(1, "1.a)", "Unterpunkt"),
                item(1, "1.b)", "Noch einer"),
                item(0, "2.", "Zwei"),
                item(0, "•", "Punkt"),
                Heading { level: 1, text: "Geerbte Überschrift".into() },
                Table(vec![vec!["A1".into(), "B1 zwei".into()], vec!["A2".into(), String::new()]]),
                Paragraph("Sichtbar eingefügt7".into()),
                Paragraph("Im Textfeld".into()),
                Paragraph("Ende".into()),
            ]
        );

        let cut = read_word(&file, 20).unwrap();
        assert!(cut.truncated);
        assert_eq!(cut.blocks.len(), 2);
    }

    /// Without relationships the usual part names are used; a file that is
    /// no ZIP is an error, not a panic.
    #[test]
    fn plain_and_broken_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("schlicht.docx");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        zip.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(format!("<w:document {NS}><w:body>{}</w:body></w:document>", p("Nur Text")).as_bytes()).unwrap();
        zip.finish().unwrap();
        assert_eq!(read_word(&path, 1000).unwrap().blocks, [Paragraph("Nur Text".into())]);

        let broken = dir.path().join("kaputt.docx");
        std::fs::write(&broken, "kein zip").unwrap();
        assert!(read_word(&broken, 1000).is_err());
    }
}
