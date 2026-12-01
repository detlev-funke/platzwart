//! Path helpers: base-relative archive names and the common base folder.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

/// The deepest folder that contains all `paths`, i.e. the common ancestor of their parent
/// folders. For a single path this is its parent folder (for a file: the folder it is in).
///
/// Returns `None` for an empty slice, for a path without a parent (a drive root) and when the
/// paths share no ancestor (different drives). Purely lexical, the file system is not
/// accessed; components are compared case-insensitively on Windows. The result is spelled like
/// the first path.
pub fn common_base(paths: &[PathBuf]) -> Option<PathBuf> {
    let (first, rest) = paths.split_first()?;
    let first_parent = parent(first)?;
    let mut common: Vec<Component<'_>> = first_parent.components().collect();
    for path in rest {
        let other = parent(path)?;
        let shared = common
            .iter()
            .zip(other.components())
            .take_while(|(a, b)| component_eq(**a, *b))
            .count();
        common.truncate(shared);
    }
    // A bare prefix like `C:` (without the root) is not a usable folder.
    if !common
        .iter()
        .any(|c| matches!(c, Component::RootDir | Component::Normal(_)))
    {
        return None;
    }
    Some(common.iter().collect())
}

fn parent(path: &Path) -> Option<&Path> {
    path.parent().filter(|p| !p.as_os_str().is_empty())
}

/// The components of `path` below `base`, or `None` when `path` is not `base` or below it (or
/// would leave it via `..`). Components are compared case-insensitively on Windows.
pub(crate) fn relative_components<'a>(path: &'a Path, base: &Path) -> Option<Vec<&'a OsStr>> {
    let mut rest = path.components();
    for b in base.components() {
        if b == Component::CurDir {
            continue;
        }
        let c = rest.by_ref().find(|c| *c != Component::CurDir)?;
        if !component_eq(c, b) {
            return None;
        }
    }
    let mut out = Vec::new();
    for c in rest {
        match c {
            Component::Normal(name) => out.push(name),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

/// Whether two paths are the same (lexically; case-insensitive on Windows).
pub(crate) fn path_eq(a: &Path, b: &Path) -> bool {
    a == b || {
        let mut a = a.components();
        let mut b = b.components();
        loop {
            match (a.next(), b.next()) {
                (None, None) => break true,
                (Some(x), Some(y)) if component_eq(x, y) => {}
                _ => break false,
            }
        }
    }
}

/// A key for detecting duplicates among archive names (lower-cased on Windows).
pub(crate) fn name_key(name: &str) -> String {
    if cfg!(windows) {
        name.to_lowercase()
    } else {
        name.to_owned()
    }
}

fn component_eq(a: Component<'_>, b: Component<'_>) -> bool {
    if cfg!(windows) {
        match (a, b) {
            (Component::Normal(x), Component::Normal(y)) => os_eq_ignore_case(x, y),
            (Component::Prefix(x), Component::Prefix(y)) => {
                os_eq_ignore_case(x.as_os_str(), y.as_os_str())
            }
            _ => a == b,
        }
    } else {
        a == b
    }
}

fn os_eq_ignore_case(a: &OsStr, b: &OsStr) -> bool {
    if a == b {
        return true;
    }
    match (a.to_str(), b.to_str()) {
        (Some(a), Some(b)) => a
            .chars()
            .flat_map(char::to_lowercase)
            .eq(b.chars().flat_map(char::to_lowercase)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[cfg(windows)]
    #[test]
    fn relative_components_windows() {
        let base = p(r"C:\Users\Anna\Docs");
        let rel = relative_components(Path::new(r"c:\users\anna\docs\Sub\Datei.txt"), &base);
        assert_eq!(rel, Some(vec![OsStr::new("Sub"), OsStr::new("Datei.txt")]));
        assert_eq!(
            relative_components(Path::new(r"C:\Users\Anna\Docs"), &base),
            Some(vec![])
        );
        assert_eq!(
            relative_components(Path::new(r"C:\Users\Anna\Docs\..\x"), &base),
            None
        );
        assert_eq!(
            relative_components(Path::new(r"C:\Users\Anna\Docsx\a"), &base),
            None
        );
        assert_eq!(
            relative_components(Path::new(r"D:\Users\Anna\Docs\a"), &base),
            None
        );
        assert!(path_eq(Path::new(r"C:\A\b.zip"), Path::new(r"c:\a\B.ZIP")));
    }

    #[cfg(unix)]
    #[test]
    fn relative_components_unix() {
        let base = p("/home/anna");
        let rel = relative_components(Path::new("/home/anna/a/b.txt"), &base);
        assert_eq!(rel, Some(vec![OsStr::new("a"), OsStr::new("b.txt")]));
        assert_eq!(relative_components(Path::new("/home/Anna/a"), &base), None);
        assert_eq!(
            relative_components(Path::new("/home/anna/../x"), &base),
            None
        );
    }
}
