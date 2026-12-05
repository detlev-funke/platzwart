//! Encryption with GnuPG: the `gpg` program installed (Gpg4win, GnuPG from
//! Git for Windows, Homebrew …) does the work; this module finds it, lists
//! and manages its keys and encrypts and decrypts files with it.
//!
//! Passwords never go through a window of GnuPG: they are handed over on
//! standard input (`--pinentry-mode loopback`), so the app asks for them
//! itself. No console window appears.

use std::ffi::OsString;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A key of the key ring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    /// The full fingerprint, as hex digits.
    pub fingerprint: String,
    /// `Name (comment) <mail>`, the primary one first.
    pub user_ids: Vec<String>,
    /// Seconds since 1970.
    pub created: i64,
    /// When it expires, seconds since 1970; `None`: never.
    pub expires: Option<i64>,
    /// The secret key is there too: files encrypted for it can be opened.
    pub secret: bool,
    /// It can encrypt (valid, not revoked or expired, with an encryption key).
    pub can_encrypt: bool,
}

impl Key {
    /// The primary user id; empty if it has none.
    pub fn name(&self) -> &str {
        self.user_ids.first().map_or("", String::as_str)
    }

    /// The last 16 hex digits, as GnuPG shows a key's id.
    pub fn short_id(&self) -> &str {
        &self.fingerprint[self.fingerprint.len().saturating_sub(16)..]
    }
}

/// How a file is encrypted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Encryption {
    /// For these keys (fingerprints): their secret keys open it.
    Keys(Vec<String>),
    /// With a password.
    Password(String),
}

/// The `gpg` program and the key ring it uses.
#[derive(Debug, Clone)]
pub struct Gpg {
    program: PathBuf,
    /// Its home (key ring); `None`: its own default.
    home: Option<PathBuf>,
}

impl Gpg {
    /// The installed `gpg`: Gpg4win, then the one on the PATH, then Git's.
    pub fn find() -> Option<Gpg> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        #[cfg(windows)]
        {
            for var in ["ProgramFiles(x86)", "ProgramFiles"] {
                if let Some(dir) = std::env::var_os(var) {
                    candidates.push(PathBuf::from(dir).join("GnuPG\\bin\\gpg.exe"));
                }
            }
        }
        #[cfg(not(windows))]
        candidates.extend(["/opt/homebrew/bin/gpg", "/usr/local/bin/gpg", "/usr/bin/gpg"].map(PathBuf::from));
        let program = if cfg!(windows) { "gpg.exe" } else { "gpg" };
        if let Some(paths) = std::env::var_os("PATH") {
            candidates.extend(std::env::split_paths(&paths).map(|dir| dir.join(program)));
        }
        #[cfg(windows)]
        if let Some(dir) = std::env::var_os("ProgramFiles") {
            candidates.push(PathBuf::from(dir).join("Git\\usr\\bin\\gpg.exe"));
        }
        candidates.into_iter().find(|p| p.is_file()).map(|program| Gpg { program, home: None })
    }

    /// `program` with its key ring in `home` (tests).
    pub fn with_home(program: PathBuf, home: PathBuf) -> Gpg {
        Gpg { program, home: Some(home) }
    }

    /// Where the `gpg` program is.
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// A path as this gpg understands it: GnuPG built for MSYS (Git for
    /// Windows) takes `C:\a\b` for a relative path and wants `/c/a/b`.
    fn path_arg(&self, path: &Path) -> OsString {
        let msys = cfg!(windows) && self.program.with_file_name("msys-2.0.dll").exists();
        if !msys {
            return path.as_os_str().to_os_string();
        }
        msys_path(&path.to_string_lossy()).into()
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        if let Some(home) = &self.home {
            command.arg("--homedir").arg(self.path_arg(home));
        }
        command.args(["--batch", "--no-tty", "--yes", "--with-colons", "--fixed-list-mode"]);
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        command
    }

    /// Runs gpg; `input` goes to its standard input. Its error text becomes
    /// the error.
    fn run(&self, mut command: Command, input: Option<&str>) -> io::Result<String> {
        if input.is_some() {
            command.stdin(Stdio::piped());
        }
        let mut child = command.spawn()?;
        if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
            stdin.write_all(input.as_bytes())?;
            stdin.write_all(b"\n")?;
        }
        let output = child.wait_with_output()?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        let errors = String::from_utf8_lossy(&output.stderr);
        let message = errors
            .lines()
            .map(|l| l.trim().trim_start_matches("gpg: ").trim())
            .rfind(|l| !l.is_empty())
            .unwrap_or("gpg failed")
            .to_string();
        Err(io::Error::other(message))
    }

    /// The keys of the key ring (public keys, marked where the secret key is there too).
    pub fn keys(&self) -> io::Result<Vec<Key>> {
        let mut command = self.command();
        command.arg("--list-keys");
        let mut keys = parse_keys(&self.run(command, None)?);
        let mut command = self.command();
        command.arg("--list-secret-keys");
        let secret: Vec<String> = parse_keys(&self.run(command, None)?).into_iter().map(|k| k.fingerprint).collect();
        for key in &mut keys {
            key.secret = secret.contains(&key.fingerprint);
        }
        Ok(keys)
    }

    /// Imports the keys in `file` (public or secret, armored or binary).
    pub fn import(&self, file: &Path) -> io::Result<()> {
        let mut command = self.command();
        command.arg("--import").arg(self.path_arg(file));
        self.run(command, None).map(drop)
    }

    /// Writes the public key `fingerprint` to `file` (armored text, to give away).
    pub fn export(&self, fingerprint: &str, file: &Path) -> io::Result<()> {
        let mut command = self.command();
        command.arg("--armor").arg("--output").arg(self.path_arg(file)).arg("--export").arg(fingerprint);
        self.run(command, None)?;
        if file.metadata().is_ok_and(|m| m.len() > 0) {
            Ok(())
        } else {
            Err(io::Error::new(io::ErrorKind::NotFound, "no such key"))
        }
    }

    /// Makes a new key pair for "`name` <`email`>", protected by `password`,
    /// valid without end.
    pub fn generate(&self, name: &str, email: &str, password: &str) -> io::Result<()> {
        let user_id = if email.is_empty() { name.to_string() } else { format!("{name} <{email}>") };
        let mut command = self.command();
        command
            .args(["--pinentry-mode", "loopback", "--passphrase-fd", "0", "--quick-generate-key"])
            .arg(user_id)
            .args(["default", "default", "never"]);
        self.run(command, Some(password)).map(drop)
    }

    /// Deletes the key `fingerprint` (with its secret key, if there).
    pub fn delete(&self, fingerprint: &str) -> io::Result<()> {
        let mut command = self.command();
        command.arg("--delete-secret-and-public-key").arg(fingerprint);
        self.run(command, None).map(drop)
    }

    /// Encrypts `input` into `output` (binary OpenPGP).
    pub fn encrypt(&self, input: &Path, output: &Path, encryption: &Encryption) -> io::Result<()> {
        let mut command = self.command();
        command.arg("--output").arg(self.path_arg(output));
        let password = match encryption {
            Encryption::Keys(keys) => {
                if keys.is_empty() {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, "no key chosen"));
                }
                // The keys were chosen on purpose: no trust needed.
                command.args(["--trust-model", "always", "--encrypt"]);
                for key in keys {
                    command.arg("--recipient").arg(key);
                }
                None
            }
            Encryption::Password(password) => {
                command.args(["--pinentry-mode", "loopback", "--passphrase-fd", "0", "--symmetric", "--cipher-algo", "AES256"]);
                Some(password.as_str())
            }
        };
        command.arg(self.path_arg(input));
        self.run(command, password).map(drop)
    }

    /// Decrypts `input` into `output`; `password` opens a password-encrypted
    /// file or the secret key it was encrypted for.
    pub fn decrypt(&self, input: &Path, output: &Path, password: &str) -> io::Result<()> {
        let mut command = self.command();
        command
            .args(["--pinentry-mode", "loopback", "--passphrase-fd", "0", "--output"])
            .arg(self.path_arg(output))
            .arg("--decrypt")
            .arg(self.path_arg(input));
        self.run(command, Some(password)).map(drop)
    }
}

/// `C:\a\b` → `/c/a/b`, `\\server\share\x` → `//server/share/x`.
fn msys_path(path: &str) -> String {
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    let slashed = path.replace('\\', "/");
    let bytes = slashed.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        format!("/{}{}", (bytes[0] as char).to_ascii_lowercase(), &slashed[2..])
    } else {
        slashed
    }
}

impl Gpg {
    /// Ends the agent GnuPG started for this key ring (it keeps running
    /// otherwise, to remember passwords for a while).
    pub fn stop_agent(&self) {
        let name = if cfg!(windows) { "gpgconf.exe" } else { "gpgconf" };
        let mut command = Command::new(self.program.with_file_name(name));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            command.creation_flags(0x0800_0000);
        }
        if let Some(home) = &self.home {
            command.arg("--homedir").arg(self.path_arg(home));
        }
        let _ = command.args(["--kill", "gpg-agent"]).output();
    }
}

/// Whether a file is (probably) OpenPGP-encrypted, by its ending.
pub fn is_encrypted(path: &Path) -> bool {
    path.extension().is_some_and(|e| ["gpg", "pgp"].iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// The keys in GnuPG's colon listing.
fn parse_keys(listing: &str) -> Vec<Key> {
    let mut keys: Vec<Key> = Vec::new();
    // Inside a primary key: whether the fingerprint read next is its own.
    let mut primary_fingerprint = false;
    for line in listing.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        let field = |i: usize| fields.get(i).copied().unwrap_or_default();
        match field(0) {
            "pub" | "sec" => {
                let validity = field(1);
                let usable = !matches!(validity, "r" | "e" | "i" | "d" | "n");
                keys.push(Key {
                    fingerprint: String::new(),
                    user_ids: Vec::new(),
                    created: field(5).parse().unwrap_or(0),
                    expires: field(6).parse().ok(),
                    secret: field(0) == "sec",
                    can_encrypt: usable && field(11).contains('E'),
                });
                primary_fingerprint = true;
            }
            "fpr" if primary_fingerprint => {
                if let Some(key) = keys.last_mut() {
                    key.fingerprint = field(9).to_string();
                }
                primary_fingerprint = false;
            }
            "sub" | "ssb" => primary_fingerprint = false,
            "uid" => {
                if let Some(key) = keys.last_mut()
                    && !matches!(field(1), "r" | "e")
                {
                    key.user_ids.push(unescape(field(9)));
                }
            }
            _ => {}
        }
    }
    keys.retain(|k| !k.fingerprint.is_empty());
    keys
}

/// `\x3a` and the like (how the listing writes colons and other bytes).
fn unescape(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let raw = text.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\\'
            && raw.get(i + 1) == Some(&b'x')
            && let Some(byte) = text.get(i + 2..i + 4).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            bytes.push(byte);
            i += 4;
            continue;
        }
        bytes.push(raw[i]);
        i += 1;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::{Encryption, Gpg, is_encrypted, msys_path, parse_keys};
    use std::path::Path;

    const LISTING: &str = "tru::1:1700000000:0:3:1:5
pub:u:255:22:AAAABBBBCCCCDDDD:1700000000:::u:::scESC:::::ed25519:::0:
fpr:::::::::0123456789ABCDEF0123AAAABBBBCCCCDDDD:
uid:u::::1700000000::HASH::Erika Mustermann <erika\\x3amail@example.com>::::::::::0:
uid:r::::1700000000::HASH::Alte Adresse <alt@example.com>::::::::::0:
sub:u:255:18:1111222233334444:1700000000::::::e:::::cv25519::
fpr:::::::::FFFFEEEEDDDDCCCC1111222233334444:
pub:r:255:22:5555666677778888:1600000000:1650000000::u:::sc:::::ed25519:::0:
fpr:::::::::99998888777766665555666677778888:
uid:r::::1600000000::HASH::Widerrufen <weg@example.com>::::::::::0:
";

    #[test]
    fn colon_listings() {
        let keys = parse_keys(LISTING);
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].fingerprint, "0123456789ABCDEF0123AAAABBBBCCCCDDDD");
        assert_eq!(keys[0].short_id(), "AAAABBBBCCCCDDDD");
        assert_eq!(keys[0].user_ids, ["Erika Mustermann <erika:mail@example.com>"]);
        assert!(keys[0].can_encrypt && !keys[0].secret);
        assert_eq!((keys[0].created, keys[0].expires), (1_700_000_000, None));
        assert!(!keys[1].can_encrypt);
        assert_eq!(keys[1].expires, Some(1_650_000_000));
        assert!(is_encrypted(Path::new("a/b.zip.GPG")) && !is_encrypted(Path::new("a.zip")));
        assert_eq!(msys_path(r"C:\Users\Ä\x.zip"), "/c/Users/Ä/x.zip");
        assert_eq!(msys_path(r"\\server\share\x"), "//server/share/x");
    }

    /// With the gpg installed (if any), in a key ring of its own: a new key,
    /// a file encrypted for it and with a password, both opened again; the
    /// public key exported, deleted and imported back.
    #[test]
    fn round_trip_with_the_installed_gpg() {
        let Some(found) = Gpg::find() else {
            eprintln!("no gpg installed – skipped");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("gnupg");
        std::fs::create_dir_all(&home).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        // No smartcards here: else the agent waits seconds for its card daemon
        // at the first secret key used.
        std::fs::write(home.join("gpg-agent.conf"), "disable-scdaemon\n").unwrap();
        let gpg = Gpg::with_home(found.program().to_path_buf(), home.clone());
        assert!(gpg.keys().unwrap().is_empty());

        gpg.generate("Test Platzwart", "test@example.com", "geheim 123").unwrap();
        let keys = gpg.keys().unwrap();
        assert_eq!(keys.len(), 1);
        let key = &keys[0];
        assert!(key.secret && key.can_encrypt, "{key:?}");
        assert_eq!(key.name(), "Test Platzwart <test@example.com>");

        let plain = dir.path().join("bericht.txt");
        std::fs::write(&plain, "Vertraulich: äöü").unwrap();
        let sealed = dir.path().join("bericht.txt.gpg");
        gpg.encrypt(&plain, &sealed, &Encryption::Keys(vec![key.fingerprint.clone()])).unwrap();
        assert_ne!(std::fs::read(&sealed).unwrap(), std::fs::read(&plain).unwrap());
        let opened = dir.path().join("geöffnet.txt");
        gpg.decrypt(&sealed, &opened, "geheim 123").unwrap();
        assert_eq!(std::fs::read_to_string(&opened).unwrap(), "Vertraulich: äöü");

        let with_password = dir.path().join("mit-passwort.gpg");
        gpg.encrypt(&plain, &with_password, &Encryption::Password("Kennwort!".into())).unwrap();
        let opened = dir.path().join("wieder.txt");
        // A wrong password fails (tried here: for a key the agent waits seconds after it).
        assert!(gpg.decrypt(&with_password, &opened, "falsch").is_err());
        gpg.decrypt(&with_password, &opened, "Kennwort!").unwrap();
        assert_eq!(std::fs::read_to_string(&opened).unwrap(), "Vertraulich: äöü");

        let exported = dir.path().join("schluessel.asc");
        gpg.export(&key.fingerprint, &exported).unwrap();
        assert!(std::fs::read_to_string(&exported).unwrap().contains("BEGIN PGP PUBLIC KEY BLOCK"));
        gpg.delete(&key.fingerprint).unwrap();
        assert!(gpg.keys().unwrap().is_empty());
        gpg.import(&exported).unwrap();
        let back = gpg.keys().unwrap();
        assert_eq!(back.len(), 1);
        assert!(!back[0].secret);

        // The agent started for this key ring ends with it.
        gpg.stop_agent();
    }
}
