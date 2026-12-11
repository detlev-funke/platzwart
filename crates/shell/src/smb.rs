//! The network on Linux as the desktops reach it: SMB addresses
//! (`smb://server/share`), the folders GVfs shows its mounts as
//! (`smb-share:server=nas,share=daten`), and what `gio list` and
//! `smbclient -L` print. Plain text in and out – the programs and D-Bus are
//! the Linux backend's (`linux/network.rs`) – so it is tested everywhere.
//! The macOS backend takes the escaping (see `smbfs.rs`).

#![cfg_attr(target_os = "macos", allow(dead_code))]

/// What may stand unescaped in a part of an address (as GLib has it).
const KEPT: &[u8] = b"-._~!$&'()*+,;=:@";

/// `text` escaped for one part of an address: `%20` for a space and so on.
pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for &byte in text.as_bytes() {
        if byte.is_ascii_alphanumeric() || KEPT.contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `%XX` turned back; `None` where one is broken or the text no UTF-8.
fn unescape(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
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

/// The address of a computer's shares, `smb://server/`.
pub(crate) fn server_uri(server: &str) -> String {
    format!("smb://{}/", escape(server))
}

/// The address of a share, `smb://server/share/`.
pub(crate) fn share_uri(server: &str, share: &str) -> String {
    format!("smb://{}/{}/", escape(server), escape(share))
}

/// Computer and share of a folder GVfs shows a mounted share as:
/// `smb-share:server=nas,share=daten` (more keys may follow, values escaped
/// like an address). `None` for every other kind of mount.
pub(crate) fn gvfs_share(name: &str) -> Option<(String, String)> {
    let keys = name.strip_prefix("smb-share:")?;
    let (mut server, mut share) = (None, None);
    for pair in keys.split(',') {
        match pair.split_once('=') {
            Some(("server", value)) => server = Some(unescape(value)?),
            Some(("share", value)) => share = Some(unescape(value)?),
            _ => {}
        }
    }
    Some((server.filter(|s| !s.is_empty())?, share.filter(|s| !s.is_empty())?))
}

/// The shares `gio list smb://server/` prints, one name a line – without
/// the hidden ones (`C$`).
pub(crate) fn gio_shares(output: &str) -> Vec<String> {
    output.lines().map(str::trim).filter(|name| !name.is_empty() && !name.ends_with('$')).map(str::to_string).collect()
}

/// The folders shared in what `smbclient -g -L` prints (`Disk|name|comment`;
/// printers and `IPC$` left out, as are hidden shares).
pub(crate) fn smbclient_shares(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('|');
            (fields.next()? == "Disk").then(|| fields.next()).flatten()
        })
        .filter(|name| !name.is_empty() && !name.ends_with('$'))
        .map(str::to_string)
        .collect()
}

/// What a program said when it failed: its last line that says anything.
pub(crate) fn complaint(stderr: &str) -> Option<String> {
    stderr.lines().map(str::trim).rfind(|line| !line.is_empty()).map(str::to_string)
}

/// What `gio mount` asks for, in the C locale: a line without its newline,
/// `User [jan]: `, `Domain [WORKGROUP]: `, `Password: ` – or anything
/// else ending so (a question).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Prompt {
    User,
    Domain,
    Password,
    Other,
}

/// The prompt `output` (all `gio mount` printed so far) ends with, if any.
pub(crate) fn prompt(output: &str) -> Option<Prompt> {
    let line = output.rsplit('\n').next()?;
    let label = line.strip_suffix(": ")?;
    let label = label.split_once(" [").map_or(label, |(label, _)| label);
    Some(match label.trim() {
        "User" => Prompt::User,
        "Domain" => Prompt::Domain,
        "Password" => Prompt::Password,
        _ => Prompt::Other,
    })
}

/// The answers to `gio mount`'s prompts: from the login, each once. Without
/// a login, to a question, or asked again (the login was not taken): none
/// – the mount gives up.
pub(crate) struct Answers<'a> {
    login: Option<&'a crate::Login>,
    asked: Vec<Prompt>,
    wanted: bool,
    refused: bool,
}

impl<'a> Answers<'a> {
    pub(crate) fn new(login: Option<&'a crate::Login>) -> Self {
        Answers { login, asked: Vec::new(), wanted: false, refused: false }
    }

    /// The line to type, or `None`: give up.
    pub(crate) fn answer(&mut self, prompt: Prompt) -> Option<String> {
        self.wanted = true;
        let login = self.login?;
        if prompt == Prompt::Other || self.asked.contains(&prompt) {
            self.refused = true;
            return None;
        }
        self.asked.push(prompt);
        Some(match prompt {
            Prompt::User => login.user.clone(),
            // Empty: what it suggests (WORKGROUP).
            Prompt::Domain => login.domain.clone(),
            Prompt::Password => login.password.clone(),
            Prompt::Other => return None,
        })
    }

    /// A login was asked for.
    pub(crate) fn wanted(&self) -> bool {
        self.wanted
    }

    /// The login given was asked for again: not taken.
    pub(crate) fn refused(&self) -> bool {
        self.refused
    }
}

/// Whether `smbclient` failed for want of a login (or a right one).
pub(crate) fn smbclient_wants_login(output: &str) -> bool {
    const STATUSES: [&str; 9] = [
        "NT_STATUS_ACCESS_DENIED",
        "NT_STATUS_LOGON_FAILURE",
        "NT_STATUS_WRONG_PASSWORD",
        "NT_STATUS_NO_SUCH_USER",
        "NT_STATUS_ACCOUNT_DISABLED",
        "NT_STATUS_ACCOUNT_LOCKED_OUT",
        "NT_STATUS_ACCOUNT_RESTRICTION",
        "NT_STATUS_PASSWORD_EXPIRED",
        "NT_STATUS_LOGON_TYPE_NOT_GRANTED",
    ];
    STATUSES.iter().any(|status| output.contains(status))
}

/// How a login for `host` is kept in the keyring so GVfs finds it, as it
/// keeps its own (libsecret's `org.gnome.keyring.NetworkPassword`: GVfs
/// looks by server and protocol, and the user and domain it knows).
pub(crate) fn keyring_item(host: &str, login: &crate::Login) -> (String, std::collections::HashMap<String, String>) {
    let host = host.to_lowercase();
    let mut attributes: std::collections::HashMap<String, String> = [
        ("xdg:schema", "org.gnome.keyring.NetworkPassword"),
        ("protocol", "smb"),
        ("server", &host),
        ("user", &login.user),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value.to_string()))
    .collect();
    if !login.domain.is_empty() {
        attributes.insert("domain".into(), login.domain.clone());
    }
    let who = if login.domain.is_empty() { login.user.clone() } else { format!("{};{}", login.domain, login.user) };
    (format!("smb://{}@{host}/", escape(&who)), attributes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(server_uri("nas.local"), "smb://nas.local/");
        assert_eq!(share_uri("NAS", "Meine Fotos"), "smb://NAS/Meine%20Fotos/");
        assert_eq!(share_uri("nas", "Küche/1#?"), "smb://nas/K%C3%BCche%2F1%23%3F/");
        assert_eq!(share_uri("nas", "c$"), "smb://nas/c$/");
    }

    #[test]
    fn mounts_of_gvfs() {
        assert_eq!(gvfs_share("smb-share:server=nas,share=daten"), Some(("nas".into(), "daten".into())));
        assert_eq!(
            gvfs_share("smb-share:domain=WORKGROUP,server=nas.local,share=meine%20fotos,user=jan"),
            Some(("nas.local".into(), "meine fotos".into()))
        );
        assert_eq!(gvfs_share("smb-share:server=nas,share=a%2Cb"), Some(("nas".into(), "a,b".into())));
        for name in ["sftp:host=server,user=jan", "smb-server:server=nas", "smb-share:server=nas", "smb-share:share=x", "smb-share:server=nas,share=%ZZ", "mtp:host=Phone"] {
            assert_eq!(gvfs_share(name), None, "{name}");
        }
    }

    #[test]
    fn shares_as_the_programs_list_them() {
        assert_eq!(gio_shares("daten\nFotos\n\nIPC$\nprint$\n  Musik \n"), ["daten", "Fotos", "Musik"]);
        let listed = "Disk|daten|Alles\nDisk|Fotos|\nIPC|IPC$|IPC Service (Samba)\nPrinter|Laser|HP\nDisk|admin$|\nWorkgroup|WORKGROUP|NAS\n";
        assert_eq!(smbclient_shares(listed), ["daten", "Fotos"]);
        assert_eq!(complaint("gio: smb://nas/: Zugriff verweigert\n\n"), Some("gio: smb://nas/: Zugriff verweigert".into()));
        assert_eq!(complaint("  \n"), None);
    }

    #[test]
    fn prompts_of_gio_mount() {
        assert_eq!(prompt("User [jan]: "), Some(Prompt::User));
        assert_eq!(prompt("Authentication Required\nEnter user and password for share “daten” on “nas”:\nUser: "), Some(Prompt::User));
        assert_eq!(prompt("jan\nDomain [WORKGROUP]: "), Some(Prompt::Domain));
        assert_eq!(prompt("Password: "), Some(Prompt::Password));
        assert_eq!(prompt("Choice [0]: "), Some(Prompt::Other));
        // Said, not asked; or not all there yet.
        assert_eq!(prompt("Password: \n"), None);
        assert_eq!(prompt("Pass"), None);
        assert_eq!(prompt(""), None);
    }

    #[test]
    fn answers_to_gio_mount() {
        let login = crate::Login::typed(r"BUERO\jan", "geheim", false);
        let mut answers = Answers::new(Some(&login));
        assert_eq!(answers.answer(Prompt::User).as_deref(), Some("jan"));
        assert_eq!(answers.answer(Prompt::Domain).as_deref(), Some("BUERO"));
        assert_eq!(answers.answer(Prompt::Password).as_deref(), Some("geheim"));
        assert!(answers.wanted() && !answers.refused());
        // Asked again: the password was wrong.
        assert_eq!(answers.answer(Prompt::User), None);
        assert!(answers.refused());
        // Questions are not answered.
        let mut answers = Answers::new(Some(&login));
        assert_eq!(answers.answer(Prompt::Other), None);
        assert!(answers.refused());
        // Without a login: nothing, and a login is wanted.
        let mut answers = Answers::new(None);
        assert!(!answers.wanted());
        assert_eq!(answers.answer(Prompt::Password), None);
        assert!(answers.wanted() && !answers.refused());
    }

    #[test]
    fn logins_typed_and_kept() {
        let login = crate::Login::typed(r" BUERO\jan ", "pw ", true);
        assert_eq!((login.domain.as_str(), login.user.as_str(), login.password.as_str()), ("BUERO", "jan", "pw "));
        assert_eq!(login.qualified(), r"BUERO\jan");
        assert_eq!(crate::Login::typed("WORKGROUP/jan", "", false).domain, "WORKGROUP");
        let upn = crate::Login::typed("jan@firma.de", "x", false);
        assert_eq!((upn.domain.as_str(), upn.qualified().as_str()), ("", "jan@firma.de"));
        assert_eq!(crate::Login::typed(r"\jan", "", false).user, r"\jan");
        assert!(!format!("{login:?}").contains("pw"), "no password in logs");

        let (label, attributes) = keyring_item("NAS.local", &login);
        assert_eq!(label, "smb://BUERO;jan@nas.local/");
        let mut pairs: Vec<_> = attributes.iter().map(|(k, v)| format!("{k}={v}")).collect();
        pairs.sort();
        assert_eq!(pairs, ["domain=BUERO", "protocol=smb", "server=nas.local", "user=jan", "xdg:schema=org.gnome.keyring.NetworkPassword"]);
        let (label, attributes) = keyring_item("nas", &crate::Login::typed("jan", "x", true));
        assert_eq!(label, "smb://jan@nas/");
        assert!(!attributes.contains_key("domain"));

        assert!(smbclient_wants_login("session setup failed: NT_STATUS_LOGON_FAILURE"));
        assert!(smbclient_wants_login("tree connect failed: NT_STATUS_ACCESS_DENIED\n"));
        assert!(!smbclient_wants_login("Connection to nas failed (Error NT_STATUS_HOST_UNREACHABLE)"));
    }
}
