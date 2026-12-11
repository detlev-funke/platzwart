//! Display formatting in the conventions of the UI language: `1.5 GB` and
//! `1,234,567` in English, `1,5 GB` and `1.234.567` in German, and so on.
//! Set once at startup with [`set_language`]; English until then.

use std::sync::atomic::{AtomicUsize, Ordering};

/// How numbers and sizes are written in one language.
#[derive(Debug, PartialEq, Eq)]
pub struct NumberStyle {
    /// Between groups of three digits: `1,234,567`.
    pub thousands: char,
    /// Before the decimals: `1.5`.
    pub decimal: char,
    /// Bytes, KB, MB, GB, TB, PB.
    pub units: [&'static str; 6],
}

const NARROW_NBSP: char = '\u{202f}';
const NBSP: char = '\u{a0}';

const UNITS: [&str; 6] = ["bytes", "KB", "MB", "GB", "TB", "PB"];

/// English: `1,234,567`, `1.5 GB`.
pub const ENGLISH: NumberStyle = NumberStyle { thousands: ',', decimal: '.', units: UNITS };
/// German: `1.234.567`, `1,5 GB`, `Bytes`.
pub const GERMAN: NumberStyle =
    NumberStyle { thousands: '.', decimal: ',', units: ["Bytes", "KB", "MB", "GB", "TB", "PB"] };
/// Dutch, Spanish and Italian: like German, but `bytes`.
pub const DUTCH_SPANISH_ITALIAN: NumberStyle = NumberStyle { thousands: '.', decimal: ',', units: UNITS };
/// French: a narrow no-break space between thousands, `1,5 Go`.
pub const FRENCH: NumberStyle =
    NumberStyle { thousands: NARROW_NBSP, decimal: ',', units: ["octets", "Ko", "Mo", "Go", "To", "Po"] };
/// Polish: a no-break space between thousands, `1,5 GB`.
pub const POLISH: NumberStyle = NumberStyle { thousands: NBSP, decimal: ',', units: ["B", "KB", "MB", "GB", "TB", "PB"] };

const STYLES: [&NumberStyle; 5] = [&ENGLISH, &GERMAN, &DUTCH_SPANISH_ITALIAN, &FRENCH, &POLISH];

static CURRENT: AtomicUsize = AtomicUsize::new(0);

/// The style for a language code (`de`, `fr`, …); English for unknown ones.
pub fn style_for(language: &str) -> &'static NumberStyle {
    match language {
        "de" => &GERMAN,
        "es" | "it" | "nl" => &DUTCH_SPANISH_ITALIAN,
        "fr" => &FRENCH,
        "pl" => &POLISH,
        _ => &ENGLISH,
    }
}

/// Use the conventions of `language` from now on.
pub fn set_language(language: &str) {
    let style = style_for(language);
    let index = STYLES.iter().position(|s| std::ptr::eq(*s, style)).unwrap_or(0);
    CURRENT.store(index, Ordering::Relaxed);
}

fn current() -> &'static NumberStyle {
    STYLES[CURRENT.load(Ordering::Relaxed)]
}

/// Size with binary multiples (1 KB = 1024 bytes), as Explorer and Finder do.
pub fn bytes(n: u64) -> String {
    bytes_in(n, current())
}

/// Integer with thousands separators.
pub fn count(n: u64) -> String {
    count_in(n, current())
}

/// Share between 0.0 and 1.0 as percent with one decimal.
pub fn percent(share: f64) -> String {
    percent_in(share, current())
}

/// `value` with `places` decimals: `7.98`, in German `7,98`.
pub fn fixed(value: f64, places: usize) -> String {
    decimal(&format!("{value:.places$}"), current())
}

/// Duration in seconds with one decimal, e.g. `3.2 s`.
pub fn seconds(duration: std::time::Duration) -> String {
    format!("{} s", decimal(&format!("{:.1}", duration.as_secs_f64()), current()))
}

/// Like [`bytes`], in `style`.
pub fn bytes_in(n: u64, style: &NumberStyle) -> String {
    if n < 1024 {
        return format!("{n} {}", style.units[0]);
    }
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < style.units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let decimals = if value < 10.0 { 2 } else if value < 100.0 { 1 } else { 0 };
    format!("{} {}", decimal(&format!("{value:.decimals$}"), style), style.units[unit])
}

/// Like [`count`], in `style`.
pub fn count_in(n: u64, style: &NumberStyle) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(style.thousands);
        }
        out.push(c);
    }
    out
}

/// Like [`percent`], in `style`.
pub fn percent_in(share: f64, style: &NumberStyle) -> String {
    format!("{} %", decimal(&format!("{:.1}", share * 100.0), style))
}

fn decimal(s: &str, style: &NumberStyle) -> String {
    s.replace('.', &style.decimal.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn german() {
        let de = &GERMAN;
        assert_eq!(bytes_in(0, de), "0 Bytes");
        assert_eq!(bytes_in(1023, de), "1023 Bytes");
        assert_eq!(bytes_in(1536, de), "1,50 KB");
        assert_eq!(bytes_in(50 * 1024 * 1024, de), "50,0 MB");
        assert_eq!(bytes_in(300 * 1024 * 1024 * 1024, de), "300 GB");
        assert_eq!(count_in(0, de), "0");
        assert_eq!(count_in(999, de), "999");
        assert_eq!(count_in(1234567, de), "1.234.567");
        assert_eq!(percent_in(0.1234, de), "12,3 %");
    }

    #[test]
    fn english_and_french() {
        assert_eq!(bytes_in(1536, &ENGLISH), "1.50 KB");
        assert_eq!(count_in(1234567, &ENGLISH), "1,234,567");
        assert_eq!(bytes_in(1536, &FRENCH), "1,50 Ko");
        assert_eq!(count_in(1234, &FRENCH), "1\u{202f}234");
        assert_eq!(style_for("xx"), &ENGLISH);
    }
}
