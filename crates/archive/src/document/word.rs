//! Word documents (Office Open XML): `word/document.xml` with its styles
//! (which paragraphs are headings or list items) and numbering (the labels).

use std::collections::HashMap;
use std::io;

use super::xml::{Event, Events, attr, local, switched_on, unescape, unescape_into};
use super::{Block, Collector, Package, missing, number};

/// Elements whose content is not part of the text as it is shown: the
/// fallback copy of text boxes, moved-away and deleted text, old formatting
/// of tracked changes.
const SKIPPED: &[&str] = &["Fallback", "moveFrom", "del", "pPrChange", "rPrChange", "sectPrChange", "tblPrChange"];

pub(super) fn read(package: &mut Package, out: &mut Collector) -> io::Result<()> {
    // The package names its main part; the main part its styles and numbering.
    let main = package.main_part("word/document.xml");
    let related = package.relationships(&main);
    let part_of = |kind: &str| related.iter().find(|r| r.kind == kind).map(|r| r.target.clone());
    let styles = part_of("styles").and_then(|name| package.part(&name)).map(|xml| Styles::parse(&xml)).unwrap_or_default();
    let numbering =
        part_of("numbering").and_then(|name| package.part(&name)).map(|xml| Numbering::parse(&xml)).unwrap_or_default();
    let xml = package.part(&main).ok_or_else(|| missing(&main))?;
    Writer { styles: &styles, numbering, out, paragraphs: Vec::new(), runs: Vec::new() }.run(&xml);
    Ok(())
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

struct Writer<'a> {
    styles: &'a Styles,
    numbering: Numbering,
    out: &'a mut Collector,
    /// Paragraphs being read (text boxes put paragraphs inside paragraphs).
    paragraphs: Vec<Paragraph>,
    /// For each run being read: whether it is hidden.
    runs: Vec<bool>,
}

impl Writer<'_> {
    fn run(mut self, xml: &str) {
        // Local names of the open elements.
        let mut open: Vec<&str> = Vec::new();
        // While inside a skipped element: the depth it was opened at.
        let mut skipping: Option<usize> = None;
        for event in Events::new(xml) {
            if self.out.truncated {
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
    }

    fn start(&mut self, name: &str, attrs: &str, empty: bool, parent: &str) {
        let val = attr(attrs, "val");
        match name {
            "p" if !empty => self.paragraphs.push(Paragraph::default()),
            "r" if !empty => self.runs.push(false),
            "tbl" if !empty => self.out.table_start(),
            "tr" if !empty => self.out.row_start(),
            "tc" if !empty => self.out.cell_start(),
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
            "tc" => self.out.cell_end(1),
            "tr" => self.out.row_end(1),
            "tbl" => self.out.table_end(),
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
        self.out.add(block);
    }
}


#[cfg(test)]
mod tests {
    use super::super::read_document;
    use super::super::tests::{item, package};
    use super::Block::{Heading, Paragraph, Table};
    use std::path::{Path, PathBuf};

    const NS: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006""#;

    /// A Word document with the given body, packed the way Word does:
    /// relationships, styles (German style ids) and numbering.
    fn docx(dir: &Path, body: &str) -> PathBuf {
        let styles = format!(
            r#"<w:styles {NS}><w:latentStyles><w:lsdException w:name="heading 1"/></w:latentStyles>
<w:style w:type="paragraph" w:styleId="berschrift1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>
<w:style w:type="paragraph" w:styleId="Kapitel"><w:name w:val="Kapitel"/><w:basedOn w:val="berschrift1"/></w:style>
<w:style w:type="paragraph" w:styleId="Aufzhlung"><w:name w:val="List Bullet"/><w:pPr><w:numPr><w:numId w:val="2"/></w:numPr></w:pPr></w:style>
</w:styles>"#
        );
        let numbering = format!(
            r#"<w:numbering {NS}>
<w:abstractNum w:abstractNumId="0"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/></w:lvl><w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="lowerLetter"/><w:lvlText w:val="%1.%2)"/></w:lvl></w:abstractNum>
<w:abstractNum w:abstractNumId="1"><w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/><w:lvlText w:val="&#61623;"/></w:lvl></w:abstractNum>
<w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num><w:num w:numId="2"><w:abstractNumId w:val="1"/></w:num>
</w:numbering>"#
        );
        let document = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document {NS}><w:body>{body}</w:body></w:document>"#
        );
        package(
            dir,
            "Bericht.docx",
            &[
                ("[Content_Types].xml", "<?xml version=\"1.0\"?><Types/>"),
                (
                    "_rels/.rels",
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
                ),
                (
                    "word/_rels/document.xml.rels",
                    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering" Target="numbering.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/?a=1&amp;b=2" TargetMode="External"/></Relationships>"#,
                ),
                ("word/styles.xml", &styles),
                ("word/numbering.xml", &numbering),
                ("word/document.xml", &document),
            ],
        )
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
        let read = read_document(&file, 1 << 20).unwrap();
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
                Table(vec![vec!["A1".into(), "B1 zwei".into()], vec!["A2".into()]]),
                Paragraph("Sichtbar eingefügt7".into()),
                Paragraph("Im Textfeld".into()),
                Paragraph("Ende".into()),
            ]
        );

        let cut = read_document(&file, 20).unwrap();
        assert!(cut.truncated);
        assert_eq!(cut.blocks.len(), 2);
    }

    /// Without relationships the usual part names are used.
    #[test]
    fn plain_word_files() {
        let dir = tempfile::tempdir().unwrap();
        let document = format!("<w:document {NS}><w:body>{}</w:body></w:document>", p("Nur Text"));
        let path = package(dir.path(), "schlicht.docx", &[("word/document.xml", &document)]);
        assert_eq!(read_document(&path, 1000).unwrap().blocks, [Paragraph("Nur Text".into())]);
    }
}
