//! JSON and XML laid out for reading: one value or element a line,
//! indented by depth. Neither is parsed – the text is only split at its
//! brackets and tags – so a file cut off (the preview reads only the start
//! of large files) or not quite valid (JSON with comments, one value a
//! line) comes out readable all the same, its keys, numbers and text
//! unchanged. Both go through the text once, without copies of it (the
//! preview reads up to 100 MB and more).

use std::collections::VecDeque;

const INDENT: &str = "  ";

fn new_line(out: &mut String, depth: usize) {
    out.push('\n');
    for _ in 0..depth {
        out.push_str(INDENT);
    }
}

/// Drops trailing spaces and line breaks, in place.
fn trim_end(out: &mut String) {
    let keep = out.trim_end().len();
    out.truncate(keep);
}

/// JSON, an entry a line. `{}` and `[]` stay closed; comments (`//`,
/// `/* */`) keep a line of their own; values one after the other (JSON
/// Lines) each start a line.
pub fn json(text: &str) -> String {
    // Bytes: what structures JSON is ASCII, so every cut made here falls
    // between characters.
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    let mut depth = 0usize;
    // A value ended at the top: the next one starts a line of its own.
    let mut top_done = false;
    let mut i = 0;
    let next_solid = |from: usize| b[from..].iter().position(|c| !c.is_ascii_whitespace()).map(|p| from + p);
    let line_begun = |out: &String| out.trim_end_matches(' ').ends_with('\n');
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if depth == 0 && top_done && !matches!(c, b',' | b'}' | b']') {
            out.push('\n');
            top_done = false;
        }
        match c {
            b'"' | b'\'' => {
                // A string, escapes and all, as it is.
                let start = i;
                i += 1;
                while i < b.len() && b[i] != c {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(b.len());
                out.push_str(&text[start..i]);
                top_done = depth == 0;
                continue;
            }
            b'{' | b'[' => {
                let close = if c == b'{' { b'}' } else { b']' };
                if let Some(next) = next_solid(i + 1)
                    && b[next] == close
                {
                    out.push_str(&text[i..=i]);
                    out.push(close as char);
                    i = next + 1;
                    top_done = depth == 0;
                    continue;
                }
                out.push(c as char);
                depth += 1;
                new_line(&mut out, depth);
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                // Not after a line just begun (after a comma or a comment).
                if line_begun(&out) {
                    trim_end(&mut out);
                }
                new_line(&mut out, depth);
                out.push(c as char);
                top_done = depth == 0;
            }
            b',' => {
                out.push(',');
                new_line(&mut out, depth);
            }
            b':' => out.push_str(": "),
            b'/' if matches!(b.get(i + 1), Some(b'/' | b'*')) => {
                let block = b[i + 1] == b'*';
                let start = i;
                i += 2;
                while i < b.len() && !(if block { i > start + 2 && b[i - 1] == b'*' && b[i] == b'/' } else { b[i] == b'\n' }) {
                    i += 1;
                }
                if block {
                    i = (i + 1).min(b.len());
                }
                // On a line of its own.
                if !out.is_empty() && !line_begun(&out) {
                    new_line(&mut out, depth);
                }
                out.push_str(text[start..i].trim_end());
                new_line(&mut out, depth);
                continue;
            }
            _ => {
                // A number, `true`, `false`, `null` – up to what ends it.
                let start = i;
                while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b',' | b':' | b'{' | b'}' | b'[' | b']' | b'"') {
                    i += 1;
                }
                out.push_str(&text[start..i]);
                top_done = depth == 0;
                continue;
            }
        }
        i += 1;
    }
    trim_end(&mut out);
    out
}

/// A piece of XML.
#[derive(Debug, PartialEq)]
enum Piece<'a> {
    /// `<name …>`
    Open(&'a str),
    /// `</name>`
    Close(&'a str),
    /// `<name …/>`, `<?…?>`, `<!--…-->`, `<!DOCTYPE …>`: a line each.
    Whole(&'a str),
    /// Text between tags (trimmed), CDATA included.
    Text(&'a str),
}

/// The pieces of `text`, one after the other.
fn pieces(text: &str) -> impl Iterator<Item = Piece<'_>> {
    let mut rest = text;
    let mut pending: Option<Piece> = None;
    std::iter::from_fn(move || {
        if let Some(piece) = pending.take() {
            return Some(piece);
        }
        loop {
            if rest.is_empty() {
                return None;
            }
            let Some(start) = rest.find('<') else {
                let text = rest.trim();
                rest = "";
                return (!text.is_empty()).then_some(Piece::Text(text));
            };
            // CDATA is text, whatever it holds – with the text before it.
            if rest[start..].starts_with("<![CDATA[") {
                let end = rest[start..].find("]]>").map_or(rest.len(), |e| start + e + 3);
                let text = rest[..end].trim();
                rest = &rest[end..];
                if text.is_empty() {
                    continue;
                }
                return Some(Piece::Text(text));
            }
            let before = rest[..start].trim();
            rest = &rest[start..];
            let end = tag_end(rest);
            let tag = &rest[..end];
            rest = &rest[end..];
            let piece = if tag.starts_with("</") {
                Piece::Close(tag)
            } else if tag.starts_with("<?") || tag.starts_with("<!") || tag.ends_with("/>") || !tag.ends_with('>') {
                Piece::Whole(tag)
            } else {
                Piece::Open(tag)
            };
            if before.is_empty() {
                return Some(piece);
            }
            pending = Some(piece);
            return Some(Piece::Text(before));
        }
    })
}

/// Where the tag at the start of `rest` ends (after its `>`): quotes in
/// attributes, comments and a DOCTYPE's inner part looked past.
fn tag_end(rest: &str) -> usize {
    let found = |pattern: &str| rest.find(pattern).map_or(rest.len(), |e| e + pattern.len());
    if rest.starts_with("<!--") {
        return found("-->");
    }
    if rest.starts_with("<?") {
        return found("?>");
    }
    let (mut quote, mut brackets) = (None, 0i32);
    for (ix, c) in rest.char_indices().skip(1) {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '[') => brackets += 1,
            (None, ']') => brackets -= 1,
            (None, '>') if brackets <= 0 => return ix + 1,
            (None, '<') if brackets <= 0 => return ix, // Not closed: the next tag starts.
            _ => {}
        }
    }
    rest.len()
}

/// XML, an element a line. An element holding only text stays on one line
/// (`<name>text</name>`), as does an empty one.
pub fn xml(text: &str) -> String {
    let mut pieces = pieces(text);
    // The piece at hand and the two after it.
    let mut ahead: VecDeque<Piece> = VecDeque::with_capacity(3);
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    let mut depth = 0usize;
    loop {
        while ahead.len() < 3 {
            match pieces.next() {
                Some(piece) => ahead.push_back(piece),
                None => break,
            }
        }
        let Some(piece) = ahead.pop_front() else { break };
        if !out.is_empty() {
            let closing = matches!(piece, Piece::Close(_));
            new_line(&mut out, if closing { depth.saturating_sub(1) } else { depth });
        }
        match piece {
            Piece::Open(tag) => {
                out.push_str(tag);
                // `<a>text</a>` and `<a></a>` on one line.
                match (ahead.front(), ahead.get(1)) {
                    (Some(&Piece::Text(inner)), Some(&Piece::Close(close))) => {
                        out.push_str(inner);
                        out.push_str(close);
                        ahead.drain(..2);
                    }
                    (Some(&Piece::Close(close)), _) => {
                        out.push_str(close);
                        ahead.pop_front();
                    }
                    _ => depth += 1,
                }
            }
            Piece::Close(tag) => {
                depth = depth.saturating_sub(1);
                out.push_str(tag);
            }
            Piece::Whole(tag) | Piece::Text(tag) => out.push_str(tag),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{json, xml};

    #[test]
    fn json_laid_out() {
        assert_eq!(
            json(r#"{"name":"Platz{wart}","list":[1,2.5e3,true,null],"empty":{},"none":[ ],"s":"a\"b,c","ü":"Grüße"}"#),
            "{\n  \"name\": \"Platz{wart}\",\n  \"list\": [\n    1,\n    2.5e3,\n    true,\n    null\n  ],\n  \"empty\": {},\n  \"none\": [],\n  \"s\": \"a\\\"b,c\",\n  \"ü\": \"Grüße\"\n}"
        );
        // Already laid out: the same again.
        let laid = json("[{\"a\": 1}, {\"b\": [2]}]");
        assert_eq!(json(&laid), laid);
    }

    /// Comments, one value a line, and a file cut off.
    #[test]
    fn json_not_quite_valid() {
        assert_eq!(json("{\n // Kommentar\n \"a\": 1, /* zwei */ \"b\": 2\n}"), "{\n  // Kommentar\n  \"a\": 1,\n  /* zwei */\n  \"b\": 2\n}");
        assert_eq!(json("{\"a\":1}\n{\"b\":2}\n"), "{\n  \"a\": 1\n}\n{\n  \"b\": 2\n}");
        assert_eq!(json("{\"a\":[1,{\"b\":\"äb"), "{\n  \"a\": [\n    1,\n    {\n      \"b\": \"äb");
    }

    #[test]
    fn xml_laid_out() {
        let source = r#"<?xml version="1.0"?><!DOCTYPE score [<!ELEMENT a (b)>]><score a="1>2"><!-- Teil --><part id="P1"><note><pitch>C</pitch><rest/></note><empty></empty></part><t><![CDATA[x < y]]></t></score>"#;
        assert_eq!(
            xml(source),
            r#"<?xml version="1.0"?>
<!DOCTYPE score [<!ELEMENT a (b)>]>
<score a="1>2">
  <!-- Teil -->
  <part id="P1">
    <note>
      <pitch>C</pitch>
      <rest/>
    </note>
    <empty></empty>
  </part>
  <t><![CDATA[x < y]]></t>
</score>"#
        );
        // Already laid out: the same again.
        let laid = xml(source);
        assert_eq!(xml(&laid), laid);
    }

    /// Text between elements gets a line; a file cut off in a tag ends there.
    #[test]
    fn xml_mixed_and_cut_off() {
        assert_eq!(xml("<p>Ein <b>fettes</b> Wort</p>"), "<p>\n  Ein\n  <b>fettes</b>\n  Wort\n</p>");
        assert_eq!(xml("<a><b>1</b><c x=\"2"), "<a>\n  <b>1</b>\n  <c x=\"2");
        assert_eq!(xml("kein XML"), "kein XML");
    }
}
