//! The version: Cargo's, set once for all crates in the workspace's
//! Cargo.toml. Shown at the bottom of the settings card and in the file
//! properties of platzwart.exe (see build.rs); CHANGELOG.md tells what each
//! version brought. A version is the date and time it was made, as
//! `YYYY.MMDD.HHMM` without leading zeros (Cargo wants none).

/// This build's version, like `2026.1205.1523` (5 December 2026, 15:23).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The date and time a version like `2026.1205.1523` names: year, month,
/// day, hour, minute – if it is one.
#[cfg(test)]
fn date_and_time(version: &str) -> Option<(u32, u32, u32, u32, u32)> {
    let mut parts = version.split('.');
    let (year, month_day, hour_minute) = (parts.next()?, parts.next()?, parts.next()?);
    let digits = |part: &str| !part.is_empty() && !part.starts_with('0') && part.bytes().all(|b| b.is_ascii_digit());
    if parts.next().is_some() || year.len() != 4 || !digits(year) || !digits(month_day) || !(digits(hour_minute) || hour_minute == "0") {
        return None;
    }
    let (year, month_day, hour_minute): (u32, u32, u32) = (year.parse().ok()?, month_day.parse().ok()?, hour_minute.parse().ok()?);
    let (month, day, hour, minute) = (month_day / 100, month_day % 100, hour_minute / 100, hour_minute % 100);
    let days = match month {
        2 => 29,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    ((1..=days).contains(&day) && hour < 24 && minute < 60).then_some((year, month, day, hour, minute))
}

#[cfg(test)]
mod tests {
    use super::{VERSION, date_and_time};

    /// The version names the date and time it was made, and the changelog's
    /// newest entry is of that day.
    #[test]
    fn the_version_is_a_date_and_time() {
        let (year, month, day, _, _) = date_and_time(VERSION).unwrap_or_else(|| panic!("{VERSION} is not YYYY.MMDD.HHMM"));
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../CHANGELOG.md");
        let changelog = std::fs::read_to_string(&path).expect("CHANGELOG.md next to the workspace's Cargo.toml");
        let heading = format!("## [{VERSION}] – {year}-{month:02}-{day:02}");
        assert!(changelog.lines().any(|line| line == heading), "no heading {heading:?} in CHANGELOG.md");
    }

    #[test]
    fn versions_read_as_dates_and_times() {
        assert_eq!(date_and_time("2026.1205.1523"), Some((2026, 12, 5, 15, 23)));
        assert_eq!(date_and_time("2027.105.930"), Some((2027, 1, 5, 9, 30)));
        assert_eq!(date_and_time("2027.101.0"), Some((2027, 1, 1, 0, 0)));
        for wrong in ["0.1.0", "2026.1205", "2026.0105.0930", "2026.1305.1523", "2026.1232.1523", "2026.1205.2460", "2026.1205.1523.1"] {
            assert_eq!(date_and_time(wrong), None, "{wrong}");
        }
    }

    /// The newest entry of the changelog is this version: a version is not
    /// raised without saying what it brings.
    #[test]
    fn the_changelog_names_this_version() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../CHANGELOG.md");
        let changelog = std::fs::read_to_string(&path).expect("CHANGELOG.md next to the workspace's Cargo.toml");
        let newest = changelog
            .lines()
            .filter_map(|line| line.strip_prefix("## ["))
            .filter_map(|rest| rest.split_once(']').map(|(version, _)| version))
            .find(|version| version.chars().next().is_some_and(|c| c.is_ascii_digit()));
        assert_eq!(newest, Some(VERSION), "the newest version in CHANGELOG.md");
    }
}
