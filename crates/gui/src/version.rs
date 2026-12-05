//! The version: Cargo's, set once for all crates in the workspace's
//! Cargo.toml. Shown at the bottom of the settings card and in the file
//! properties of platzwart.exe (see build.rs); CHANGELOG.md tells what each
//! version brought.

/// This build's version, like `0.1.0`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::VERSION;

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
