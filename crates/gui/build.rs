//! Embeds the app icon and the version into platzwart.exe on Windows (title
//! bar, taskbar, Explorer's file properties). The icon is rendered from
//! assets/platzwart.svg by tools/make-icon; the version is Cargo's, set once
//! for all crates in the workspace's Cargo.toml. Builds the Win+E helper
//! platzwart.exe carries, too.

use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=../../assets/platzwart.rc");
    println!("cargo:rerun-if-changed=../../assets/platzwart.ico");
    // The version lives there.
    println!("cargo:rerun-if-changed=../../Cargo.toml");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let assets = Path::new(&manifest).join("..").join("..").join("assets");
    let template = std::fs::read_to_string(assets.join("platzwart.rc")).expect("read assets/platzwart.rc");
    let version = std::env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
    // 2026.1205.1523 → 2026,1205,1523,0 (a suffix like -beta.1 is left out there).
    let mut numbers: Vec<String> = version
        .split(['-', '+'])
        .next()
        .unwrap_or("0")
        .split('.')
        .map(|part| part.parse::<u16>().unwrap_or(0).to_string())
        .collect();
    numbers.resize(4, "0".into());
    // A string in a resource script: backslashes doubled.
    let icon = assets.join("platzwart.ico").display().to_string().replace('\\', "\\\\");
    let script = template
        .replace("@ICON@", &icon)
        .replace("@VERSION_COMMAS@", &numbers.join(","))
        .replace("@VERSION@", &version);
    let out = Path::new(&std::env::var("OUT_DIR").expect("OUT_DIR")).join("platzwart.rc");
    std::fs::write(&out, script).expect("write platzwart.rc");
    embed_resource::compile(&out, embed_resource::NONE)
        .manifest_optional()
        .expect("compile Windows resources");
    build_win_e_helper(&manifest);
}

/// The Win+E helper (crates/win-e): a program of its own, so that it never
/// holds platzwart.exe, which carries it (`include_bytes!` in win_e.rs) and
/// unpacks it. It has no dependencies, so rustc alone builds it – Cargo
/// cannot hand one package's program to another's build.
fn build_win_e_helper(manifest: &str) {
    let source = Path::new(manifest).join("..").join("win-e").join("src").join("main.rs");
    println!("cargo:rerun-if-changed={}", source.display());
    let out = Path::new(&std::env::var("OUT_DIR").expect("OUT_DIR")).join("platzwart-win-e.exe");
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let target = std::env::var("TARGET").expect("TARGET");
    let status = std::process::Command::new(rustc)
        .args(["--edition", "2024", "--crate-type", "bin", "--crate-name", "platzwart_win_e", "--target", &target])
        // Small: it waits all day for one key.
        .args(["-C", "opt-level=s", "-C", "lto=fat", "-C", "codegen-units=1", "-C", "panic=abort"])
        .args(["-C", "debuginfo=0", "-C", "strip=symbols", "-o"])
        .arg(&out)
        .arg(&source)
        .status()
        .expect("run rustc for the Win+E helper");
    assert!(status.success(), "building the Win+E helper failed");
}
