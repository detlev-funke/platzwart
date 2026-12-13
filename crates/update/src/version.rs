//! A version of Platzwart: the date and time it was made, `YYYY.MMDD.HHMM`
//! without leading zeros (Cargo wants none) – `2026.105.930` is 5 January,
//! 9:30. So versions compare as three numbers, never as text: as text
//! `2026.912.1030` (12 September) would come after `2026.1213.1030`.

use std::fmt;

/// Three numbers, compared from the left.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version([u32; 3]);

impl Version {
    /// `2026.1213.1030` – three numbers of digits only, nothing else.
    pub fn parse(text: &str) -> Option<Version> {
        let mut numbers = [0; 3];
        let mut parts = text.split('.');
        for number in &mut numbers {
            let part = parts.next()?;
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            *number = part.parse().ok()?;
        }
        parts.next().is_none().then_some(Version(numbers))
    }

    /// The version of a release's tag, `v2026.1213.1030`.
    pub fn of_tag(tag: &str) -> Option<Version> {
        Version::parse(tag.strip_prefix('v')?)
    }

    /// This Platzwart's version (the workspace's, as every crate's).
    pub fn current() -> Version {
        Version::parse(env!("CARGO_PKG_VERSION")).expect("the workspace's version is three numbers")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c] = self.0;
        write!(f, "{a}.{b}.{c}")
    }
}

#[cfg(test)]
mod tests {
    use super::Version;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap_or_else(|| panic!("{text} is a version"))
    }

    /// As numbers: a shorter month-day or hour-minute is an earlier one.
    /// (As text, the negative control, the order would be the wrong way
    /// round.)
    #[test]
    fn compared_as_numbers() {
        assert!(v("2026.912.1030") < v("2026.1213.1030"));
        assert!("2026.912.1030" > "2026.1213.1030", "as text it would sort after");
        assert!(v("2026.105.930") < v("2026.1205.1523"));
        assert!(v("2026.1211.2325") < v("2026.1213.1030"));
        assert!(v("2026.1213.959") < v("2026.1213.1000"));
        assert!(v("2027.101.0") > v("2026.1231.2359"));
        assert_eq!(v("2026.1213.1030"), v("2026.1213.1030"));
    }

    #[test]
    fn read_and_written() {
        assert_eq!(v("2026.1213.1030").to_string(), "2026.1213.1030");
        assert_eq!(Version::of_tag("v2026.105.930"), Some(v("2026.105.930")));
        assert_eq!(Version::of_tag("2026.105.930"), None, "a tag starts with v");
        for wrong in ["", "2026", "2026.1213", "2026.1213.1030.1", "2026.12a3.1030", "2026..1030", "-1.2.3", "2026.1213.99999999999", " 2026.1213.1030"] {
            assert_eq!(Version::parse(wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn the_current_one() {
        assert_eq!(Version::current().to_string(), env!("CARGO_PKG_VERSION"));
    }
}
