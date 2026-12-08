//! OpenDocument (LibreOffice, …): text documents, spreadsheets and
//! presentations, all from `content.xml`: headings, paragraphs, lists with
//! their numbering, tables, and where sheets and slides begin. Spreadsheet
//! cells show the text the program wrote for them (already formatted).

use std::collections::HashMap;
use std::io;

use super::xml::{Event, Events, attr, local, unescape};
use super::{Block, Collector, Package, missing, number};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Text,
    Sheets,
    Slides,
}

/// Elements whose content is not shown: notes, comments, tracked changes,
/// speaker notes, descriptions of drawings, declarations and styles.
const SKIPPED: &[&str] = &[
    "text:note",
    "office:annotation",
    "text:tracked-changes",
    "presentation:notes",
    "svg:title",
    "svg:desc",
    "office:forms",
    "office:automatic-styles",
    "office:font-face-decls",
    "office:scripts",
    "text:sequence-decls",
    "text:variable-decls",
    "text:user-field-decls",
    "table:named-expressions",
];

pub(super) fn read(package: &mut Package, kind: Kind, out: &mut Collector) -> io::Result<()> {
    let content = package.part("content.xml").ok_or_else(|| missing("content.xml"))?;
    let mut lists = ListStyles::default();
    lists.parse(&content);
    if let Some(styles) = package.part("styles.xml") {
        lists.parse(&styles);
    }
    Writer {
        kind,
        lists,
        out,
        paragraphs: Vec::new(),
        open_lists: Vec::new(),
        repeats: Vec::new(),
        slides: 0,
        slide: None,
        title: String::new(),
        title_depth: None,
    }
    .run(&content);
    Ok(())
}

// ----------------------------------------------------------------------------
// List styles: bullets or numbers ("1.", "a)", "IV.") per level.

struct Level {
    numbered: bool,
    /// "1", "a", "A", "i", "I", or empty for no number.
    format: String,
    prefix: String,
    suffix: String,
    start: u32,
}

/// By list style name and level (from 1).
#[derive(Default)]
struct ListStyles(HashMap<(String, u8), Level>);

impl ListStyles {
    fn parse(&mut self, xml: &str) {
        let mut current: Option<String> = None;
        for event in Events::new(xml) {
            match event {
                Event::Start { name, attrs, empty } => match local(name) {
                    "list-style" if !empty => current = attr(attrs, "name").map(unescape),
                    kind @ ("list-level-style-number" | "list-level-style-bullet" | "list-level-style-image") => {
                        let (Some(style), Some(level)) = (current.as_ref(), attr(attrs, "level").and_then(|l| l.parse().ok()))
                        else {
                            continue;
                        };
                        let text = |key: &str| attr(attrs, key).map(unescape).unwrap_or_default();
                        self.0.entry((style.clone(), level)).or_insert(Level {
                            numbered: kind == "list-level-style-number",
                            format: text("num-format"),
                            prefix: text("num-prefix"),
                            suffix: text("num-suffix"),
                            start: attr(attrs, "start-value").and_then(|v| v.parse().ok()).unwrap_or(1),
                        });
                    }
                    _ => {}
                },
                Event::End(name) if local(name) == "list-style" => current = None,
                _ => {}
            }
        }
    }

    /// The label of the `item`-th item (from 1) at `level` (from 0).
    fn label(&self, style: Option<&str>, level: u8, item: u32) -> String {
        let Some(level) = style.and_then(|style| self.0.get(&(style.to_string(), level + 1))) else { return "•".into() };
        if !level.numbered {
            return "•".into();
        }
        let format = match level.format.as_str() {
            "" => return format!("{}{}", level.prefix, level.suffix).trim().to_string(),
            "a" => "lowerLetter",
            "A" => "upperLetter",
            "i" => "lowerRoman",
            "I" => "upperRoman",
            _ => "decimal",
        };
        format!("{}{}{}", level.prefix, number(level.start + item - 1, format), level.suffix)
    }
}

// ----------------------------------------------------------------------------
// The content.

#[derive(Default)]
struct Paragraph {
    text: String,
    /// The outline level of a heading.
    heading: Option<u8>,
}

struct List {
    style: Option<String>,
    /// Items so far.
    items: u32,
    /// The next paragraph begins an item: it gets the label.
    label_pending: bool,
}

struct Writer<'a> {
    kind: Kind,
    lists: ListStyles,
    out: &'a mut Collector,
    /// Paragraphs being read (frames put paragraphs inside paragraphs).
    paragraphs: Vec<Paragraph>,
    open_lists: Vec<List>,
    /// For each table row and cell being read: how often it repeats.
    repeats: Vec<usize>,
    slides: usize,
    /// Where the current slide's [`Block::Slide`] is, to fill in the title.
    slide: Option<usize>,
    title: String,
    /// Inside a slide's title frame: the depth it began at.
    title_depth: Option<usize>,
}

impl Writer<'_> {
    fn run(mut self, xml: &str) {
        // Qualified names of the open elements.
        let mut open: Vec<&str> = Vec::new();
        // Inside a skipped element: the depth it began at.
        let mut skipping: Option<usize> = None;
        for event in Events::new(xml) {
            if self.out.full {
                break;
            }
            match event {
                Event::Start { name, attrs, empty } => {
                    let skip = SKIPPED.contains(&name) || name.ends_with("-source");
                    if skipping.is_none() && !skip {
                        let depth = open.len() + 1;
                        self.start(local(name), attrs, empty, depth);
                        if empty {
                            self.end(local(name), depth);
                        }
                    }
                    if !empty {
                        open.push(name);
                        if skipping.is_none() && skip {
                            skipping = Some(open.len());
                        }
                    }
                }
                Event::End(name) => {
                    let depth = open.len();
                    open.pop();
                    if skipping == Some(depth) {
                        skipping = None;
                    } else if skipping.is_none() {
                        self.end(local(name), depth);
                    }
                }
                Event::Text(text) | Event::Raw(text) => {
                    if skipping.is_none()
                        && let Some(paragraph) = self.paragraphs.last_mut()
                    {
                        let text = if matches!(event, Event::Raw(_)) { text.to_string() } else { unescape(text) };
                        collapsed_into(&mut paragraph.text, &text);
                    }
                }
            }
        }
        self.finish_slide();
    }

    fn start(&mut self, name: &str, attrs: &str, empty: bool, depth: usize) {
        match name {
            "p" => self.paragraphs.push(Paragraph::default()),
            "h" => self.paragraphs.push(Paragraph {
                text: String::new(),
                heading: Some(attr(attrs, "outline-level").and_then(|l| l.parse().ok()).unwrap_or(1)),
            }),
            "s" => {
                let count = attr(attrs, "c").and_then(|c| c.parse().ok()).unwrap_or(1usize).min(100);
                self.push_text(&" ".repeat(count));
            }
            "tab" => self.push_text("\t"),
            "line-break" => self.push_text("\n"),
            "list" => {
                // Lists inside lists take the outer one's style unless they name their own.
                let style = attr(attrs, "style-name").map(unescape).or_else(|| self.open_lists.last().and_then(|l| l.style.clone()));
                self.open_lists.push(List { style, items: 0, label_pending: false });
            }
            "list-item" => {
                if let Some(list) = self.open_lists.last_mut() {
                    list.items += 1;
                    list.label_pending = true;
                }
            }
            "table" => {
                if self.kind == Kind::Sheets && self.out.tables.is_empty() && !self.out.in_cell() {
                    self.out.add(Block::Sheet(attr(attrs, "name").map(unescape).unwrap_or_default()));
                }
                self.out.table_start();
            }
            "table-row" => {
                self.repeats.push(repeat(attrs, "number-rows-repeated"));
                self.out.row_start();
            }
            "table-cell" | "covered-table-cell" => {
                self.repeats.push(repeat(attrs, "number-columns-repeated"));
                self.out.cell_start();
            }
            "page" if self.kind == Kind::Slides => {
                self.finish_slide();
                self.slides += 1;
                let at = self.out.blocks.len();
                self.out.add(Block::Slide { number: self.slides, title: None });
                self.slide = (self.out.blocks.len() > at).then_some(at);
            }
            "frame" if !empty && self.title_depth.is_none() && attr(attrs, "class") == Some("title") => {
                self.title_depth = Some(depth);
            }
            _ => {}
        }
    }

    fn end(&mut self, name: &str, depth: usize) {
        match name {
            "p" | "h" => {
                if let Some(paragraph) = self.paragraphs.pop() {
                    self.paragraph(paragraph);
                }
            }
            "list" => {
                self.open_lists.pop();
            }
            "table-cell" | "covered-table-cell" => {
                let repeat = self.repeats.pop().unwrap_or(1);
                self.out.cell_end(repeat);
            }
            "table-row" => {
                let repeat = self.repeats.pop().unwrap_or(1);
                self.out.row_end(repeat);
            }
            "table" => self.out.table_end(),
            "page" if self.kind == Kind::Slides => self.finish_slide(),
            "frame" if self.title_depth == Some(depth) => self.title_depth = None,
            _ => {}
        }
    }

    fn push_text(&mut self, text: &str) {
        if let Some(paragraph) = self.paragraphs.last_mut() {
            paragraph.text.push_str(text);
        }
    }

    fn paragraph(&mut self, paragraph: Paragraph) {
        let text = paragraph.text.trim();
        if text.is_empty() {
            return;
        }
        if self.title_depth.is_some() && !self.out.in_cell() {
            if !self.title.is_empty() {
                self.title.push(' ');
            }
            self.title.extend(text.chars().map(|c| if c == '\n' || c == '\t' { ' ' } else { c }));
            return;
        }
        let level = self.open_lists.len().saturating_sub(1).min(8) as u8;
        let block = match (paragraph.heading, self.open_lists.last_mut()) {
            (Some(level), _) => Block::Heading { level: level.clamp(1, 6), text: text.into() },
            (None, Some(list)) => {
                let label = if list.label_pending {
                    list.label_pending = false;
                    self.lists.label(list.style.as_deref(), level, list.items)
                } else {
                    String::new()
                };
                Block::ListItem { level, label, text: text.into() }
            }
            (None, None) => Block::Paragraph(text.into()),
        };
        self.out.add(block);
    }

    /// Puts the title into the slide's block, once the slide is read.
    fn finish_slide(&mut self) {
        let title = std::mem::take(&mut self.title);
        if let Some(at) = self.slide.take()
            && !title.trim().is_empty()
            && let Some(Block::Slide { title: slot, .. }) = self.out.blocks.get_mut(at)
        {
            *slot = Some(title.trim().to_string());
        }
    }
}

fn repeat(attrs: &str, key: &str) -> usize {
    attr(attrs, key).and_then(|n| n.parse().ok()).unwrap_or(1)
}

/// Appends text the way OpenDocument shows it: runs of white space as one
/// space (spaces, tabs and breaks of their own are elements).
fn collapsed_into(out: &mut String, text: &str) {
    for c in text.chars() {
        if matches!(c, ' ' | '\t' | '\n' | '\r') {
            if !out.is_empty() && !out.ends_with([' ', '\t', '\n']) {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::read_document;
    use super::super::tests::{item, package};
    use super::Block::{Heading, Paragraph, Sheet, Slide, Table};

    const NS: &str = r#"xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:presentation="urn:oasis:names:tc:opendocument:xmlns:presentation:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0""#;

    fn document(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
        let content = format!(r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content {NS}>{body}</office:document-content>"#);
        package(dir, name, &[("mimetype", "application/vnd.oasis.opendocument"), ("content.xml", &content)])
    }

    fn rows(rows: &[&[&str]]) -> Vec<Vec<String>> {
        rows.iter().map(|row| row.iter().map(|c| c.to_string()).collect()).collect()
    }

    /// Headings, white space, spaces, tabs and breaks; notes and comments
    /// left out; numbered and nested lists; tables with repeated cells.
    #[test]
    fn reads_text_documents() {
        let dir = tempfile::tempdir().unwrap();
        let file = document(
            dir.path(),
            "Brief.odt",
            r#"<office:automatic-styles>
<text:list-style style:name="L1"><text:list-level-style-number text:level="1" style:num-suffix="." style:num-format="1"/><text:list-level-style-bullet text:level="2" text:bullet-char="●"/></text:list-style>
</office:automatic-styles>
<office:body><office:text>
<text:sequence-decls><text:sequence-decl text:display-outline-level="0" text:name="Abbildung"/></text:sequence-decls>
<text:h text:style-name="H1" text:outline-level="2">Kapitel <text:span>eins</text:span></text:h>
<text:p text:style-name="P1">Zwei<text:s text:c="2"/>Leerzeichen,<text:tab/>Tab
   und   Umbruch<text:line-break/>neue Zeile<text:note text:note-class="footnote"><text:note-citation>1</text:note-citation><text:note-body><text:p>Fußnote</text:p></text:note-body></text:note><office:annotation><text:p>Kommentar</text:p></office:annotation></text:p>
<text:list text:style-name="L1">
  <text:list-item><text:p>Erstens</text:p></text:list-item>
  <text:list-item><text:p>Zweitens</text:p><text:p>weiter</text:p><text:list><text:list-item><text:p>Unterpunkt</text:p></text:list-item></text:list></text:list-item>
</text:list>
<table:table table:name="Tabelle1"><table:table-column table:number-columns-repeated="2"/>
<table:table-row><table:table-cell><text:p>A</text:p></table:table-cell><table:table-cell><text:p>B</text:p></table:table-cell></table:table-row>
<table:table-row><table:table-cell table:number-columns-repeated="2"><text:p>x</text:p></table:table-cell></table:table-row>
</table:table>
<text:p/><text:p>Ende &amp; aus</text:p>
</office:text></office:body>"#,
        );
        assert_eq!(
            read_document(&file, 1 << 20).unwrap().blocks,
            [
                Heading { level: 2, text: "Kapitel eins".into() },
                Paragraph("Zwei  Leerzeichen,\tTab und Umbruch\nneue Zeile".into()),
                item(0, "1.", "Erstens"),
                item(0, "2.", "Zweitens"),
                item(0, "", "weiter"),
                item(1, "•", "Unterpunkt"),
                Table(rows(&[&["A", "B"], &["x", "x"]])),
                Paragraph("Ende & aus".into()),
            ]
        );
    }

    /// Each sheet with its name; repeated rows and cells, the endless empty
    /// ones at the end left out; comments left out.
    #[test]
    fn reads_spreadsheets() {
        let dir = tempfile::tempdir().unwrap();
        let file = document(
            dir.path(),
            "Zahlen.ods",
            r#"<office:body><office:spreadsheet>
<table:table table:name="Umsatz &amp; Kosten"><table:table-column table:number-columns-repeated="3"/>
<table:table-row><table:table-cell office:value-type="string"><text:p>Monat</text:p></table:table-cell><table:table-cell><text:p>Betrag</text:p></table:table-cell><table:table-cell table:number-columns-repeated="1022"/></table:table-row>
<table:table-row table:number-rows-repeated="2"><table:table-cell><text:p>Jan</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="3.5"><office:annotation><text:p>Notiz</text:p></office:annotation><text:p>3,50 €</text:p></table:table-cell><table:table-cell table:number-columns-repeated="1022"/></table:table-row>
<table:table-row table:number-rows-repeated="1048573"><table:table-cell table:number-columns-repeated="1024"/></table:table-row>
</table:table>
<table:table table:name="Leer"><table:table-row><table:table-cell/></table:table-row></table:table>
</office:spreadsheet></office:body>"#,
        );
        assert_eq!(
            read_document(&file, 1 << 20).unwrap().blocks,
            [
                Sheet("Umsatz & Kosten".into()),
                Table(rows(&[&["Monat", "Betrag"], &["Jan", "3,50 €"], &["Jan", "3,50 €"]])),
                Sheet("Leer".into()),
            ]
        );
    }

    /// Tables in cells of tables, with repeated rows and cells: a few KB
    /// that would come to many GB of text, level by level. The limit holds
    /// while they are read.
    #[test]
    fn nested_repeated_tables_stay_within_the_limit() {
        fn nest(level: usize) -> String {
            if level == 0 {
                return format!("<text:p>{}</text:p>", "x".repeat(1000));
            }
            format!(
                r#"<table:table><table:table-row table:number-rows-repeated="100"><table:table-cell table:number-columns-repeated="64">{}</table:table-cell></table:table-row></table:table>"#,
                nest(level - 1)
            )
        }
        let dir = tempfile::tempdir().unwrap();
        let file = document(dir.path(), "Bombe.odt", &format!("<office:body><office:text>{}</office:text></office:body>", nest(4)));
        assert!(std::fs::metadata(&file).unwrap().len() < 10_000);
        let limit = 256 * 1024;
        let read = read_document(&file, limit).unwrap();
        assert!(read.truncated);
        let Some(Table(rows)) = read.blocks.first() else { panic!("no table but {} blocks", read.blocks.len()) };
        let text: usize = rows.iter().flatten().map(String::len).sum();
        assert!((limit / 2..=limit).contains(&text), "{text} bytes");
        assert_eq!(read.blocks.len(), 1);
    }

    /// Slides with their titles; outlines as lists; speaker notes left out.
    #[test]
    fn reads_presentations() {
        let dir = tempfile::tempdir().unwrap();
        let file = document(
            dir.path(),
            "Vortrag.odp",
            r#"<office:body><office:presentation>
<draw:page draw:name="page1"><draw:frame presentation:class="title"><draw:text-box><text:p>Willkommen</text:p></draw:text-box></draw:frame>
<draw:frame presentation:class="outline"><draw:text-box><text:list text:style-name="L2"><text:list-item><text:p>Punkt A</text:p></text:list-item></text:list></draw:text-box></draw:frame>
<presentation:notes><draw:frame presentation:class="notes"><draw:text-box><text:p>Sprechernotiz</text:p></draw:text-box></draw:frame></presentation:notes></draw:page>
<draw:page draw:name="page2"><draw:custom-shape><text:p>Form</text:p></draw:custom-shape></draw:page>
</office:presentation></office:body>"#,
        );
        assert_eq!(
            read_document(&file, 1 << 20).unwrap().blocks,
            [
                Slide { number: 1, title: Some("Willkommen".into()) },
                item(0, "•", "Punkt A"),
                Slide { number: 2, title: None },
                Paragraph("Form".into()),
            ]
        );
    }
}
