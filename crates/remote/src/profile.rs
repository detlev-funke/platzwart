//! Host profiles: where to connect and as whom. Kept in `hosts.txt` in
//! Platzwart's settings folder; hosts from `~/.ssh/config` can be taken over.
//! Passwords are never stored.

use std::path::{Path, PathBuf};

/// How files are reached on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Protocol {
    /// The SFTP subsystem (almost every server has it).
    #[default]
    Sftp,
    /// Shell commands and `scp` – for hosts without SFTP (listing and
    /// searching with `find`, like the FISH protocol).
    Scp,
}

impl Protocol {
    /// As shown to the user: `SFTP`, `SCP`.
    pub fn name(self) -> &'static str {
        match self {
            Protocol::Sftp => "SFTP",
            Protocol::Scp => "SCP",
        }
    }
}

/// A host to connect to: where, as whom, and how files are reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    /// Shown in the tree; unique.
    pub name: String,
    /// Name or address of the host.
    pub host: String,
    /// The SSH port, usually 22.
    pub port: u16,
    /// Who to log in as; empty: the local user's name.
    pub user: String,
    /// A private key file; `None`: the agent, then `~/.ssh/id_*`.
    pub key_file: Option<PathBuf>,
    /// The folder opened first; `None`: the home folder.
    pub start_dir: Option<String>,
    /// SFTP, or shell commands and `scp`.
    pub protocol: Protocol,
}

impl Profile {
    /// A profile for port 22 and SFTP, with no key file, starting in the home folder.
    pub fn new(name: &str, host: &str, user: &str) -> Self {
        Self {
            name: name.into(),
            host: host.into(),
            port: 22,
            user: user.into(),
            key_file: None,
            start_dir: None,
            protocol: Protocol::Sftp,
        }
    }

    /// `user@host` (with `:port` when not 22).
    pub fn address(&self) -> String {
        let port = if self.port == 22 { String::new() } else { format!(":{}", self.port) };
        if self.user.is_empty() { format!("{}{port}", self.host) } else { format!("{}@{}{port}", self.user, self.host) }
    }
}

/// One profile per line, tab-separated:
/// `name  host  port  user  key file  start folder  protocol`.
pub fn to_text(profiles: &[Profile]) -> String {
    profiles
        .iter()
        .map(|p| {
            let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
            format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                clean(&p.name),
                clean(&p.host),
                p.port,
                clean(&p.user),
                p.key_file.as_ref().map(|k| clean(&k.to_string_lossy())).unwrap_or_default(),
                p.start_dir.as_deref().map(clean).unwrap_or_default(),
                p.protocol.name().to_lowercase(),
            )
        })
        .collect()
}

/// The profiles in a text as [`to_text`] writes it; lines without a name or host are skipped.
pub fn parse(text: &str) -> Vec<Profile> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            let field = |i: usize| fields.get(i).map(|f| f.trim()).unwrap_or_default();
            if field(0).is_empty() || field(1).is_empty() {
                return None;
            }
            Some(Profile {
                name: field(0).into(),
                host: field(1).into(),
                port: field(2).parse().unwrap_or(22),
                user: field(3).into(),
                key_file: Some(field(4)).filter(|k| !k.is_empty()).map(PathBuf::from),
                start_dir: Some(field(5)).filter(|d| !d.is_empty()).map(str::to_string),
                protocol: if field(6) == "scp" { Protocol::Scp } else { Protocol::Sftp },
            })
        })
        .collect()
}

/// The profiles in `file`; none if it cannot be read.
pub fn load(file: &Path) -> Vec<Profile> {
    std::fs::read_to_string(file).map(|t| parse(&t)).unwrap_or_default()
}

/// Writes `profiles` to `file`, creating its folder if needed.
pub fn save(file: &Path, profiles: &[Profile]) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(file, to_text(profiles))
}

/// The hosts of an OpenSSH config file (`Host` blocks without wildcards).
pub fn from_ssh_config(text: &str, home: &Path) -> Vec<Profile> {
    let mut profiles: Vec<Profile> = Vec::new();
    let mut current: Vec<usize> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = match line.split_once([' ', '\t', '=']) {
            Some((k, v)) => (k.to_lowercase(), v.trim().trim_start_matches('=').trim().trim_matches('"').to_string()),
            None => continue,
        };
        match key.as_str() {
            "host" => {
                current.clear();
                for alias in value.split_whitespace().filter(|a| !a.contains(['*', '?', '!'])) {
                    current.push(profiles.len());
                    profiles.push(Profile::new(alias, alias, ""));
                }
            }
            "match" => current.clear(),
            "hostname" => current.iter().for_each(|&i| profiles[i].host = value.clone()),
            "user" => current.iter().for_each(|&i| profiles[i].user = value.clone()),
            "port" => {
                if let Ok(port) = value.parse() {
                    current.iter().for_each(|&i| profiles[i].port = port);
                }
            }
            "identityfile" => {
                let path = match value.strip_prefix("~/").or_else(|| value.strip_prefix("~\\")) {
                    Some(rest) => home.join(rest),
                    None => PathBuf::from(&value),
                };
                current.iter().for_each(|&i| profiles[i].key_file = Some(path.clone()));
            }
            _ => {}
        }
    }
    profiles
}

#[cfg(test)]
mod tests {
    use super::{Profile, Protocol, from_ssh_config, parse, to_text};
    use std::path::{Path, PathBuf};

    #[test]
    fn profiles_round_trip() {
        let mut nas = Profile::new("NAS", "nas.local", "admin");
        nas.port = 2222;
        nas.key_file = Some(PathBuf::from("C:/keys/nas"));
        nas.start_dir = Some("/volume1/daten".into());
        let old = Profile { protocol: Protocol::Scp, ..Profile::new("Alt\tServer", "10.0.0.5", "root") };
        let text = to_text(&[nas.clone(), old]);
        let back = parse(&text);
        assert_eq!(back[0], nas);
        assert_eq!((back[1].name.as_str(), back[1].protocol), ("Alt Server", Protocol::Scp));
        assert_eq!(nas.address(), "admin@nas.local:2222");
        assert_eq!(Profile::new("x", "h", "").address(), "h");
    }

    #[test]
    fn hosts_from_the_ssh_config() {
        let config = "Host *\n  ServerAliveInterval 30\nHost web web2\n  HostName example.org\n  User deploy\n  Port 2200\n  IdentityFile ~/.ssh/deploy_ed25519\n\nHost pi\n  HostName=192.168.1.20\n  User pi\n";
        let profiles = from_ssh_config(config, Path::new("/home/me"));
        assert_eq!(profiles.len(), 3);
        assert_eq!((profiles[0].name.as_str(), profiles[0].host.as_str(), profiles[0].port), ("web", "example.org", 2200));
        assert_eq!(profiles[1].user, "deploy");
        assert_eq!(profiles[0].key_file.as_deref(), Some(Path::new("/home/me").join(".ssh/deploy_ed25519").as_path()));
        assert_eq!((profiles[2].host.as_str(), profiles[2].user.as_str()), ("192.168.1.20", "pi"));
    }
}
