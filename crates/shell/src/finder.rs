//! The Finder, asked with AppleScript (`osascript`): moving to the trash
//! so that the Finder can put it back – and telling where each entry went –,
//! taking it back out, and its "Get Info" window; the system's chooser of
//! an app for "Open with". The scripts take the paths as arguments (`on run
//! argv`), so nothing needs quoting.
//!
//! Compiled for tests everywhere (scripts and answers are checked on every
//! platform); only the macOS backend runs `osascript`.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

/// Moves its arguments to the trash in one go and answers, a line each,
/// where they are now.
const TRASH: &str = r#"on run argv
	set chosen to {}
	repeat with p in argv
		set end of chosen to (POSIX file (contents of p)) as alias
	end repeat
	set answer to ""
	tell application "Finder"
		set trashed to delete chosen
		if class of trashed is not list then set trashed to {trashed}
		repeat with t in trashed
			set answer to answer & POSIX path of (t as alias) & linefeed
		end repeat
	end tell
	return answer
end run"#;

/// Takes arguments in threes – where in the trash, the folder it was in,
/// its name there – back out of the trash. Answers, a line each, what did
/// not go back: the place in the trash, a tab, why.
const PUT_BACK: &str = r#"on run argv
	set failed to ""
	tell application "Finder"
		repeat with i from 1 to (count argv) by 3
			try
				set placed to (POSIX file (item i of argv)) as alias
				set home to (POSIX file (item (i + 1) of argv)) as alias
				set back to move placed to home
				if name of back is not (item (i + 2) of argv) then set name of back to (item (i + 2) of argv)
			on error message
				set failed to failed & (item i of argv) & tab & message & linefeed
			end try
		end repeat
	end tell
	return failed
end run"#;

/// The Finder's "Get Info" window of its argument, in front.
const GET_INFO: &str = r#"on run argv
	tell application "Finder"
		activate
		open information window of ((POSIX file (item 1 of argv)) as alias)
	end tell
end run"#;

/// The system's chooser of an app ("Choose Application"), in front;
/// answers the app chosen, nothing when cancelled (-128).
const CHOOSE_APP: &str = r#"on run argv
	activate
	try
		return POSIX path of (choose application as alias)
	on error number -128
		return ""
	end try
end run"#;

/// Mounts its first argument (`smb://server/share`) as the system does:
/// its own login dialog where one is wanted (passwords kept in the
/// keychain) – or, with a second argument, as that user, the password in
/// the environment (never in an argument, never in the script).
const MOUNT: &str = r#"on run argv
	if (count argv) > 1 then
		mount volume (item 1 of argv) as user name (item 2 of argv) with password (system attribute "PLATZWART_PASSWORD")
	else
		mount volume (item 1 of argv)
	end if
	return ""
end run"#;

/// Moves `paths` to the trash with the Finder (it keeps what "Put Back"
/// needs) and tells where each went, in the same order.
pub(crate) fn trash(paths: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let args: Vec<&OsStr> = paths.iter().map(|p| p.as_os_str()).collect();
    let places = places(&run(TRASH, &args)?);
    if places.len() != paths.len() {
        // A name with a line break in it: where they went is not known.
        return Err(io::Error::other("the Finder did not tell where the entries went in the trash"));
    }
    Ok(places)
}

/// Takes entries back out of the trash: `(where in the trash, where it
/// was)` each. Goes on past what fails and tells the first failure.
pub(crate) fn put_back(pairs: &[(PathBuf, PathBuf)]) -> io::Result<()> {
    let args = put_back_args(pairs)?;
    let args: Vec<&OsStr> = args.iter().map(|a| a.as_os_str()).collect();
    match failures(&run(PUT_BACK, &args)?).into_iter().next() {
        None => Ok(()),
        Some((place, why)) => Err(io::Error::other(format!("{}: {why}", place.display()))),
    }
}

/// The Finder's "Get Info" window of `path`.
pub(crate) fn get_info(path: &Path) -> io::Result<()> {
    run(GET_INFO, &[path.as_os_str()]).map(drop)
}

/// The app the user chooses in the system's chooser; `None` when
/// cancelled.
pub(crate) fn choose_app() -> io::Result<Option<PathBuf>> {
    Ok(places(&run(CHOOSE_APP, &[])?).into_iter().next())
}

/// Mounts `address` (`smb://server/share`): as `login`, or as the system
/// does (its login dialog, the keychain). Cancelled:
/// [`io::ErrorKind::Interrupted`]; name or password not taken (with a
/// login): [`io::ErrorKind::PermissionDenied`].
pub(crate) fn mount(address: &str, login: Option<&crate::Login>) -> io::Result<()> {
    let user = login.map(|login| if login.domain.is_empty() { login.user.clone() } else { format!("{};{}", login.domain, login.user) });
    let mut args: Vec<&OsStr> = vec![OsStr::new(address)];
    args.extend(user.as_deref().map(OsStr::new));
    let password = login.map_or("", |login| login.password.as_str());
    run_with(MOUNT, &args, &[("PLATZWART_PASSWORD", password)]).map(drop).map_err(|err| mount_error(err, login.is_some()))
}

/// A mount's error: cancelling (-128) apart; with a login, what speaks of
/// authentication as a login not taken.
fn mount_error(err: io::Error, with_login: bool) -> io::Error {
    let text = err.to_string();
    if text.ends_with("(-128)") {
        return io::Error::new(io::ErrorKind::Interrupted, "cancelled");
    }
    let lower = text.to_lowercase();
    if with_login && ["auth", "password", "user name", "(-5045)", "(-6600)"].iter().any(|said| lower.contains(said)) {
        return io::Error::new(io::ErrorKind::PermissionDenied, text);
    }
    err
}

/// Each pair as the three arguments `PUT_BACK` takes.
fn put_back_args(pairs: &[(PathBuf, PathBuf)]) -> io::Result<Vec<std::ffi::OsString>> {
    let mut args = Vec::with_capacity(pairs.len() * 3);
    for (place, was) in pairs {
        let (Some(folder), Some(name)) = (was.parent(), was.file_name()) else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} has no folder", was.display())));
        };
        args.extend([place.as_os_str().to_owned(), folder.as_os_str().to_owned(), name.to_owned()]);
    }
    Ok(args)
}

/// The paths `TRASH` answers, one a line (a folder's without its `/`).
fn places(answer: &str) -> Vec<PathBuf> {
    answer
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| PathBuf::from(if line.len() > 1 { line.trim_end_matches('/') } else { line }))
        .collect()
}

/// What `PUT_BACK` answers did not go back, and why.
fn failures(answer: &str) -> Vec<(PathBuf, String)> {
    answer
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(place, why)| (PathBuf::from(place), why.to_string()))
        .collect()
}

/// Runs `script` with `args`; its answer, or what went wrong.
fn run(script: &str, args: &[&OsStr]) -> io::Result<String> {
    run_with(script, args, &[])
}

/// Runs `script` with `args` and these variables in its environment.
#[cfg(target_os = "macos")]
fn run_with(script: &str, args: &[&OsStr], env: &[(&str, &str)]) -> io::Result<String> {
    use std::process::{Command, Stdio};
    let mut command = Command::new("/usr/bin/osascript");
    for line in script.lines() {
        command.arg("-e").arg(line);
    }
    let out = command.args(args).envs(env.iter().copied()).stdin(Stdio::null()).output()?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(script_error(&String::from_utf8_lossy(&out.stderr)))
    }
}

#[cfg(not(target_os = "macos"))]
fn run_with(_script: &str, _args: &[&OsStr], _env: &[(&str, &str)]) -> io::Result<String> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "there is no Finder here"))
}

/// What `osascript` wrote to stderr, as an error: "execution error:
/// Finder got an error: … (-1743)". Not allowed to control the Finder
/// (-1743, -1744) is said in words, with where that is allowed.
fn script_error(stderr: &str) -> io::Error {
    let text = stderr.trim();
    let text = text.split_once("execution error: ").map_or(text, |(_, rest)| rest);
    if text.ends_with("(-1743)") || text.ends_with("(-1744)") {
        return io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Platzwart may not control the Finder – allow it in System Settings › Privacy & Security › Automation",
        );
    }
    io::Error::other(if text.is_empty() { "the Finder did not answer" } else { text }.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scripts take their paths as arguments: none is ever put into
    /// the script's text.
    #[test]
    fn scripts_take_arguments() {
        for script in [TRASH, PUT_BACK, GET_INFO] {
            assert!(script.starts_with("on run argv") && script.ends_with("end run"), "{script}");
            assert!(script.contains(r#"tell application "Finder""#));
        }
        assert!(CHOOSE_APP.starts_with("on run argv") && CHOOSE_APP.ends_with("end run"));
        // The password from the environment only.
        assert!(MOUNT.starts_with("on run argv") && MOUNT.ends_with("end run") && !MOUNT.contains("password (item"));
    }

    #[test]
    fn where_they_went() {
        let answer = "/Users/jan/.Trash/a.txt\n/Users/jan/.Trash/fotos/\n/Volumes/Stick/.Trashes/501/b 10.31.02.txt\n\n";
        assert_eq!(
            places(answer),
            [PathBuf::from("/Users/jan/.Trash/a.txt"), PathBuf::from("/Users/jan/.Trash/fotos"), PathBuf::from("/Volumes/Stick/.Trashes/501/b 10.31.02.txt")]
        );
        assert!(places("\n").is_empty());
    }

    /// Each pair becomes three arguments: the place in the trash, the
    /// folder it was in, its name there.
    #[test]
    fn put_back_in_threes() {
        let pairs = [(PathBuf::from("/Users/jan/.Trash/a 10.31.02.txt"), PathBuf::from("/Users/jan/Dokumente/a.txt"))];
        let args = put_back_args(&pairs).unwrap();
        assert_eq!(args, ["/Users/jan/.Trash/a 10.31.02.txt", "/Users/jan/Dokumente", "a.txt"]);
        let err = put_back_args(&[(PathBuf::from("/x"), PathBuf::from("/"))]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn what_did_not_go_back() {
        let answer = "/Users/jan/.Trash/a.txt\tAn item with the same name already exists.\n\n";
        assert_eq!(failures(answer), [(PathBuf::from("/Users/jan/.Trash/a.txt"), "An item with the same name already exists.".to_string())]);
        assert!(failures("\n").is_empty());
    }

    /// Not allowed to control the Finder: said so, with where to allow it.
    #[test]
    fn errors_in_words() {
        let denied = script_error("41:79: execution error: Not authorized to send Apple events to Finder. (-1743)\n");
        assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);
        assert!(denied.to_string().contains("Automation"), "{denied}");
        let other = script_error("12:40: execution error: Finder got an error: Can’t get alias \"x\". (-1728)\n");
        assert_eq!(other.to_string(), "Finder got an error: Can’t get alias \"x\". (-1728)");
        assert_eq!(script_error("").to_string(), "the Finder did not answer");
    }

    /// A mount cancelled is not a failure to report; a login refused only
    /// counts as such when one was given.
    #[test]
    fn mounts_cancelled_or_refused() {
        let error = |text: &str| script_error(&format!("1:2: execution error: {text}\n"));
        assert_eq!(mount_error(error("User canceled. (-128)"), false).kind(), io::ErrorKind::Interrupted);
        let refused = "The user name or password is incorrect. (-5045)";
        assert_eq!(mount_error(error(refused), true).kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(mount_error(error(refused), false).kind(), io::ErrorKind::Other);
        assert_eq!(mount_error(error("There was a problem connecting to the server. (-36)"), true).kind(), io::ErrorKind::Other);
    }
}
