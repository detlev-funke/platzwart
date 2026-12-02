//! PowerPoint presentations: the slides in their order, each with its title
//! and its text (content placeholders as bulleted lists), and tables.
//! Speaker notes, and the date, footer and number on each slide, are left out.

use std::io;

use super::xml::{Event, Events, attr, local, reference, unescape_into};
use super::{Block, Collector, Package, number};

/// Placeholders repeated on every slide (date, footer, slide number).
const REPEATED: &[&str] = &["dt", "ftr", "sldNum", "hdr"];
/// Placeholders whose paragraphs are bulleted unless they say otherwise.
const BULLETED: &[&str] = &["body", "obj"];

pub(super) fn read(package: &mut Package, out: &mut Collector) -> io::Result<()> {
    let main = package.main_part("ppt/presentation.xml");
    let related = package.relationships(&main);
    let presentation = package.part(&main).unwrap_or_default();
    let mut slides: Vec<String> = Events::new(&presentation)
        .filter_map(|event| match event {
            Event::Start { name, attrs, .. } if local(name) == "sldId" => {
                let id = reference(attrs)?;
                related.iter().find(|r| r.id == id && r.kind == "slide").map(|r| r.target.clone())
            }
            _ => None,
        })
        .collect();
    if slides.is_empty() {
        // No list of slides: by their names (slide1.xml, slide2.xml, …).
        let mut found: Vec<(u32, String)> = package
            .names()
            .into_iter()
            .filter_map(|name| Some((name.strip_prefix("ppt/slides/slide")?.strip_suffix(".xml")?.parse().ok()?, name)))
            .collect();
        found.sort();
        slides = found.into_iter().map(|(_, name)| name).collect();
    }
    for (ix, slide) in slides.iter().enumerate() {
        if out.truncated {
            break;
        }
        if let Some(xml) = package.part(slide) {
            Slide::new(out, ix + 1).run(&xml);
        }
    }
    Ok(())
}

enum Bullet {
    Plain,
    Char,
    /// `scheme` as PowerPoint names it (`arabicPeriod`, `alphaLcParenR`, …).
    Number {
        scheme: String,
        start: u32,
    },
}

#[derive(Default)]
struct Paragraph {
    text: String,
    level: u8,
    bullet: Option<Bullet>,
}

struct Slide<'a> {
    out: &'a mut Collector,
    /// Where the slide's [`Block::Slide`] is, to fill in the title.
    at: Option<usize>,
    title: String,
    /// The placeholder type of the shape being read (`None`: no placeholder).
    placeholder: Option<String>,
    paragraph: Option<Paragraph>,
    /// Numbered paragraphs so far, per level, in the shape being read.
    counters: [u32; 9],
}

impl<'a> Slide<'a> {
    fn new(out: &'a mut Collector, number: usize) -> Self {
        let at = out.blocks.len();
        out.add(Block::Slide { number, title: None });
        let at = (out.blocks.len() > at).then_some(at);
        Self { out, at, title: String::new(), placeholder: None, paragraph: None, counters: [0; 9] }
    }

    fn run(mut self, xml: &str) {
        let mut open: Vec<&str> = Vec::new();
        // Inside the fallback copy of newer content: the depth it began at.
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
                        if skipping.is_none() && name == "Fallback" {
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
                    if skipping.is_none()
                        && open.last() == Some(&"t")
                        && let Some(paragraph) = self.paragraph.as_mut()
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
        let title = self.title.trim();
        if let Some(at) = self.at
            && !title.is_empty()
            && let Some(Block::Slide { title: slot, .. }) = self.out.blocks.get_mut(at)
        {
            *slot = Some(title.to_string());
        }
    }

    fn start(&mut self, name: &str, attrs: &str, empty: bool, parent: &str) {
        match name {
            "sp" | "graphicFrame" if !empty => {
                self.placeholder = None;
                self.counters = [0; 9];
            }
            "ph" if parent == "nvPr" => self.placeholder = Some(attr(attrs, "type").unwrap_or("body").to_string()),
            "p" if !empty => self.paragraph = Some(Paragraph::default()),
            "pPr" if parent == "p" => {
                if let Some(paragraph) = self.paragraph.as_mut() {
                    paragraph.level = attr(attrs, "lvl").and_then(|l| l.parse().ok()).unwrap_or(0u8).min(8);
                }
            }
            "buNone" if parent == "pPr" => self.set_bullet(Bullet::Plain),
            "buChar" | "buBlip" if parent == "pPr" => self.set_bullet(Bullet::Char),
            "buAutoNum" if parent == "pPr" => self.set_bullet(Bullet::Number {
                scheme: attr(attrs, "type").unwrap_or("arabicPeriod").to_string(),
                start: attr(attrs, "startAt").and_then(|s| s.parse().ok()).unwrap_or(1),
            }),
            "br" if parent == "p" => {
                if let Some(paragraph) = self.paragraph.as_mut() {
                    paragraph.text.push('\n');
                }
            }
            "tbl" if !empty => self.out.table_start(),
            "tr" if !empty => self.out.row_start(),
            "tc" if !empty => self.out.cell_start(),
            _ => {}
        }
    }

    fn end(&mut self, name: &str) {
        match name {
            "p" => {
                if let Some(paragraph) = self.paragraph.take() {
                    self.paragraph(paragraph);
                }
            }
            "sp" | "graphicFrame" => self.placeholder = None,
            "tc" => self.out.cell_end(1),
            "tr" => self.out.row_end(1),
            "tbl" => self.out.table_end(),
            _ => {}
        }
    }

    fn set_bullet(&mut self, bullet: Bullet) {
        if let Some(paragraph) = self.paragraph.as_mut() {
            paragraph.bullet = Some(bullet);
        }
    }

    fn paragraph(&mut self, paragraph: Paragraph) {
        let text = paragraph.text.trim();
        let kind = self.placeholder.as_deref();
        if text.is_empty() || kind.is_some_and(|kind| REPEATED.contains(&kind)) {
            return;
        }
        if !self.out.in_cell() && matches!(kind, Some("title" | "ctrTitle")) {
            if !self.title.is_empty() {
                self.title.push(' ');
            }
            self.title.extend(text.chars().map(|c| if c == '\n' || c == '\t' { ' ' } else { c }));
            return;
        }
        let level = paragraph.level;
        let ix = usize::from(level);
        let bulleted = kind.is_some_and(|kind| BULLETED.contains(&kind));
        let bullet = paragraph.bullet.unwrap_or(if bulleted { Bullet::Char } else { Bullet::Plain });
        let block = match bullet {
            Bullet::Plain => {
                self.counters[ix..].fill(0);
                Block::Paragraph(text.into())
            }
            Bullet::Char => {
                self.counters[ix..].fill(0);
                Block::ListItem { level, label: "•".into(), text: text.into() }
            }
            Bullet::Number { scheme, start } => {
                self.counters[ix] = if self.counters[ix] == 0 { start } else { self.counters[ix] + 1 };
                self.counters[ix + 1..].fill(0);
                Block::ListItem { level, label: auto_number(&scheme, self.counters[ix]), text: text.into() }
            }
        };
        self.out.add(block);
    }
}

/// The label of item `n` in PowerPoint's numbering `scheme`.
fn auto_number(scheme: &str, n: u32) -> String {
    const FORMATS: [(&str, &str); 5] = [
        ("arabic", "decimal"),
        ("alphaLc", "lowerLetter"),
        ("alphaUc", "upperLetter"),
        ("romanLc", "lowerRoman"),
        ("romanUc", "upperRoman"),
    ];
    let (format, rest) = FORMATS
        .iter()
        .find_map(|(prefix, format)| scheme.strip_prefix(prefix).map(|rest| (*format, rest)))
        .unwrap_or(("decimal", "Period"));
    let n = number(n, format);
    match rest {
        "ParenBoth" => format!("({n})"),
        "ParenR" => format!("{n})"),
        "Plain" => n,
        _ => format!("{n}."),
    }
}

#[cfg(test)]
mod tests {
    use super::super::read_document;
    use super::super::tests::{item, package};
    use super::Block::{Paragraph, Slide, Table};
    use super::auto_number;

    const NS: &str = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main""#;

    fn shape(placeholder: &str, paragraphs: &str) -> String {
        format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="Form"/><p:cNvSpPr/><p:nvPr>{placeholder}</p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/>{paragraphs}</p:txBody></p:sp>"#
        )
    }

    fn slide(shapes: &str) -> String {
        format!(r#"<?xml version="1.0"?><p:sld {NS}><p:cSld><p:spTree><p:nvGrpSpPr/><p:grpSpPr/>{shapes}</p:spTree></p:cSld></p:sld>"#)
    }

    fn p(props: &str, text: &str) -> String {
        format!("<a:p>{props}<a:r><a:rPr lang=\"de-DE\"/><a:t>{text}</a:t></a:r></a:p>")
    }

    /// Slides in the presentation's order (not the files'), titles, bullets
    /// by placeholder, numbering, line breaks, tables; slide numbers left out.
    #[test]
    fn reads_presentations() {
        let dir = tempfile::tempdir().unwrap();
        let first = slide(
            &[
                shape(r#"<p:ph type="title"/>"#, &p("", "Agenda &amp; Ziele")),
                shape(
                    r#"<p:ph idx="1"/>"#,
                    &[
                        p("", "Umsatz"),
                        r#"<a:p><a:pPr lvl="1"/><a:r><a:t>steigern</a:t></a:r><a:br/><a:r><a:t>deutlich</a:t></a:r></a:p>"#.into(),
                        p(r#"<a:pPr><a:buFont typeface="+mj-lt"/><a:buAutoNum type="arabicParenR"/></a:pPr>"#, "Erstens"),
                        p(r#"<a:pPr><a:buAutoNum type="arabicParenR"/></a:pPr>"#, "Zweitens"),
                        p("<a:pPr><a:buNone/></a:pPr>", "Schluss"),
                    ]
                    .concat(),
                ),
                shape(r#"<p:ph type="sldNum" idx="12"/>"#, r#"<a:p><a:fld type="slidenum"><a:t>1</a:t></a:fld></a:p>"#),
            ]
            .concat(),
        );
        let second = slide(&format!(
            "{}{}",
            shape("", &p("", "Freier Text")),
            r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="3" name="Tabelle"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr><a:graphic><a:graphicData><a:tbl><a:tr h="1"><a:tc><a:txBody><a:p><a:r><a:t>Q1</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:p><a:r><a:t>Q2</a:t></a:r></a:p></a:txBody></a:tc></a:tr><a:tr h="1"><a:tc><a:txBody><a:p><a:r><a:t>10</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:p><a:r><a:t>12</a:t></a:r></a:p></a:txBody></a:tc></a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame>"#
        ));
        let file = package(
            dir.path(),
            "Vortrag.pptx",
            &[
                (
                    "_rels/.rels",
                    r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/></Relationships>"#,
                ),
                (
                    "ppt/_rels/presentation.xml.rels",
                    r#"<Relationships><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide2.xml"/></Relationships>"#,
                ),
                (
                    "ppt/presentation.xml",
                    &format!(r#"<p:presentation {NS}><p:sldIdLst><p:sldId id="257" r:id="rId3"/><p:sldId id="256" r:id="rId2"/></p:sldIdLst></p:presentation>"#),
                ),
                ("ppt/slides/slide1.xml", &second),
                ("ppt/slides/slide2.xml", &first),
            ],
        );
        assert_eq!(
            read_document(&file, 1 << 20).unwrap().blocks,
            [
                Slide { number: 1, title: Some("Agenda & Ziele".into()) },
                item(0, "•", "Umsatz"),
                item(1, "•", "steigern\ndeutlich"),
                item(0, "1)", "Erstens"),
                item(0, "2)", "Zweitens"),
                Paragraph("Schluss".into()),
                Slide { number: 2, title: None },
                Paragraph("Freier Text".into()),
                Table(vec![vec!["Q1".into(), "Q2".into()], vec!["10".into(), "12".into()]]),
            ]
        );
    }

    /// Without a list of slides they come by number (2 before 10).
    #[test]
    fn slides_by_file_name() {
        let dir = tempfile::tempdir().unwrap();
        let parts: Vec<(String, String)> =
            [1, 10, 2].iter().map(|n| (format!("ppt/slides/slide{n}.xml"), slide(&shape("", &p("", &format!("Folie {n}")))))).collect();
        let parts: Vec<(&str, &str)> = parts.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let file = package(dir.path(), "ohne.pptx", &parts);
        let texts: Vec<_> = read_document(&file, 1 << 20)
            .unwrap()
            .blocks
            .into_iter()
            .filter_map(|block| match block {
                Paragraph(text) => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["Folie 1", "Folie 2", "Folie 10"]);
        assert_eq!((auto_number("alphaUcParenBoth", 3), auto_number("romanLcPeriod", 4)), ("(C)".into(), "iv.".into()));
    }
}
