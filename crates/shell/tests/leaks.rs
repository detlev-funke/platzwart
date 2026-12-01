//! GDI / USER handle leak check for the icon conversion. Runs in its own test
//! binary (one test, one process) so no other test allocates handles
//! meanwhile.

#![cfg(windows)]

use std::path::Path;

use platzwart_shell::{IconSize, folder_icon, icon_for_extension, icon_for_path};
use windows_sys::Win32::System::Threading::{
    GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources,
};

fn handle_counts() -> (u32, u32) {
    // SAFETY: GetCurrentProcess returns a pseudo handle that is always valid;
    // GetGuiResources only reads counters.
    unsafe {
        let process = GetCurrentProcess();
        (
            GetGuiResources(process, GR_GDIOBJECTS),
            GetGuiResources(process, GR_USEROBJECTS),
        )
    }
}

fn load_icons() {
    for size in [IconSize::Small, IconSize::Large] {
        for ext in ["txt", "rs", "png", "", "zip"] {
            assert!(icon_for_extension(ext, size).is_some());
        }
        assert!(folder_icon(size, false).is_some());
        assert!(icon_for_path(Path::new(r"C:\Windows\explorer.exe"), size).is_some());
        assert!(icon_for_path(Path::new(r"C:\"), size).is_some());
    }
}

#[test]
fn icon_conversion_does_not_leak_handles() {
    // Warm up the shell's caches (image lists, icon cache) first.
    for _ in 0..3 {
        load_icons();
    }
    let (gdi_before, user_before) = handle_counts();
    for _ in 0..100 {
        load_icons(); // 1800 icons
    }
    let (gdi_after, user_after) = handle_counts();
    assert!(
        gdi_after <= gdi_before + 5,
        "GDI objects grew from {gdi_before} to {gdi_after}"
    );
    assert!(
        user_after <= user_before + 5,
        "USER objects grew from {user_before} to {user_after}"
    );
    eprintln!("GDI {gdi_before} -> {gdi_after}, USER {user_before} -> {user_after}");
}
