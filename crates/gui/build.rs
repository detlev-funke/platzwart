//! Embeds the app icon and the version into platzwart.exe on Windows (title
//! bar, taskbar, Explorer's file properties). The icon is rendered from
//! assets/platzwart.svg by tools/make-icon; the version is Cargo's, set once
//! for all crates in the workspace's Cargo.toml.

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
    // 0.1.0 → 0,1,0,0 (a pre-release suffix like -beta.1 is left out there).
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
}
