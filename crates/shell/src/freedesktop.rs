//! What the freedesktop.org desktops (GNOME, KDE, Xfce, Cinnamon, MATE …)
//! agree on, as plain text: `file://` URIs, the URI lists file managers
//! put on the clipboard, the command that opens a file.
//!
//! Compiled everywhere, so its tests run on every platform; only the Linux
//! backend uses it. Paths are bytes here, as Linux has them.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::fmt::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

/// The clipboard format GNOME's Files (Nautilus), Nemo, Caja and Thunar
/// read and write: `copy` or `cut`, then a URI per line.
pub(crate) const GNOME_COPIED_FILES: &str = "x-special/gnome-copied-files";
/// The list of URIs (RFC 2483) every file manager reads.
pub(crate) const URI_LIST: &str = "text/uri-list";
/// KDE's Dolphin marks a cut with `1` in this one, next to the URI list.
pub(crate) const KDE_CUT_SELECTION: &str = "application/x-kde-cutselection";

/// `file://` and the absolute path `path`, percent-encoded as GLib does it
/// (`g_filename_to_uri`, used by GNOME, Xfce, Cinnamon and MATE): all but
/// letters, digits and `!$&'()*+,-./:=@_~` – spaces, line breaks, `#`,
/// `%`, `;`, `?` and every byte beyond ASCII among them. The thumbnail
/// cache finds a file by exactly this text.
pub(crate) fn file_uri(path: &[u8]) -> String {
    let mut uri = String::with_capacity(7 + path.len());
    uri.push_str("file://");
    for &byte in path {
        if byte.is_ascii_alphanumeric() || b"!$&'()*+,-./:=@_~".contains(&byte) {
            uri.push(byte as char);
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

/// The path of a `file://` URI (on this computer: no host, or
/// `localhost`), percent-decoded; `None` for anything else.
pub(crate) fn path_of_uri(uri: &str) -> Option<Vec<u8>> {
    let rest = uri.strip_prefix("file://")?;
    let path = if rest.starts_with('/') { rest } else { rest.strip_prefix("localhost")? };
    if !path.starts_with('/') {
        return None;
    }
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut ix = 0;
    while ix < bytes.len() {
        let hex = |at: usize| bytes.get(at).and_then(|&b| (b as char).to_digit(16));
        match (bytes[ix], hex(ix + 1), hex(ix + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                ix += 3;
            }
            (byte, ..) => {
                out.push(byte);
                ix += 1;
            }
        }
    }
    Some(out)
}

/// A `text/uri-list`: a URI per line, each ended by CR LF.
pub(crate) fn uri_list(uris: &[String]) -> String {
    uris.iter().map(|uri| format!("{uri}\r\n")).collect()
}

/// The URIs of a `text/uri-list` (comments and empty lines left out).
pub(crate) fn parse_uri_list(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect()
}

/// An `x-special/gnome-copied-files`: `cut` or `copy`, then the URIs, a
/// line each.
pub(crate) fn gnome_copied_files(cut: bool, uris: &[String]) -> String {
    let mut text = String::from(if cut { "cut" } else { "copy" });
    for uri in uris {
        text.push('\n');
        text.push_str(uri);
    }
    text
}

/// Whether an `x-special/gnome-copied-files` was a cut, and its URIs;
/// `None` if it starts with neither `copy` nor `cut`.
pub(crate) fn parse_gnome_copied_files(text: &str) -> Option<(bool, Vec<String>)> {
    let mut lines = text.lines().map(str::trim);
    let cut = match lines.next()? {
        "cut" => true,
        "copy" => false,
        _ => return None,
    };
    Some((cut, lines.filter(|line| !line.is_empty()).map(str::to_string).collect()))
}

/// Whether Dolphin's `application/x-kde-cutselection` says cut.
pub(crate) fn kde_cut(text: &[u8]) -> bool {
    text.first() == Some(&b'1')
}

/// The files on a clipboard that offers the forms `offers`, each fetched
/// by `fetch` when needed: whether they are cut, and their URIs. GNOME's
/// form first, else the URI list (cut if Dolphin's mark says so); `None`
/// without either.
pub(crate) fn clipboard_uris(offers: &[String], mut fetch: impl FnMut(&str) -> Option<Vec<u8>>) -> Option<(bool, Vec<String>)> {
    let has = |form: &str| offers.iter().any(|offer| offer == form);
    if has(GNOME_COPIED_FILES) {
        return parse_gnome_copied_files(&String::from_utf8_lossy(&fetch(GNOME_COPIED_FILES)?));
    }
    if !has(URI_LIST) {
        return None;
    }
    let uris = parse_uri_list(&String::from_utf8_lossy(&fetch(URI_LIST)?));
    let cut = has(KDE_CUT_SELECTION) && fetch(KDE_CUT_SELECTION).is_some_and(|mark| kde_cut(&mark));
    Some((cut, uris))
}

/// `xdg-open` with `path`, started in its folder (a script with relative
/// paths finds what lies next to it), quiet but for its errors.
pub(crate) fn open_command(path: &Path) -> Command {
    let mut command = Command::new("xdg-open");
    command.arg(path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    if let Some(dir) = path.parent().filter(|dir| dir.is_dir()) {
        command.current_dir(dir);
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names with spaces, commas, `%`, `#`, line breaks and umlauts (UTF-8)
    /// go into a URI and come back as they were.
    #[test]
    fn file_uris_both_ways() {
        let path = "/home/jan/Bilder, alt/100% #1 é\nneu.txt".as_bytes();
        let uri = file_uri(path);
        assert_eq!(uri, "file:///home/jan/Bilder,%20alt/100%25%20%231%20%C3%A9%0Aneu.txt");
        // As GLib: these stay, `;` `?` `[` and the like do not.
        assert_eq!(file_uri(b"/a/!$&'()*+,-.:=@_~"), "file:///a/!$&'()*+,-.:=@_~");
        assert_eq!(file_uri(b"/a/;?[]{}|^`\"<>\\"), "file:///a/%3B%3F%5B%5D%7B%7D%7C%5E%60%22%3C%3E%5C");
        assert_eq!(path_of_uri(&uri).as_deref(), Some(path));
        // Bytes that are no UTF-8 at all, too.
        assert_eq!(path_of_uri(&file_uri(b"/tmp/\xff\xfe")).as_deref(), Some(&b"/tmp/\xff\xfe"[..]));
        assert_eq!(file_uri(b"/"), "file:///");
    }

    /// Only files on this computer are paths.
    #[test]
    fn uris_of_this_computer_only() {
        assert_eq!(path_of_uri("file:///a/b").as_deref(), Some(&b"/a/b"[..]));
        assert_eq!(path_of_uri("file://localhost/a%20b").as_deref(), Some(&b"/a b"[..]));
        assert_eq!(path_of_uri("file://nas/freigabe/x"), None);
        assert_eq!(path_of_uri("https://example.org/x"), None);
        assert_eq!(path_of_uri("sftp://host/x"), None);
        // A broken escape stays as it is.
        assert_eq!(path_of_uri("file:///a%2").as_deref(), Some(&b"/a%2"[..]));
    }

    /// The URI list as RFC 2483 has it: CR LF after each, comments left out
    /// when read.
    #[test]
    fn uri_lists() {
        let uris = vec!["file:///a".to_string(), "file:///b%20c".to_string()];
        let text = uri_list(&uris);
        assert_eq!(text, "file:///a\r\nfile:///b%20c\r\n");
        assert_eq!(parse_uri_list(&text), uris);
        assert_eq!(parse_uri_list("# von Dolphin\r\nfile:///x\n\n"), ["file:///x"]);
    }

    /// GNOME's list: copy or cut first, as Nautilus writes it and reads it.
    #[test]
    fn gnome_copied_files_both_ways() {
        let uris = vec!["file:///a".to_string(), "file:///b".to_string()];
        assert_eq!(gnome_copied_files(false, &uris), "copy\nfile:///a\nfile:///b");
        assert_eq!(gnome_copied_files(true, &uris), "cut\nfile:///a\nfile:///b");
        assert_eq!(parse_gnome_copied_files("cut\nfile:///a\nfile:///b\n"), Some((true, uris.clone())));
        assert_eq!(parse_gnome_copied_files("copy\r\nfile:///a\r\nfile:///b"), Some((false, uris)));
        assert_eq!(parse_gnome_copied_files("file:///a"), None);
        assert_eq!(parse_gnome_copied_files(""), None);
        assert!(kde_cut(b"1") && !kde_cut(b"0") && !kde_cut(b""));
    }

    /// A clipboard read as Nautilus, Dolphin and the rest fill it – over
    /// X11 or Wayland alike –, fetching only the forms needed.
    #[test]
    fn files_on_a_clipboard() {
        let read = |offers: &[&str], answers: &[(&str, &str)]| {
            let offers: Vec<String> = offers.iter().map(|offer| offer.to_string()).collect();
            let mut fetched = Vec::new();
            let found = clipboard_uris(&offers, |form| {
                fetched.push(form.to_string());
                answers.iter().find(|(name, _)| *name == form).map(|(_, text)| text.as_bytes().to_vec())
            });
            (found, fetched)
        };
        let uris = vec!["file:///a".to_string(), "file:///b%20c".to_string()];
        // Nautilus: its own form, which says cut or copy; the rest unasked.
        let nautilus = [GNOME_COPIED_FILES, URI_LIST, "text/plain"];
        let (found, fetched) = read(&nautilus, &[(GNOME_COPIED_FILES, "cut\nfile:///a\nfile:///b%20c"), (URI_LIST, "file:///x")]);
        assert_eq!((found, fetched), (Some((true, uris.clone())), vec![GNOME_COPIED_FILES.to_string()]));
        // Dolphin: the URI list, cut by its mark.
        let dolphin = [URI_LIST, KDE_CUT_SELECTION, "text/plain"];
        let (found, _) = read(&dolphin, &[(URI_LIST, "file:///a\r\nfile:///b%20c\r\n"), (KDE_CUT_SELECTION, "1")]);
        assert_eq!(found, Some((true, uris.clone())));
        let (found, _) = read(&dolphin, &[(URI_LIST, "file:///a\r\nfile:///b%20c\r\n"), (KDE_CUT_SELECTION, "0")]);
        assert_eq!(found, Some((false, uris.clone())));
        // A browser: a URI list, no mark – copied.
        let (found, fetched) = read(&[URI_LIST], &[(URI_LIST, "file:///a\nfile:///b%20c")]);
        assert_eq!((found, fetched), (Some((false, uris)), vec![URI_LIST.to_string()]), "no mark asked for that is not offered");
        // Text only, or a form offered but not handed over: no files.
        let (found, fetched) = read(&["text/plain", "UTF8_STRING"], &[]);
        assert_eq!((found, fetched.len()), (None, 0));
        assert_eq!(read(&[GNOME_COPIED_FILES], &[]).0, None);
    }

    /// xdg-open starts in the folder of what it opens (nothing is started
    /// here).
    #[test]
    fn opening_runs_in_its_folder() {
        let dir = std::env::temp_dir();
        let file = dir.join("skript.sh");
        let command = open_command(&file);
        assert_eq!(command.get_program(), "xdg-open");
        assert_eq!(command.get_args().collect::<Vec<_>>(), [file.as_os_str()]);
        assert_eq!(command.get_current_dir(), Some(dir.as_path()));
        assert_eq!(open_command(Path::new("gibt/es/nicht.txt")).get_current_dir(), None);
    }
}
