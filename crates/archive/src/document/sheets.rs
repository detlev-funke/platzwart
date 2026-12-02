//! Excel workbooks: each visible sheet as a table, with the texts from the
//! shared strings, numbers to 15 digits like Excel, dates and times as
//! `2024-01-31 12:00`, percentages with `%`. Other number formats (currency,
//! thousands separators) are not applied.

use std::collections::HashMap;
use std::io;

use chrono::{Datelike as _, Days, NaiveDate};

use super::xml::{Event, Events, attr, local, reference, unescape, unescape_into};
use super::{Block, Collector, MAX_COLUMNS, Package, missing};

pub(super) fn read(package: &mut Package, out: &mut Collector) -> io::Result<()> {
    let main = package.main_part("xl/workbook.xml");
    let related = package.relationships(&main);
    let part_of = |kind: &str| related.iter().find(|r| r.kind == kind).map(|r| r.target.clone());
    let strings = part_of("sharedStrings").and_then(|name| package.part(&name)).map(|xml| shared_strings(&xml)).unwrap_or_default();
    let formats = part_of("styles").and_then(|name| package.part(&name)).map(|xml| Formats::parse(&xml)).unwrap_or_default();
    let workbook = package.part(&main).ok_or_else(|| missing(&main))?;
    let mut date1904 = false;
    let mut sheets = Vec::new();
    for event in Events::new(&workbook) {
        let Event::Start { name, attrs, .. } = event else { continue };
        match local(name) {
            "workbookPr" => date1904 = matches!(attr(attrs, "date1904"), Some("1" | "true")),
            "sheet" => {
                let hidden = attr(attrs, "state").is_some_and(|state| state != "visible");
                let part = reference(attrs).and_then(|id| related.iter().find(|r| r.id == id && r.kind == "worksheet"));
                if let (false, Some(part), Some(name)) = (hidden, part, attr(attrs, "name")) {
                    sheets.push((unescape(name), part.target.clone()));
                }
            }
            _ => {}
        }
    }
    let numbers = Numbers { formats, date1904 };
    for (name, part) in sheets {
        if out.truncated {
            break;
        }
        out.add(Block::Sheet(name));
        let Some(xml) = package.part(&part) else { continue };
        let (rows, cut) = rows_of(&xml, &strings, &numbers, out.limit.saturating_sub(out.size));
        if !rows.is_empty() {
            out.add(Block::Table(rows));
        }
        out.truncated |= cut;
    }
    Ok(())
}

/// The texts cells refer to by number; rich text joined, phonetic hints left out.
fn shared_strings(xml: &str) -> Vec<String> {
    let mut strings = Vec::new();
    let mut open: Vec<&str> = Vec::new();
    let mut current = String::new();
    for event in Events::new(xml) {
        match event {
            Event::Start { name, empty, .. } => {
                let name = local(name);
                match (name, empty) {
                    ("si", true) => strings.push(String::new()),
                    ("si", false) => current.clear(),
                    _ => {}
                }
                if !empty {
                    open.push(name);
                }
            }
            Event::End(name) => {
                open.pop();
                if local(name) == "si" {
                    strings.push(std::mem::take(&mut current));
                }
            }
            Event::Text(text) | Event::Raw(text) => {
                if open.last() == Some(&"t") && !open.contains(&"rPh") {
                    if matches!(event, Event::Raw(_)) {
                        current.push_str(text);
                    } else {
                        unescape_into(&mut current, text);
                    }
                }
            }
        }
    }
    strings
}

/// The rows of a sheet, without leading empty columns, up to about `budget`
/// bytes (and whether it went on beyond).
fn rows_of(xml: &str, strings: &[String], numbers: &Numbers, budget: usize) -> (Vec<Vec<String>>, bool) {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut size = 0;
    let mut row: Vec<String> = Vec::new();
    let mut cell: Option<Cell> = None;
    let mut next_column = 0;
    let mut open: Vec<&str> = Vec::new();
    for event in Events::new(xml) {
        match event {
            Event::Start { name, attrs, empty } => {
                let name = local(name);
                match name {
                    "row" => {
                        row.clear();
                        next_column = 0;
                    }
                    "c" => {
                        let column = attr(attrs, "r").and_then(column_of).unwrap_or(next_column);
                        next_column = column + 1;
                        cell = (!empty).then(|| Cell {
                            column,
                            kind: attr(attrs, "t").unwrap_or("n").to_string(),
                            style: attr(attrs, "s").and_then(|s| s.parse().ok()).unwrap_or(0),
                            value: String::new(),
                            inline: String::new(),
                        });
                    }
                    _ => {}
                }
                if !empty {
                    open.push(name);
                }
            }
            Event::End(name) => {
                open.pop();
                match local(name) {
                    "c" => {
                        if let Some(cell) = cell.take() {
                            let shown = cell.show(strings, numbers);
                            if !shown.is_empty() && cell.column < MAX_COLUMNS {
                                if row.len() <= cell.column {
                                    row.resize(cell.column + 1, String::new());
                                }
                                row[cell.column] = shown;
                            }
                        }
                    }
                    "row" if !row.is_empty() => {
                        if size >= budget {
                            return (without_empty_columns(rows), true);
                        }
                        size += row.iter().map(String::len).sum::<usize>();
                        rows.push(std::mem::take(&mut row));
                    }
                    _ => {}
                }
            }
            Event::Text(text) | Event::Raw(text) => {
                let Some(cell) = cell.as_mut() else { continue };
                let target = match open.last() {
                    Some(&"v") => &mut cell.value,
                    Some(&"t") if !open.contains(&"rPh") => &mut cell.inline,
                    _ => continue,
                };
                if matches!(event, Event::Raw(_)) {
                    target.push_str(text);
                } else {
                    unescape_into(target, text);
                }
            }
        }
    }
    (without_empty_columns(rows), false)
}

/// Sheets often begin in column B or further right.
fn without_empty_columns(mut rows: Vec<Vec<String>>) -> Vec<Vec<String>> {
    let first = rows.iter().filter_map(|row| row.iter().position(|cell| !cell.is_empty())).min().unwrap_or(0);
    if first > 0 {
        for row in &mut rows {
            row.drain(..first.min(row.len()));
        }
    }
    rows
}

/// The column of a cell reference ("C7" → 2).
fn column_of(reference: &str) -> Option<usize> {
    let letters: Vec<u8> = reference.bytes().take_while(u8::is_ascii_alphabetic).collect();
    if letters.is_empty() || letters.len() > 3 {
        return None;
    }
    let n = letters.iter().fold(0usize, |n, b| n * 26 + usize::from(b.to_ascii_uppercase() - b'A' + 1));
    Some(n - 1)
}

struct Cell {
    column: usize,
    /// `s` (shared string), `inlineStr`, `str` (formula text), `b`, `e`, `n`, …
    kind: String,
    style: usize,
    value: String,
    inline: String,
}

impl Cell {
    fn show(&self, strings: &[String], numbers: &Numbers) -> String {
        match self.kind.as_str() {
            "s" => self.value.trim().parse::<usize>().ok().and_then(|ix| strings.get(ix)).cloned().unwrap_or_default(),
            "inlineStr" => self.inline.clone(),
            "b" => match self.value.trim() {
                "1" => "TRUE".into(),
                "0" => "FALSE".into(),
                other => other.into(),
            },
            "str" | "e" | "d" => self.value.clone(),
            _ if self.value.is_empty() => String::new(),
            _ => numbers.show(&self.value, self.style),
        }
    }
}

// ----------------------------------------------------------------------------
// Number formats: which cells hold dates, times or percentages.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    General,
    Percent,
    Date { date: bool, time: bool },
}

/// The format of each cell style (a cell's `s` attribute).
#[derive(Default)]
struct Formats(Vec<Format>);

impl Formats {
    fn parse(xml: &str) -> Self {
        let mut codes: HashMap<u32, String> = HashMap::new();
        let mut ids: Vec<u32> = Vec::new();
        let mut in_cell_formats = false;
        for event in Events::new(xml) {
            match event {
                Event::Start { name, attrs, empty } => match local(name) {
                    "numFmt" => {
                        if let (Some(id), Some(code)) = (attr(attrs, "numFmtId").and_then(|id| id.parse().ok()), attr(attrs, "formatCode")) {
                            codes.insert(id, unescape(code));
                        }
                    }
                    "cellXfs" if !empty => in_cell_formats = true,
                    "xf" if in_cell_formats => ids.push(attr(attrs, "numFmtId").and_then(|id| id.parse().ok()).unwrap_or(0)),
                    _ => {}
                },
                Event::End(name) if local(name) == "cellXfs" => in_cell_formats = false,
                _ => {}
            }
        }
        Self(ids.into_iter().map(|id| format_of(id, codes.get(&id).map(String::as_str))).collect())
    }
}

/// What a number format shows: Excel's built-in formats by number, others
/// by their code (`dd.mm.yyyy`, `0.0%`, `[h]:mm`).
fn format_of(id: u32, code: Option<&str>) -> Format {
    match id {
        9 | 10 => return Format::Percent,
        14..=17 | 27..=31 | 34..=36 | 50..=58 => return Format::Date { date: true, time: false },
        18..=21 | 32 | 33 | 45..=47 => return Format::Date { date: false, time: true },
        22 => return Format::Date { date: true, time: true },
        _ => {}
    }
    let Some(code) = code else { return Format::General };
    // The first section only; quoted text, [colors, locales] and escaped
    // characters don't count, elapsed hours ([h]) do.
    let mut plain = String::new();
    let mut chars = code.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                for c in chars.by_ref() {
                    if c == '"' {
                        break;
                    }
                }
            }
            '[' => {
                let inside: String = chars.by_ref().take_while(|&c| c != ']').collect();
                if ["h", "hh", "m", "mm", "s", "ss"].iter().any(|unit| inside.eq_ignore_ascii_case(unit)) {
                    plain.push('h');
                }
            }
            '\\' | '_' | '*' => {
                chars.next();
            }
            ';' => break,
            c => plain.push(c.to_ascii_lowercase()),
        }
    }
    if plain.contains('%') {
        return Format::Percent;
    }
    let date = plain.contains('d') || plain.contains('y');
    let time = plain.contains('h') || plain.contains('s');
    if date || time { Format::Date { date, time } } else { Format::General }
}

struct Numbers {
    formats: Formats,
    /// Dates count from 1904 (old Mac workbooks), not from 1900.
    date1904: bool,
}

impl Numbers {
    fn show(&self, raw: &str, style: usize) -> String {
        let Ok(value) = raw.trim().parse::<f64>() else { return raw.to_string() };
        match self.formats.0.get(style).copied().unwrap_or(Format::General) {
            Format::General => tidy(value),
            Format::Percent => format!("{}%", tidy(value * 100.0)),
            Format::Date { date, time } => date_time(value, self.date1904, date, time).unwrap_or_else(|| tidy(value)),
        }
    }
}

/// A number to 15 significant digits, as Excel shows it (0.1 + 0.2 is 0.3).
fn tidy(value: f64) -> String {
    let rounded: f64 = format!("{value:.14e}").parse().unwrap_or(value);
    if rounded == 0.0 { "0".into() } else { rounded.to_string() }
}

/// An Excel date (days since 1900, or 1904) as `YYYY-MM-DD`, `HH:MM` or both.
fn date_time(value: f64, date1904: bool, date: bool, time: bool) -> Option<String> {
    if !(0.0..2_958_466.0).contains(&value) {
        return None;
    }
    let mut days = value.trunc() as u64;
    let mut seconds = ((value - value.trunc()) * 86_400.0).round() as u64;
    if seconds >= 86_400 {
        days += 1;
        seconds -= 86_400;
    }
    let (hours, minutes, rest) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let clock = if rest == 0 { format!("{hours:02}:{minutes:02}") } else { format!("{hours:02}:{minutes:02}:{rest:02}") };
    // Excel counts a 29 February 1900 that never was (day 60).
    let base = match (date1904, days < 60) {
        (true, _) => NaiveDate::from_ymd_opt(1904, 1, 1)?,
        (false, true) => NaiveDate::from_ymd_opt(1899, 12, 31)?,
        (false, false) => NaiveDate::from_ymd_opt(1899, 12, 30)?,
    };
    let day = base.checked_add_days(Days::new(days))?;
    let day = format!("{:04}-{:02}-{:02}", day.year(), day.month(), day.day());
    Some(match (date, time) {
        (true, true) => format!("{day} {clock}"),
        (true, false) => day,
        _ => clock,
    })
}

#[cfg(test)]
mod tests {
    use super::super::read_document;
    use super::super::tests::package;
    use super::Block::{Sheet, Table};
    use super::{Format, column_of, date_time, format_of, tidy};

    #[test]
    fn numbers_and_dates() {
        assert_eq!((column_of("A1"), column_of("AB12"), column_of("12")), (Some(0), Some(27), None));
        assert_eq!((tidy(0.1 + 0.2), tidy(-0.0), tidy(1234.5), tidy(1e20)), ("0.3".into(), "0".into(), "1234.5".into(), "100000000000000000000".into()));
        assert_eq!(date_time(1.0, false, true, false).as_deref(), Some("1900-01-01"));
        assert_eq!(date_time(61.0, false, true, false).as_deref(), Some("1900-03-01"));
        assert_eq!(date_time(0.0, true, true, false).as_deref(), Some("1904-01-01"));
        assert_eq!(date_time(0.75, false, false, true).as_deref(), Some("18:00"));
        assert_eq!(format_of(164, Some("0.0%")), Format::Percent);
        assert_eq!(format_of(164, Some("\"Tage:\" 0")), Format::General);
        assert_eq!(format_of(164, Some("[$-407]dddd, d. mmmm yyyy")), Format::Date { date: true, time: false });
        assert_eq!(format_of(164, Some("[h]:mm")), Format::Date { date: false, time: true });
        assert_eq!(format_of(164, Some("#,##0.00 [$€-407];[Red]-#,##0.00")), Format::General);
    }

    /// Visible sheets in order, shared and inline texts, numbers, dates,
    /// percentages, booleans and errors; leading empty columns left out.
    #[test]
    fn reads_workbooks() {
        let dir = tempfile::tempdir().unwrap();
        let rel = |id: &str, kind: &str, target: &str| {
            format!(r#"<Relationship Id="{id}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/{kind}" Target="{target}"/>"#)
        };
        let rels = format!(
            "<Relationships>{}{}{}{}{}</Relationships>",
            rel("rId1", "worksheet", "worksheets/sheet1.xml"),
            rel("rId2", "worksheet", "worksheets/sheet2.xml"),
            rel("rId3", "worksheet", "/xl/worksheets/sheet3.xml"),
            rel("rId4", "sharedStrings", "sharedStrings.xml"),
            rel("rId5", "styles", "styles.xml"),
        );
        let first = r#"<worksheet><sheetData>
<row r="2"><c r="B2" t="s"><v>0</v></c><c r="C2" t="s"><v>1</v></c><c r="D2" t="inlineStr"><is><t>Notiz</t></is></c></row>
<row r="3"><c r="B3" t="s"><v>2</v></c><c r="C3"><v>1234.5</v></c><c r="E3" t="b"><v>1</v></c></row>
<row r="4"><c r="B4" s="1"><v>45292</v></c><c r="C4" s="2"><v>45292.5</v></c><c r="D4" s="3"><v>0.125</v></c></row>
<row r="5"><c r="B5"><f>B3+1</f><v>0.30000000000000004</v></c><c r="C5" t="e"><v>#DIV/0!</v></c><c r="D5" t="str"><f>A1</f><v>Text</v></c></row>
<row r="6"><c r="B6" s="1"/></row>
</sheetData></worksheet>"#;
        let file = package(
            dir.path(),
            "Zahlen.xlsx",
            &[
                (
                    "_rels/.rels",
                    r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
                ),
                ("xl/_rels/workbook.xml.rels", &rels),
                (
                    "xl/workbook.xml",
                    r#"<workbook xmlns:r="r"><workbookPr defaultThemeVersion="1"/><sheets><sheet name="Umsatz &amp; Kosten" sheetId="1" r:id="rId1"/><sheet name="Geheim" sheetId="2" state="hidden" r:id="rId2"/><sheet name="Leer" sheetId="3" r:id="rId3"/></sheets></workbook>"#,
                ),
                (
                    "xl/sharedStrings.xml",
                    r#"<sst><si><t>Monat</t></si><si><r><t>Bet</t></r><r><rPr><b/></rPr><t>rag</t></r></si><si><t>Jan</t><rPh><t>ヤン</t></rPh></si><si/></sst>"#,
                ),
                (
                    "xl/styles.xml",
                    r#"<styleSheet><numFmts count="1"><numFmt numFmtId="164" formatCode="dd/mm/yyyy\ hh:mm"/></numFmts><cellStyleXfs><xf numFmtId="14"/></cellStyleXfs><cellXfs count="4"><xf numFmtId="0"/><xf numFmtId="14"/><xf numFmtId="164"><alignment/></xf><xf numFmtId="10"/></cellXfs></styleSheet>"#,
                ),
                ("xl/worksheets/sheet1.xml", first),
                ("xl/worksheets/sheet2.xml", r#"<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>geheim</t></is></c></row></sheetData></worksheet>"#),
                ("xl/worksheets/sheet3.xml", "<worksheet><sheetData/></worksheet>"),
            ],
        );
        let row = |cells: &[&str]| cells.iter().map(|c| c.to_string()).collect::<Vec<_>>();
        assert_eq!(
            read_document(&file, 1 << 20).unwrap().blocks,
            [
                Sheet("Umsatz & Kosten".into()),
                Table(vec![
                    row(&["Monat", "Betrag", "Notiz"]),
                    row(&["Jan", "1234.5", "", "TRUE"]),
                    row(&["2024-01-01", "2024-01-01 12:00", "12.5%"]),
                    row(&["0.3", "#DIV/0!", "Text"]),
                ]),
                Sheet("Leer".into()),
            ]
        );
        let cut = read_document(&file, 10).unwrap();
        assert!(cut.truncated);
    }
}
