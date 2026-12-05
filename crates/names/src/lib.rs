//! Names from elsewhere – an SSH server's listing, a phone sending over
//! LocalSend, an entry in an archive – as names of files here.
//!
//! Such a name is not ours: it may hold `/`, `\` or `..` to leave the folder
//! it is meant for, `C:` to start somewhere else, `name:stream` for an NTFS
//! stream, a device name like `CON`, or end in a dot or space that Windows
//! drops (so it lands on another file). [`local_name`] turns it into one
//! plain name for one file in one folder – replacing what cannot be there
//! rather than refusing the name – and [`join`] puts it below a folder and
//! checks that it stays there.

use std::path::{Path, PathBuf};

/// `name` as the name of a file in a local folder, the same on every system:
/// path separators, `: * ? " < > |` and control characters become `_`, dots
/// and spaces at the end go, and a device name (`CON`, `nul.txt`, `COM1`…)
/// gets a `_` in front. `None` if nothing is left (`""`, `.`, `..`).
pub fn local_name(name: &str) -> Option<String> {
    let replaced: String = name
        .chars()
        .map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c })
        .collect();
    let trimmed = replaced.trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return None;
    }
    Some(if is_device(trimmed) { format!("_{trimmed}") } else { trimmed.to_string() })
}

/// `dir/name` with `name` made a [`local_name`]; `None` if nothing is left
/// of it, or if the result were not directly in `dir`.
pub fn join(dir: &Path, name: &str) -> Option<PathBuf> {
    let path = dir.join(local_name(name)?);
    (path.parent() == Some(dir)).then_some(path)
}

/// The names Windows keeps for devices, with or without an extension and
/// in any case: `CON`, `PRN`, `AUX`, `NUL`, `COM0`–`COM9`, `LPT0`–`LPT9`
/// (also with ¹²³), `CONIN$`, `CONOUT$`.
fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ').to_ascii_uppercase();
    match stem.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" => true,
        _ => {
            let mut chars = stem.chars();
            let prefix: String = chars.by_ref().take(3).collect();
            let rest: String = chars.collect();
            (prefix == "COM" || prefix == "LPT") && matches!(rest.as_str(), "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{join, local_name};
    use std::path::Path;

    #[test]
    fn plain_names_stay() {
        for name in ["Bericht.docx", "a b (2).txt", "über.png", ".gitignore", "COMMIT.txt", "console"] {
            assert_eq!(local_name(name).as_deref(), Some(name));
        }
    }

    #[test]
    fn what_cannot_be_there_is_replaced() {
        assert_eq!(local_name("../x.txt").as_deref(), Some(".._x.txt"));
        assert_eq!(local_name("a/b\\c").as_deref(), Some("a_b_c"));
        assert_eq!(local_name("C:x").as_deref(), Some("C_x"));
        assert_eq!(local_name("datei.txt:stream").as_deref(), Some("datei.txt_stream"));
        assert_eq!(local_name("a\u{0}b\nc").as_deref(), Some("a_b_c"));
        assert_eq!(local_name("wer?*\"<>|").as_deref(), Some("wer______"));
        assert_eq!(local_name("name. . ").as_deref(), Some("name"));
    }

    #[test]
    fn device_names_get_a_prefix() {
        for (name, safe) in [("CON", "_CON"), ("nul.txt", "_nul.txt"), ("Com1", "_Com1"), ("LPT9.log", "_LPT9.log"), ("aux .txt", "_aux .txt"), ("COM²", "_COM²")] {
            assert_eq!(local_name(name).as_deref(), Some(safe), "{name}");
        }
    }

    #[test]
    fn nothing_left() {
        for name in ["", ".", "..", "...", " ", ". ."] {
            assert_eq!(local_name(name), None, "{name:?}");
        }
    }

    #[test]
    fn join_stays_in_the_folder() {
        let dir = Path::new("ziel");
        assert_eq!(join(dir, "a.txt"), Some(dir.join("a.txt")));
        assert_eq!(join(dir, "../../x"), Some(dir.join(".._.._x")));
        assert_eq!(join(dir, "/etc/passwd"), Some(dir.join("_etc_passwd")));
        assert_eq!(join(dir, ".."), None);
    }
}
