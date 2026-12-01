//! Embeds the app icon into platzwart.exe on Windows (title bar, taskbar,
//! Explorer). The icon is rendered from assets/platzwart.svg by tools/make-icon.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/platzwart.rc");
    println!("cargo:rerun-if-changed=../../assets/platzwart.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("../../assets/platzwart.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("compile Windows resources");
    }
}
