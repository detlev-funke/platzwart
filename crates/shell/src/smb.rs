//! The network on Linux as the desktops reach it: SMB addresses
//! (`smb://server/share`), the folders GVfs shows its mounts as
//! (`smb-share:server=nas,share=daten`), and what `gio list` and
//! `smbclient -L` print. Plain text in and out – the programs and D-Bus are
//! the Linux backend's (`linux/network.rs`) – so it is tested everywhere.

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
}
