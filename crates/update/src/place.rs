//! Putting a new Platzwart in place of the one running – and deciding
//! first whether that is sound where it runs from.
//!
//! * Windows: `platzwart.exe` from the ZIP goes beside the program as
//!   `platzwart.exe.new`; the program running is renamed aside
//!   (`platzwart.exe.old` – Windows renames a running program but does not
//!   overwrite it) and the new one takes its name; should that fail, the
//!   old one gets its name back. The next start removes the one aside.
//! * Linux (the tar.gz, unpacked or put in `~/.local/bin` by its
//!   install.sh): the new `platzwart` is renamed over the old one in one
//!   step – the program running keeps its file until it ends. Installed
//!   from the .deb, the system's package manager owns it: the new .deb is
//!   fetched for it to install instead ([`Plan::Fetch`]).
//! * macOS: `Platzwart.app` is copied off the disk image beside the app
//!   running (`ditto`), its signature checked (`codesign --verify`), and
//!   the two swapped as on Windows. Fetched by Platzwart itself, not by a
//!   browser, it carries no quarantine: Gatekeeper does not ask again.
//!
//! The texts beside the program (README, changelog, licences, notices)
//! are replaced too where they are there – in the folder unpacked from the
//! package – so that they go with the program.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::{Error, Package};

/// What updating the Platzwart at a place takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// The program (Windows, Linux) or the app (macOS) at `target` is
    /// replaced from the release's `package`.
    Replace { package: Package, target: PathBuf },
    /// The system installs it: the `package` is fetched into `folder` and
    /// opened there (the .deb, by the system's software installer).
    Fetch { package: Package, folder: PathBuf },
    /// Only the release page: Platzwart cannot replace itself here.
    PageOnly(Why),
}

/// Why only the release page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// It runs from a build folder (a `Cargo.toml` above it): one's own
    /// builds replace it, never a release.
    Build,
    /// The releases have no package for this system (another processor).
    NoPackage,
    /// No right to write in this folder (Program Files, /Applications for
    /// a user who is no administrator, /usr/local …).
    Locked(PathBuf),
    /// Installed by the system's package manager, from another package
    /// than ours.
    System,
    /// macOS runs it from a place of its own (App Translocation): it must
    /// be moved into Applications first.
    Translocated,
}

/// The texts the packages carry beside the program.
const TEXTS: [&str; 5] = ["README.md", "CHANGELOG.md", "LICENSE-MIT", "LICENSE-APACHE", "THIRD-PARTY-NOTICES.txt"];

/// Where packages are fetched to before they are put in place.
pub fn folder() -> PathBuf {
    std::env::temp_dir().join("platzwart-update")
}

/// What updating the Platzwart at `exe` (the program running) takes.
/// `downloads`: the user's Downloads folder, for a package the system
/// installs. Asks the file system (writes a small file to try).
pub fn plan(exe: &Path, downloads: Option<&Path>) -> Plan {
    if built_here(exe) {
        return Plan::PageOnly(Why::Build);
    }
    platform::plan(exe, downloads)
}

#[cfg(windows)]
mod platform {
    use super::*;

    pub fn plan(exe: &Path, _: Option<&Path>) -> Plan {
        if !cfg!(target_arch = "x86_64") {
            return Plan::PageOnly(Why::NoPackage);
        }
        replace_if_writable(Package::WindowsZip, exe)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    pub fn plan(exe: &Path, _: Option<&Path>) -> Plan {
        if translocated(exe) {
            return Plan::PageOnly(Why::Translocated);
        }
        match bundle_of(exe) {
            Some(bundle) => replace_if_writable(Package::MacDmg, bundle),
            // A program of its own, not an app: not from a release.
            None => Plan::PageOnly(Why::Build),
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;

    pub fn plan(exe: &Path, downloads: Option<&Path>) -> Plan {
        if !cfg!(target_arch = "x86_64") {
            return Plan::PageOnly(Why::NoPackage);
        }
        let installed = fs::read_to_string("/var/lib/dpkg/info/platzwart.list").unwrap_or_default();
        if listed(&installed, exe) {
            return match downloads {
                Some(folder) => Plan::Fetch { package: Package::LinuxDeb, folder: folder.to_path_buf() },
                None => Plan::PageOnly(Why::System),
            };
        }
        if system_place(exe) {
            return Plan::PageOnly(Why::System);
        }
        replace_if_writable(Package::LinuxTarGz, exe)
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod platform {
    use super::*;

    pub fn plan(_: &Path, _: Option<&Path>) -> Plan {
        Plan::PageOnly(Why::NoPackage)
    }
}

/// Replaced, if its folder may be written to.
#[cfg_attr(not(any(windows, target_os = "macos", target_os = "linux")), allow(dead_code))]
fn replace_if_writable(package: Package, target: &Path) -> Plan {
    let Some(dir) = target.parent() else { return Plan::PageOnly(Why::NoPackage) };
    if writable(dir) {
        Plan::Replace { package, target: target.to_path_buf() }
    } else {
        Plan::PageOnly(Why::Locked(dir.to_path_buf()))
    }
}

/// Whether a file can be made in `dir` (and removed again).
fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".platzwart-update-{}.probe", std::process::id()));
    match File::create_new(&probe) {
        Ok(file) => {
            drop(file);
            fs::remove_file(&probe).is_ok()
        }
        Err(_) => false,
    }
}

/// A build of one's own: a `Cargo.toml` in one of the folders above the
/// program (`target/release`, `target/<triple>/release`).
fn built_here(exe: &Path) -> bool {
    exe.ancestors().skip(1).take(4).any(|dir| dir.join("Cargo.toml").is_file())
}

/// The app bundle the program is in: `…/Platzwart.app/Contents/MacOS/platzwart`.
fn bundle_of(exe: &Path) -> Option<&Path> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    let named = |path: &Path, name: &str| path.file_name().is_some_and(|n| n == name);
    (named(macos, "MacOS") && named(contents, "Contents") && bundle.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"))).then_some(bundle)
}

/// Run from where macOS put it for safety (`/private/var/folders/…/AppTranslocation/…`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn translocated(exe: &Path) -> bool {
    exe.components().any(|part| part.as_os_str() == "AppTranslocation")
}

/// Whether dpkg's list of the files of the package `platzwart` names `exe`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn listed(list: &str, exe: &Path) -> bool {
    list.lines().any(|line| Path::new(line) == exe)
}

/// A place the system's package manager keeps (not /usr/local).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn system_place(exe: &Path) -> bool {
    let under = |dir: &str| exe.starts_with(dir);
    (under("/usr") && !under("/usr/local")) || under("/app") || under("/snap") || under("/nix")
}

/// `<name>.<suffix>` beside `path`.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(suffix);
    path.with_file_name(name)
}

/// Puts the new Platzwart in `file` (the release's `package`, checked) in
/// place of the one at `target` – what [`Plan::Replace`] names.
pub fn install(file: &Path, package: Package, target: &Path) -> Result<(), Error> {
    match package {
        Package::WindowsZip => from_zip(file, target),
        Package::LinuxTarGz => from_tar(file, target),
        Package::MacDmg => from_disk_image(file, target),
        Package::LinuxDeb => Err(Error::Invalid("a Debian package is installed by the system".into())),
    }
}

/// From the ZIP: `<folder>/platzwart.exe`, and the texts.
fn from_zip(file: &Path, exe: &Path) -> Result<(), Error> {
    let mut archive = zip::ZipArchive::new(File::open(file)?).map_err(|e| Error::Invalid(format!("not a ZIP archive: {e}")))?;
    let names: Vec<String> = archive.file_names().filter_map(|name| Some(name.ok()?.into_owned())).collect();
    let inside = |file: &str| names.iter().find(|name| top_level(name, file)).cloned();
    let program = inside("platzwart.exe").ok_or_else(|| Error::Missing("platzwart.exe is not in the package".into()))?;
    let new = beside(exe, "new");
    {
        let mut entry = archive.by_name(&program).map_err(|e| Error::Invalid(e.to_string()))?;
        write_new(&new, &mut entry, false)?;
    }
    replace(&new, exe).inspect_err(|_| {
        let _ = fs::remove_file(&new);
    })?;
    for text in TEXTS {
        let there = exe.with_file_name(text);
        if let (true, Some(name)) = (there.is_file(), inside(text))
            && let Ok(mut entry) = archive.by_name(&name)
        {
            let _ = replace_text(&mut entry, &there);
        }
    }
    Ok(())
}

/// From the tar.gz: `<folder>/platzwart`, and the texts.
fn from_tar(file: &Path, program: &Path) -> Result<(), Error> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(File::open(file)?));
    let new = beside(program, "new");
    let mut texts = Vec::new();
    let mut found = false;
    let result = (|| {
        for entry in archive.entries()? {
            let mut entry = entry?;
            if entry.header().entry_type() != tar::EntryType::Regular {
                continue;
            }
            let path = entry.path()?.to_string_lossy().replace('\\', "/");
            if top_level(&path, "platzwart") {
                write_new(&new, &mut entry, true)?;
                found = true;
            } else if let Some(text) = TEXTS.into_iter().find(|text| top_level(&path, text)) {
                let there = program.with_file_name(text);
                if there.is_file() && write_new(&beside(&there, "new"), &mut entry, false).is_ok() {
                    texts.push(there);
                }
            }
        }
        Ok::<_, Error>(())
    })();
    let result = result.and_then(|()| if found { replace(&new, program) } else { Err(Error::Missing("platzwart is not in the package".into())) });
    if result.is_err() {
        let _ = fs::remove_file(&new);
    }
    for there in texts {
        let new = beside(&there, "new");
        if result.is_err() || fs::rename(&new, &there).is_err() {
            let _ = fs::remove_file(&new);
        }
    }
    result
}

/// From the disk image: `Platzwart.app`, copied off it, checked, swapped.
fn from_disk_image(file: &Path, bundle: &Path) -> Result<(), Error> {
    let mount = std::env::temp_dir().join(format!("platzwart-update-{}.mount", std::process::id()));
    fs::create_dir_all(&mount)?;
    let mounted = run("/usr/bin/hdiutil", &["attach".as_ref(), "-nobrowse".as_ref(), "-noautoopen".as_ref(), "-readonly".as_ref(), "-mountpoint".as_ref(), mount.as_os_str(), file.as_os_str()]);
    let new = beside(bundle, "new");
    let copied = mounted.and_then(|()| {
        remove(&new)?;
        run("/usr/bin/ditto", &[mount.join("Platzwart.app").as_os_str(), new.as_os_str()])?;
        run("/usr/bin/codesign", &["--verify".as_ref(), "--deep".as_ref(), new.as_os_str()])
    });
    if run("/usr/bin/hdiutil", &["detach".as_ref(), mount.as_os_str()]).is_err() {
        let _ = run("/usr/bin/hdiutil", &["detach".as_ref(), "-force".as_ref(), mount.as_os_str()]);
    }
    let _ = fs::remove_dir(&mount);
    if let Err(err) = copied {
        let _ = remove(&new);
        return Err(err);
    }
    // Should anything have marked it: no quarantine for what was checked.
    let _ = run("/usr/bin/xattr", &["-dr".as_ref(), "com.apple.quarantine".as_ref(), new.as_os_str()]);
    replace(&new, bundle).inspect_err(|_| {
        let _ = remove(&new);
    })
}

/// Runs a program of the system; its complaint as the error.
fn run(program: &str, args: &[&std::ffi::OsStr]) -> Result<(), Error> {
    let output = std::process::Command::new(program).args(args).output().map_err(|e| Error::Tool(format!("{program}: {e}")))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(Error::Tool(format!("{program}: {}", String::from_utf8_lossy(&output.stderr).trim())))
    }
}

/// `name` is `<one folder>/<file>`, as the packages hold their files.
fn top_level(name: &str, file: &str) -> bool {
    let mut parts = name.split('/');
    matches!((parts.next(), parts.next(), parts.next()), (Some(folder), Some(f), None) if !folder.is_empty() && f == file)
}

/// `from` written whole to `new` (a leftover there removed first) and on
/// the disk; a program made runnable.
fn write_new(new: &Path, from: &mut dyn Read, program: bool) -> Result<(), Error> {
    remove(new)?;
    let written = (|| {
        let mut file = File::create_new(new)?;
        io::copy(from, &mut file)?;
        file.sync_all()?;
        #[cfg(unix)]
        if program {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(new, fs::Permissions::from_mode(0o755))?;
        }
        let _ = program;
        Ok::<_, io::Error>(())
    })();
    written.map_err(|err| {
        let _ = fs::remove_file(new);
        Error::Io(err)
    })
}

/// A text replaced through `<name>.new`.
fn replace_text(from: &mut dyn Read, there: &Path) -> Result<(), Error> {
    let new = beside(there, "new");
    write_new(&new, from, false)?;
    fs::rename(&new, there).map_err(|err| {
        let _ = fs::remove_file(&new);
        Error::Io(err)
    })
}

/// `new` takes the place of `target`. A file on Unix: renamed over it, in
/// one step. Else (a running program on Windows, an app bundle): `target`
/// goes aside first, and comes back should `new` not take its place.
fn replace(new: &Path, target: &Path) -> Result<(), Error> {
    if cfg!(unix) && !new.is_dir() {
        return Ok(fs::rename(new, target)?);
    }
    let aside = free_aside(target)?;
    fs::rename(target, &aside)?;
    if let Err(err) = fs::rename(new, target) {
        let _ = fs::rename(&aside, target);
        return Err(err.into());
    }
    // A program that runs stays where it is on Windows until it ends: the
    // next start removes it.
    let _ = remove(&aside);
    Ok(())
}

/// `<target>.old`, or `.old2` … where one before cannot go yet (a
/// Platzwart that still runs from it).
fn free_aside(target: &Path) -> Result<PathBuf, Error> {
    for n in 1..=9 {
        let aside = beside(target, &if n == 1 { "old".to_string() } else { format!("old{n}") });
        if remove(&aside).is_ok() {
            return Ok(aside);
        }
    }
    Err(Error::Io(io::Error::other(format!("no free name beside {}", target.display()))))
}

/// A file or folder removed, if there.
fn remove(path: &Path) -> io::Result<()> {
    let result = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    match result {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// What an update leaves: beside the program `exe` the one put aside
/// (removed as soon as no Platzwart runs from it any more – tried a few
/// times, a Platzwart restarted may still be ending) and a new one not
/// put in place; in `fetched` (see [`folder`]) packages and parts older
/// than a day (a Platzwart fetching at the same time keeps its own).
/// Blocks for up to a minute: run it on a thread of its own.
pub fn clean_up(exe: &Path, fetched: &Path) {
    let target = if cfg!(target_os = "macos") { bundle_of(exe).unwrap_or(exe) } else { exe };
    let _ = remove(&beside(target, "new"));
    let old: Vec<PathBuf> = (1..=9).map(|n| beside(target, &if n == 1 { "old".to_string() } else { format!("old{n}") })).filter(|p| p.exists()).collect();
    if let Ok(dir) = fs::read_dir(fetched) {
        let day_ago = SystemTime::now() - Duration::from_secs(24 * 3600);
        for entry in dir.flatten() {
            if entry.metadata().and_then(|m| m.modified()).is_ok_and(|at| at < day_ago) {
                let _ = remove(&entry.path());
            }
        }
        let _ = fs::remove_dir(fetched);
    }
    for _ in 0..12 {
        if old.iter().filter(|aside| remove(aside).is_err()).count() == 0 {
            return;
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    /// A folder of its own under %TEMP%, removed at the end.
    struct Temp(PathBuf);

    impl Temp {
        fn new(test: &str) -> Temp {
            let dir = std::env::temp_dir().join(format!("platzwart-update-place-{test}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Temp(dir)
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(&self.0).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            names
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const TOP: &str = "Platzwart-2026.1213.1030-windows-x64";

    /// A package as packaging/windows/package.ps1 makes it.
    fn zip_package(path: &Path, files: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, content) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(content).unwrap();
        }
        zip.finish().unwrap();
    }

    /// A package as packaging/linux/package.sh makes it.
    fn tar_package(path: &Path, files: &[(&str, &[u8])]) {
        let gz = flate2::write::GzEncoder::new(File::create(path).unwrap(), flate2::Compression::fast());
        let mut tar = tar::Builder::new(gz);
        for (name, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, *content).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
    }

    /// The program replaced, the texts beside it too; nothing else left.
    #[test]
    fn from_the_zip() {
        let temp = Temp::new("zip");
        let exe = temp.0.join("platzwart.exe");
        fs::write(&exe, b"old program").unwrap();
        fs::write(temp.0.join("CHANGELOG.md"), b"old changes").unwrap();
        let package = temp.0.join("package.zip");
        zip_package(
            &package,
            &[(&format!("{TOP}/platzwart.exe"), b"new program"), (&format!("{TOP}/CHANGELOG.md"), b"new changes"), (&format!("{TOP}/README.md"), b"readme")],
        );
        install(&package, Package::WindowsZip, &exe).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new program");
        assert_eq!(fs::read(temp.0.join("CHANGELOG.md")).unwrap(), b"new changes");
        assert_eq!(temp.names(), ["CHANGELOG.md", "package.zip", "platzwart.exe"], "no README where there was none, nothing aside");
    }

    /// A package without the program, or no package at all: the program
    /// stays as it was, nothing new beside it.
    #[test]
    fn a_wrong_zip_changes_nothing() {
        let temp = Temp::new("zip-wrong");
        let exe = temp.0.join("platzwart.exe");
        fs::write(&exe, b"old program").unwrap();
        let package = temp.0.join("package.zip");
        zip_package(&package, &[("platzwart.exe", b"not in a folder"), (&format!("{TOP}/sub/platzwart.exe"), b"too deep")]);
        assert!(matches!(install(&package, Package::WindowsZip, &exe), Err(Error::Missing(_))));
        fs::write(&package, b"not a zip").unwrap();
        assert!(matches!(install(&package, Package::WindowsZip, &exe), Err(Error::Invalid(_))));
        assert_eq!(fs::read(&exe).unwrap(), b"old program");
        assert_eq!(temp.names(), ["package.zip", "platzwart.exe"]);
    }

    #[test]
    fn from_the_tar() {
        let temp = Temp::new("tar");
        let program = temp.0.join("platzwart");
        fs::write(&program, b"old program").unwrap();
        fs::write(temp.0.join("README.md"), b"old readme").unwrap();
        let package = temp.0.join("package.tar.gz");
        let top = "Platzwart-2026.1213.1030-linux-x64";
        tar_package(&package, &[(&format!("{top}/platzwart"), b"new program"), (&format!("{top}/README.md"), b"new readme"), (&format!("{top}/install.sh"), b"#!/bin/sh"), (&format!("{top}/share/platzwart"), b"deeper, not the program")]);
        install(&package, Package::LinuxTarGz, &program).unwrap();
        assert_eq!(fs::read(&program).unwrap(), b"new program");
        assert_eq!(fs::read(temp.0.join("README.md")).unwrap(), b"new readme");
        assert_eq!(temp.names(), ["README.md", "package.tar.gz", "platzwart"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(fs::metadata(&program).unwrap().permissions().mode() & 0o777, 0o755, "runnable");
        }
        // Without the program: nothing changes, no text either.
        tar_package(&package, &[(&format!("{top}/README.md"), b"newer readme")]);
        assert!(matches!(install(&package, Package::LinuxTarGz, &program), Err(Error::Missing(_))));
        assert_eq!(fs::read(temp.0.join("README.md")).unwrap(), b"new readme");
        assert_eq!(temp.names(), ["README.md", "package.tar.gz", "platzwart"]);
    }

    /// The swap: the old one comes back when the new one cannot take its
    /// place; one aside that cannot go yet does not stop the next update.
    #[test]
    fn swapped_or_rolled_back() {
        let temp = Temp::new("swap");
        let target = temp.0.join("platzwart.exe");
        fs::write(&target, b"old").unwrap();
        // No new one to take the place: the old one keeps it.
        let missing = temp.0.join("missing.new");
        assert!(replace(&missing, &target).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert_eq!(temp.names(), ["platzwart.exe"], "nothing left aside");
        // Swapped: the old one goes aside and is removed.
        let new = temp.0.join("platzwart.exe.new");
        fs::write(&new, b"new").unwrap();
        assert_eq!(free_aside(&target).unwrap(), temp.0.join("platzwart.exe.old"));
        replace(&new, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(temp.names(), ["platzwart.exe"]);
    }

    /// An app bundle (a folder) swapped as a whole.
    #[test]
    fn a_bundle_swapped() {
        let temp = Temp::new("bundle");
        let bundle = temp.0.join("Platzwart.app");
        fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        fs::write(bundle.join("Contents/MacOS/platzwart"), b"old").unwrap();
        let new = beside(&bundle, "new");
        fs::create_dir_all(new.join("Contents/MacOS")).unwrap();
        fs::write(new.join("Contents/MacOS/platzwart"), b"new").unwrap();
        replace(&new, &bundle).unwrap();
        assert_eq!(fs::read(bundle.join("Contents/MacOS/platzwart")).unwrap(), b"new");
        assert_eq!(temp.names(), ["Platzwart.app"]);
    }

    #[test]
    fn places() {
        let temp = Temp::new("places");
        // A build: target/release below a Cargo.toml.
        fs::create_dir_all(temp.0.join("repo/target/release")).unwrap();
        fs::write(temp.0.join("repo/Cargo.toml"), "[workspace]").unwrap();
        assert!(built_here(&temp.0.join("repo/target/release/platzwart.exe")));
        assert!(built_here(&temp.0.join("repo/target/x86_64-apple-darwin/release/platzwart")));
        assert!(!built_here(&temp.0.join("Programme/Platzwart/platzwart.exe")));
        assert_eq!(plan(&temp.0.join("repo/target/release/platzwart.exe"), None), Plan::PageOnly(Why::Build));
        // Write access, tried.
        assert!(writable(&temp.0));
        assert!(!writable(&temp.0.join("not there")));
        assert_eq!(temp.names(), ["repo"], "the probe is gone again");
        // macOS.
        let app = Path::new("/Applications/Platzwart.app/Contents/MacOS/platzwart");
        assert_eq!(bundle_of(app), Some(Path::new("/Applications/Platzwart.app")));
        assert_eq!(bundle_of(Path::new("/usr/local/bin/platzwart")), None);
        assert_eq!(bundle_of(Path::new("/Applications/Platzwart/Contents/MacOS/platzwart")), None);
        assert!(translocated(Path::new("/private/var/folders/xy/T/AppTranslocation/1234-5678/d/Platzwart.app/Contents/MacOS/platzwart")));
        assert!(!translocated(app));
        // Linux.
        let list = "/.\n/usr\n/usr/bin\n/usr/bin/platzwart\n/usr/share/applications/platzwart.desktop\n";
        assert!(listed(list, Path::new("/usr/bin/platzwart")));
        assert!(!listed(list, Path::new("/home/a/.local/bin/platzwart")));
        assert!(system_place(Path::new("/usr/bin/platzwart")));
        assert!(!system_place(Path::new("/usr/local/bin/platzwart")));
        assert!(!system_place(Path::new("/home/a/.local/bin/platzwart")));
        assert!(!system_place(Path::new("/usrx/platzwart")));
    }

    /// Where it is a release's program in a folder that may be written to:
    /// replaced from this system's package.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn this_system_plans_a_replacement() {
        let temp = Temp::new("plan");
        let exe = temp.0.join(if cfg!(windows) { "platzwart.exe" } else { "platzwart" });
        let package = if cfg!(windows) { Package::WindowsZip } else { Package::LinuxTarGz };
        if cfg!(target_arch = "x86_64") {
            assert_eq!(plan(&exe, None), Plan::Replace { package, target: exe.clone() });
            let gone = temp.0.join("gone/platzwart.exe");
            assert_eq!(plan(&gone, None), Plan::PageOnly(Why::Locked(temp.0.join("gone"))));
        } else {
            assert_eq!(plan(&exe, None), Plan::PageOnly(Why::NoPackage));
        }
    }

    /// The leftovers of an update go; what is not one stays.
    #[test]
    fn cleaned_up() {
        let temp = Temp::new("clean");
        let exe = temp.0.join("platzwart.exe");
        for name in ["platzwart.exe", "platzwart.exe.old", "platzwart.exe.old2", "platzwart.exe.new", "README.md", "other.old"] {
            fs::write(temp.0.join(name), b"x").unwrap();
        }
        let fetched = temp.0.join("fetched");
        fs::create_dir_all(&fetched).unwrap();
        let recent = fetched.join("Platzwart-2026.1213.1030-windows-x64.zip.part");
        fs::write(&recent, b"x").unwrap();
        let stale = fetched.join("Platzwart-2026.1201.900-windows-x64.zip");
        fs::write(&stale, b"x").unwrap();
        File::options().write(true).open(&stale).unwrap().set_modified(SystemTime::now() - Duration::from_secs(2 * 24 * 3600)).unwrap();
        clean_up(&exe, &fetched);
        assert!(!stale.exists(), "a package fetched two days ago");
        assert_eq!(temp.names(), ["README.md", "fetched", "other.old", "platzwart.exe"]);
        assert!(recent.exists(), "a download of today stays (another Platzwart may be at it)");
    }
}
