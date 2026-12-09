//! The network as Explorer shows it: computers, their shares, and the
//! folders on them – reached by UNC paths (`\\server\share\folder`).
//!
//! In the tree everything of the network hangs below one top-level folder
//! named [`NETWORK`] (`\\`): the computers below it, their shares below
//! them. So the path of a share is simply `\\` + `server` + `share`. Those
//! folders are read only when opened, one level at a time (see
//! [`FsTree::list_on_demand`](crate::FsTree::list_on_demand)); finding the
//! computers and their shares is up to the platform (the shell crate).

use std::path::PathBuf;

/// The name of the network's folder in the tree: all UNC paths start so.
pub const NETWORK: &str = r"\\";

/// Characters that cannot be part of a computer's or a share's name.
const NOT_IN_NAMES: &[char] = &['<', '>', ':', '"', '|', '?', '*'];

/// A UNC path taken apart: `\\server\share\folder` is `[server, share,
/// folder]`, `\\` alone the network itself (no parts).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UncPath {
    parts: Vec<String>,
}

/// What a UNC path stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetPlace {
    /// `\\`: the computers of the network.
    Network,
    /// `\\server`: its shares.
    Computer,
    /// `\\server\share`.
    Share,
    /// `\\server\share\folder…`.
    Inside,
}

impl UncPath {
    /// Reads `\\server\share\…` – with `/` as well as `\`, or in the long
    /// form `\\?\UNC\server\share\…`, or as Linux desktops write it,
    /// `smb://server/share/…` (escaped like a URI: `%20` for a space; a
    /// user before `@` left out). `None` for anything else, also for device
    /// paths (`\\.\…`, `\\?\C:\…`) and for names no computer or share can
    /// have.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Some(scheme) = text.get(..6)
            && scheme.eq_ignore_ascii_case("smb://")
        {
            let mut parts = text[6..].split('/').filter(|p| !p.is_empty());
            let server = parts.next().map(|host| host.rsplit_once('@').map_or(host, |(_, host)| host));
            let parts: Option<Vec<String>> = server.into_iter().chain(parts).map(unescape).collect();
            return Self::checked(parts?);
        }
        let is_sep = |c: char| c == '\\' || c == '/';
        let mut chars = text.chars();
        if !(chars.next().is_some_and(is_sep) && chars.next().is_some_and(is_sep)) {
            return None;
        }
        let rest = &text[2..];
        // The long form: \\?\UNC\server\share.
        let rest = match rest.strip_prefix(['?', '.']) {
            Some(device) => {
                let device = device.strip_prefix(is_sep)?;
                let (unc, after) = device.split_at_checked(3)?;
                if !unc.eq_ignore_ascii_case("UNC") || !(after.is_empty() || after.starts_with(is_sep)) {
                    return None;
                }
                after
            }
            None => rest,
        };
        Self::checked(rest.split(is_sep).filter(|p| !p.is_empty()).map(str::to_string).collect())
    }

    /// `parts` if each can be the name of a computer, share or folder.
    fn checked(parts: Vec<String>) -> Option<Self> {
        let valid = |p: &String| p != "." && p != ".." && !p.contains(NOT_IN_NAMES) && !p.chars().any(char::is_control);
        parts.iter().all(valid).then_some(Self { parts })
    }

    /// The names after `\\`: computer, share, folders.
    pub fn parts(&self) -> &[String] {
        &self.parts
    }

    /// The computer: `server` in `\\server\share`.
    pub fn server(&self) -> Option<&str> {
        self.parts.first().map(String::as_str)
    }

    /// The share: `share` in `\\server\share`.
    pub fn share(&self) -> Option<&str> {
        self.parts.get(1).map(String::as_str)
    }

    /// What the path stands for: the network, a computer, a share or a folder on one.
    pub fn place(&self) -> NetPlace {
        match self.parts.len() {
            0 => NetPlace::Network,
            1 => NetPlace::Computer,
            2 => NetPlace::Share,
            _ => NetPlace::Inside,
        }
    }

    /// `\\server\share`, the folder that can be read (not for the network
    /// or a computer).
    pub fn share_path(&self) -> Option<PathBuf> {
        (self.parts.len() >= 2).then(|| PathBuf::from(format!(r"\\{}\{}", self.parts[0], self.parts[1])))
    }

    /// The path written the usual way: `\\server\share\folder`.
    pub fn path(&self) -> PathBuf {
        PathBuf::from(format!(r"\\{}", self.parts.join(r"\")))
    }
}

/// A part of a URI with its `%XX` turned back into what they stand for;
/// `None` if one is broken or the result is no UTF-8.
fn unescape(part: &str) -> Option<String> {
    let bytes = part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut ix = 0;
    while ix < bytes.len() {
        if bytes[ix] == b'%' {
            let hex = std::str::from_utf8(bytes.get(ix + 1..ix + 3)?).ok().filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            ix += 3;
        } else {
            out.push(bytes[ix]);
            ix += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Shares whose name ends in `$` are hidden (`C$`, `ADMIN$`, `IPC$`):
/// Explorer does not list them, but they can be opened by name.
pub fn is_hidden_share(name: &str) -> bool {
    name.ends_with('$')
}

/// Names as listed: without empty ones and doubles (case does not count),
/// sorted like Explorer, case-insensitively.
pub fn tidy_names(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut names: Vec<String> = names.into_iter().map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).collect();
    names.sort_by_cached_key(|n| n.to_lowercase());
    names.dedup_by(|a, b| a.to_lowercase() == b.to_lowercase());
    names
}

/// The computers among the network's entries as the shell names them:
/// `\\NAME` is a computer; media players, routers and the like have other
/// names and are left out.
pub fn computer_names(parsing_names: impl IntoIterator<Item = String>) -> Vec<String> {
    tidy_names(
        parsing_names
            .into_iter()
            .filter_map(|name| UncPath::parse(&name).filter(|unc| unc.place() == NetPlace::Computer))
            .filter_map(|unc| unc.server().map(str::to_string)),
    )
}

/// The computers of network paths (`\\NAS\Daten` → `nas`), in lower case,
/// each once; anything else left out.
pub fn servers_of(remotes: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut servers: Vec<String> = remotes.into_iter().filter_map(|r| UncPath::parse(&r)?.server().map(str::to_lowercase)).collect();
    servers.sort();
    servers.dedup();
    servers
}

/// How Explorer names a network drive after what it is connected to:
/// `Daten (\\NAS)` for `\\NAS\Daten`, `Fotos (\\NAS\Daten)` for
/// `\\NAS\Daten\Fotos`. `None` if `remote` is no share.
pub fn network_drive_name(remote: &str) -> Option<String> {
    let unc = UncPath::parse(remote)?;
    let (last, before) = unc.parts.split_last()?;
    (unc.parts.len() >= 2).then(|| format!(r"{last} (\\{})", before.join(r"\")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(text: &str) -> Option<Vec<String>> {
        UncPath::parse(text).map(|u| u.parts().to_vec())
    }

    #[test]
    fn unc_paths_are_taken_apart() {
        assert_eq!(parts(r"\\NAS\Daten\Fotos\2024"), Some(vec!["NAS".into(), "Daten".into(), "Fotos".into(), "2024".into()]));
        assert_eq!(parts(r"\\NAS"), Some(vec!["NAS".into()]));
        assert_eq!(parts(r"\\NAS\"), Some(vec!["NAS".into()]));
        assert_eq!(parts(r"\\"), Some(vec![]));
        // Slashes, mixed, doubled; blanks around the whole.
        assert_eq!(parts("  //nas/daten\\a//b/  "), Some(vec!["nas".into(), "daten".into(), "a".into(), "b".into()]));
        // The long form.
        assert_eq!(parts(r"\\?\UNC\nas\daten\a"), Some(vec!["nas".into(), "daten".into(), "a".into()]));
        assert_eq!(parts(r"\\?\unc\192.168.1.10\c$"), Some(vec!["192.168.1.10".into(), "c$".into()]));
        // No UNC paths.
        for text in [r"C:\Daten", r"\Daten", "Daten", r"\\?\C:\Daten", r"\\.\COM1", r"\\?\UNCX\a", "", r"\\nas\da:ten", r"\\nas\..\x", r"\\nas?"] {
            assert_eq!(parts(text), None, "{text}");
        }
    }

    /// As Linux desktops write the network: `smb://server/share/…`.
    #[test]
    fn smb_addresses_are_taken_apart() {
        let v = |list: &[&str]| Some(list.iter().map(|p| p.to_string()).collect::<Vec<_>>());
        assert_eq!(parts("smb://nas/Daten/Meine%20Fotos/"), v(&["nas", "Daten", "Meine Fotos"]));
        assert_eq!(parts(" SMB://NAS "), v(&["NAS"]));
        assert_eq!(parts("smb://"), v(&[]));
        assert_eq!(parts("smb://jan@nas.local/daten"), v(&["nas.local", "daten"]));
        assert_eq!(parts("smb://nas/K%C3%BCche%24"), v(&["nas", "Küche$"]));
        for text in ["smb://nas/%ZZ", "smb://nas/%FF", "smb://nas:445/daten", "smb://nas/%2E%2E/x", "smbx://nas", "smb:/nas"] {
            assert_eq!(parts(text), None, "{text}");
        }
        assert_eq!(UncPath::parse("smb://nas/daten").unwrap().path(), std::path::Path::new(r"\\nas\daten"));
    }

    #[test]
    fn what_a_unc_path_stands_for() {
        let place = |t: &str| UncPath::parse(t).unwrap().place();
        assert_eq!(place(r"\\"), NetPlace::Network);
        assert_eq!(place(r"\\nas"), NetPlace::Computer);
        assert_eq!(place(r"\\nas\daten"), NetPlace::Share);
        assert_eq!(place(r"\\nas\daten\fotos"), NetPlace::Inside);
        let unc = UncPath::parse("//nas/daten/fotos/").unwrap();
        assert_eq!((unc.server(), unc.share()), (Some("nas"), Some("daten")));
        assert_eq!(unc.share_path(), Some(PathBuf::from(r"\\nas\daten")));
        assert_eq!(unc.path(), PathBuf::from(r"\\nas\daten\fotos"));
        assert_eq!(UncPath::parse(r"\\nas").unwrap().share_path(), None);
        assert_eq!(UncPath::parse(r"\\nas").unwrap().path(), PathBuf::from(r"\\nas"));
    }

    #[test]
    fn computers_among_the_network_entries() {
        let found = ["\\\\NAS", "\\\\pc-2", "uuid:1234-5678", "\\\\nas", "\\\\NAS\\Daten", "", "\\\\Alpha", "\\\\Drucker\\HP"].map(String::from);
        assert_eq!(computer_names(found), ["Alpha", "NAS", "pc-2"]);
        assert!(is_hidden_share("ADMIN$") && !is_hidden_share("Daten"));
        assert_eq!(tidy_names(["b", "A", " a ", "", "B"].map(String::from)), ["A", "b"]);
    }

    #[test]
    fn servers_of_network_drives() {
        let remotes = [r"\\NAS\Daten", r"\\nas\Fotos", r"\\Server2\x\y", r"C:\Daten", r"\\", r"\\.\pipe\x", ""];
        assert_eq!(servers_of(remotes.map(String::from)), ["nas", "server2"]);
    }

    #[test]
    fn network_drives_are_named_like_explorer() {
        assert_eq!(network_drive_name(r"\\NAS\Daten").as_deref(), Some(r"Daten (\\NAS)"));
        assert_eq!(network_drive_name(r"\\NAS\Daten\Fotos").as_deref(), Some(r"Fotos (\\NAS\Daten)"));
        assert_eq!(network_drive_name(r"\\NAS"), None);
        assert_eq!(network_drive_name(r"C:\Daten"), None);
    }
}
