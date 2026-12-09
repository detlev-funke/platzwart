//! Writes THIRD-PARTY-NOTICES.txt: every crate built into Platzwart for the
//! platforms it is packaged for, with its license, where its source is, and
//! the license texts it ships – each text once, with the crates using it.
//!
//! The crates are those `cargo metadata` resolves from `Cargo.lock` for each
//! platform, reached from the workspace's members through normal and build
//! dependencies (not dev-dependencies); the workspace's own crates are left
//! out. Run from the repository's root:
//!
//!   cargo run --manifest-path tools/notices/Cargo.toml            # write it
//!   cargo run --manifest-path tools/notices/Cargo.toml -- --check # stale?

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde_json::Value;

/// The platforms Platzwart is packaged for.
const TARGETS: [&str; 4] = ["x86_64-pc-windows-msvc", "aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-unknown-linux-gnu"];
const OUTPUT: &str = "THIRD-PARTY-NOTICES.txt";
/// Files in a crate's folder that hold license texts, by how their names begin.
const LICENSE_FILES: [&str; 6] = ["license", "licence", "copying", "copyright", "notice", "unlicense"];

/// The standard texts for crates that ship none: Platzwart's own copies.
const APACHE: &str = include_str!("../../../LICENSE-APACHE");
const MIT: &str = include_str!("../../../LICENSE-MIT");

struct Crate {
    name: String,
    version: String,
    license: String,
    repository: Option<String>,
    /// Its license texts, tidied (see `tidy`), in the order of their files' names.
    texts: Vec<String>,
    /// It ships no license text: `texts` holds the standard one.
    standard: bool,
}

fn main() -> ExitCode {
    let check = std::env::args().skip(1).any(|arg| arg == "--check");
    let root = std::env::current_dir().expect("a current folder");
    let crates = match collect(&root) {
        Ok(crates) => crates,
        Err(err) => {
            eprintln!("notices: {err}");
            return ExitCode::FAILURE;
        }
    };
    for krate in crates.iter().filter(|c| c.texts.is_empty()) {
        eprintln!("notices: {} {} ships no license text ({})", krate.name, krate.version, krate.license);
    }
    let text = render(&crates);
    let path = root.join(OUTPUT);
    if check {
        // Git may have checked the file out with CRLF.
        let current = std::fs::read_to_string(&path).unwrap_or_default().replace('\r', "");
        if current != text {
            eprintln!("notices: {OUTPUT} is stale – run: cargo run --manifest-path tools/notices/Cargo.toml");
            return ExitCode::FAILURE;
        }
        eprintln!("notices: {OUTPUT} is up to date ({} crates)", crates.len());
        return ExitCode::SUCCESS;
    }
    if let Err(err) = std::fs::write(&path, text) {
        eprintln!("notices: {}: {err}", path.display());
        return ExitCode::FAILURE;
    }
    eprintln!("notices: wrote {OUTPUT} ({} crates)", crates.len());
    ExitCode::SUCCESS
}

/// The third-party crates of all platforms, sorted by name and version.
fn collect(root: &Path) -> Result<Vec<Crate>, String> {
    let mut found: BTreeMap<(String, String), Crate> = BTreeMap::new();
    for target in TARGETS {
        let metadata = metadata(root, target)?;
        for package in reached(&metadata) {
            let name = string(package, "name");
            let version = string(package, "version");
            if found.contains_key(&(name.clone(), version.clone())) {
                continue;
            }
            let krate = describe(package)?;
            found.insert((name, version), krate);
        }
    }
    Ok(found.into_values().collect())
}

fn metadata(root: &Path, target: &str) -> Result<Value, String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--locked", "--filter-platform", target, "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .output()
        .map_err(|err| format!("cargo metadata: {err}"))?;
    if !output.status.success() {
        return Err(format!("cargo metadata for {target}: {}", String::from_utf8_lossy(&output.stderr)));
    }
    serde_json::from_slice(&output.stdout).map_err(|err| format!("cargo metadata for {target}: {err}"))
}

/// The packages reached from the workspace's members through normal and
/// build dependencies, the members themselves and other local ones left out.
fn reached(metadata: &Value) -> Vec<&Value> {
    let packages: HashMap<&str, &Value> =
        metadata["packages"].as_array().into_iter().flatten().map(|p| (p["id"].as_str().unwrap_or_default(), p)).collect();
    let nodes: HashMap<&str, &Value> = metadata["resolve"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|n| (n["id"].as_str().unwrap_or_default(), n))
        .collect();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut queue: VecDeque<&str> = metadata["workspace_members"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    while let Some(id) = queue.pop_front() {
        if !seen.insert(id) {
            continue;
        }
        let Some(node) = nodes.get(id) else { continue };
        for dep in node["deps"].as_array().into_iter().flatten() {
            let used = dep["dep_kinds"].as_array().into_iter().flatten().any(|kind| kind["kind"].as_str() != Some("dev"));
            if used && let Some(dep_id) = dep["pkg"].as_str() {
                queue.push_back(dep_id);
            }
        }
    }
    seen.into_iter().filter_map(|id| packages.get(id).copied()).filter(|p| !p["source"].is_null()).collect()
}

fn string(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_string()
}

fn describe(package: &Value) -> Result<Crate, String> {
    let name = string(package, "name");
    let version = string(package, "version");
    let manifest = PathBuf::from(string(package, "manifest_path"));
    let dir = manifest.parent().ok_or_else(|| format!("{name} {version}: no folder"))?;
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|err| format!("{name} {version}: {}: {err}", dir.display()))?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_file()))
        .map(|entry| entry.path())
        .filter(|path| {
            let file = path.file_name().map(|f| f.to_string_lossy().to_lowercase()).unwrap_or_default();
            LICENSE_FILES.iter().any(|start| file.starts_with(start))
        })
        .collect();
    // A license file named in the manifest, wherever it lies.
    if let Some(own) = package["license_file"].as_str() {
        let own = dir.join(own);
        if own.is_file() && !files.iter().any(|f| same_file(f, &own)) {
            files.push(own);
        }
    }
    files.sort_by_key(|path| path.file_name().map(|f| f.to_string_lossy().to_lowercase()));
    let mut texts = Vec::new();
    for file in files {
        let bytes = std::fs::read(&file).map_err(|err| format!("{}: {err}", file.display()))?;
        let text = tidy(&String::from_utf8_lossy(&bytes));
        if !text.is_empty() && !texts.contains(&text) {
            texts.push(text);
        }
    }
    let license = match (package["license"].as_str(), package["license_file"].as_str()) {
        (Some(license), _) => license.to_string(),
        (None, Some(_)) => "see its license text".to_string(),
        (None, None) => "not stated".to_string(),
    };
    let standard = texts.is_empty();
    if standard {
        let authors: Vec<&str> = package["authors"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let holders = match (authors.is_empty(), package["repository"].as_str()) {
            (false, _) => authors.join(", "),
            (true, Some(repository)) => format!("the authors of {repository}"),
            (true, None) => format!("the authors of {name}"),
        };
        texts.push(standard_text(&license, &holders).ok_or_else(|| {
            format!("{name} {version} ships no license text, and there is no standard one for {license} here")
        })?);
    }
    Ok(Crate { name, version, license, repository: package["repository"].as_str().map(str::to_string), texts, standard })
}

/// The standard text of a license offered: Apache-2.0's where it is one of
/// the choices – it needs no copyright line –, else MIT's with `holders` as
/// the copyright holders.
fn standard_text(license: &str, holders: &str) -> Option<String> {
    if license.contains(['(', ')']) || license.contains(" AND ") || license.contains(" WITH ") {
        return None;
    }
    let choices: Vec<&str> = license.split([' ', '/']).filter(|word| !word.is_empty() && *word != "OR").collect();
    if choices.contains(&"Apache-2.0") {
        return Some(tidy(APACHE));
    }
    if !choices.contains(&"MIT") {
        return None;
    }
    // The terms of Platzwart's own MIT license, below its copyright line.
    let terms = MIT.split_once("Permission is hereby granted").map(|(_, rest)| rest)?;
    Some(tidy(&format!("MIT License\n\nCopyright (c) {holders}\n\nPermission is hereby granted{terms}")))
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Line breaks as `\n`, no spaces at the ends of lines, no empty lines
/// before or after: the same text reads the same on every system.
fn tidy(text: &str) -> String {
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    lines.join("\n").trim_matches('\n').to_string()
}

/// Two texts that differ only in spacing are the same license.
fn key(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn render(crates: &[Crate]) -> String {
    // Each text once, numbered as first used.
    let mut numbers: HashMap<String, usize> = HashMap::new();
    let mut texts: Vec<(&str, Vec<String>)> = Vec::new();
    let mut crate_texts: Vec<Vec<usize>> = Vec::new();
    for krate in crates {
        let mut own = Vec::new();
        for text in &krate.texts {
            let number = *numbers.entry(key(text)).or_insert_with(|| {
                texts.push((text, Vec::new()));
                texts.len()
            });
            texts[number - 1].1.push(format!("{} {}", krate.name, krate.version));
            if !own.contains(&number) {
                own.push(number);
            }
        }
        crate_texts.push(own);
    }

    let rule = "-".repeat(78);
    let mut out = String::new();
    out.push_str("THIRD-PARTY SOFTWARE NOTICES\n============================\n\n");
    out.push_str(&wrap(
        "Platzwart is built with the open source Rust crates (libraries) listed \
         below, each used under the license named for it. Where a crate offers a \
         choice of licenses (\"OR\"), all license texts it ships are given; where \
         it ships none, the standard text of its license. The source code of \
         every crate is available on crates.io at the address given, and in its \
         repository.",
        "",
    ));
    out.push_str("\n\n");
    out.push_str(&wrap(
        &format!(
            "This list covers the builds for Windows (x64), macOS (Apple Silicon \
             and Intel) and Linux (x64): {} crates. It is generated by tools/notices from Cargo.lock.",
            crates.len()
        ),
        "",
    ));
    out.push_str("\n\nCRATES\n------\n\n");
    for (krate, own) in crates.iter().zip(&crate_texts) {
        out.push_str(&format!("{} {}\n", krate.name, krate.version));
        out.push_str(&format!("    License: {}\n", krate.license));
        out.push_str(&format!("    Source: https://crates.io/crates/{}/{}\n", krate.name, krate.version));
        if let Some(repository) = &krate.repository {
            out.push_str(&format!("    Repository: {repository}\n"));
        }
        let list = own.iter().map(|n| format!("[{n}]")).collect::<Vec<_>>().join(", ");
        if krate.standard {
            out.push_str(&wrap(
                &format!(
                    "    License text: {list} – the crate ships none; this is the standard text of \
                     its license, with the authors its manifest names (or its repository) where \
                     the license needs a copyright line"
                ),
                "        ",
            ));
            out.push('\n');
        } else {
            out.push_str(&format!("    License text: {list}\n"));
        }
        out.push('\n');
    }
    out.push_str("\nLICENSE TEXTS\n-------------\n");
    for (ix, (text, users)) in texts.iter().enumerate() {
        out.push_str(&format!("\n{rule}\n"));
        out.push_str(&wrap(&format!("[{}] Used by: {}", ix + 1, users.join(", ")), "    "));
        out.push_str(&format!("\n{rule}\n\n{text}\n"));
    }
    out
}

/// `text` in lines of at most 78 characters, the first indented as `text`
/// is, the following ones by `indent`.
fn wrap(text: &str, indent: &str) -> String {
    let mut out = String::new();
    let mut line = text[..text.len() - text.trim_start().len()].to_string();
    let mut words = 0;
    for word in text.split_whitespace() {
        if words > 0 && line.chars().count() + 1 + word.chars().count() > 78 {
            out.push_str(&line);
            out.push('\n');
            line = indent.to_string();
            words = 0;
        }
        if words > 0 {
            line.push(' ');
        }
        line.push_str(word);
        words += 1;
    }
    out.push_str(&line);
    out
}

#[cfg(test)]
mod tests {
    use super::{key, tidy, wrap};

    #[test]
    fn texts_read_the_same_everywhere() {
        assert_eq!(tidy("\u{feff}\r\n\r\nMIT License  \r\n\r\nCopyright\r\n\n"), "MIT License\n\nCopyright");
        assert_eq!(key("a  b\n\nc"), key("a b c"));
        let wrapped = wrap(&"wort ".repeat(40), "  ");
        assert_eq!(wrapped.lines().map(str::len).collect::<Vec<_>>(), [74, 76, 51]);
        assert!(wrapped.lines().skip(1).all(|l| l.starts_with("  wort")));
        assert_eq!(wrap("    a  b\nc", "  "), "    a b c");
        assert!(super::standard_text("MIT OR Apache-2.0", "Ada").is_some_and(|t| t.trim_start().starts_with("Apache License")));
        assert!(super::standard_text("MIT/Apache-2.0", "Ada").is_some_and(|t| t.trim_start().starts_with("Apache License")));
        let mit = super::standard_text("MIT", "Ada <ada@example.org>").unwrap();
        assert!(mit.starts_with("MIT License\n\nCopyright (c) Ada <ada@example.org>\n\nPermission is hereby granted"));
        assert!(mit.ends_with("SOFTWARE."));
        assert_eq!(super::standard_text("BSD-3-Clause", "Ada"), None);
        assert_eq!(super::standard_text("(MIT OR Apache-2.0) AND Unicode-3.0", "Ada"), None);
    }
}
