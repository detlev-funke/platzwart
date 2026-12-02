//! A small XML reader: enough for well-formed Office XML, forgiving otherwise.
//! Names come with their namespace prefix; [`local`] drops it.


#[derive(Debug, PartialEq, Eq)]
pub(super) enum Event<'a> {
    /// `<name attrs>`, or `<name attrs/>` when `empty`.
    Start { name: &'a str, attrs: &'a str, empty: bool },
    End(&'a str),
    /// Character data, still escaped.
    Text(&'a str),
    /// A CDATA section (not escaped).
    Raw(&'a str),
}

pub(super) struct Events<'a> {
    xml: &'a str,
}

impl<'a> Events<'a> {
    pub(super) fn new(xml: &'a str) -> Self {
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
pub(super) fn local(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

/// The (still escaped) value of the attribute with the local name `key`.
pub(super) fn attr<'a>(attrs: &'a str, key: &str) -> Option<&'a str> {
    attr_where(attrs, |name| local(name) == key)
}

/// The relationship id (`r:id`) of an element, next to a plain `id`.
pub(super) fn reference(attrs: &str) -> Option<&str> {
    attr_where(attrs, |name| name.contains(':') && local(name) == "id")
}

/// The value of the first attribute whose (qualified) name is `wanted`.
fn attr_where(attrs: &str, wanted: impl Fn(&str) -> bool) -> Option<&str> {
    let mut rest = attrs;
    loop {
        rest = rest.trim_start();
        let eq = rest.find('=')?;
        let name = rest[..eq].trim();
        let after = rest[eq + 1..].trim_start();
        let quote = after.chars().next().filter(|&c| c == '"' || c == '\'')?;
        let close = after[1..].find(quote)? + 1;
        if wanted(name) {
            return Some(&after[1..close]);
        }
        rest = &after[close + 1..];
    }
}

pub(super) fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    unescape_into(&mut out, text);
    out
}

/// Appends `text` with the predefined entities and character references resolved.
pub(super) fn unescape_into(out: &mut String, text: &str) {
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
pub(super) fn switched_on(attrs: &str) -> bool {
    !matches!(attr(attrs, "val"), Some("0" | "false" | "off"))
}
/// `target` relative to `folder` (or absolute, from the package root).
pub(super) fn resolve(folder: &str, target: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::{Event, Events, attr, reference, resolve, unescape};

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
        assert_eq!(attr(r#" id="256" r:id="rId2""#, "id"), Some("256"));
        assert_eq!(reference(r#" id="256" r:id="rId2""#), Some("rId2"));
        assert_eq!(unescape("a &lt;b&gt; &#228;&#x20AC; & c &bogus;"), "a <b> ä€ & c &bogus;");
        assert_eq!(resolve("word", "styles.xml"), "word/styles.xml");
        assert_eq!(resolve("word", "/customXml/item1.xml"), "customXml/item1.xml");
        assert_eq!(resolve("word/sub", "../media/a.png"), "word/media/a.png");
    }
}
