//! Memory for file contents between content searches: the cache lives as
//! long as the app, its size is a setting (remembered, 512 MB at first).

use std::sync::Arc;

use gpui_kit::{App, Global};
use platzwart_core::browse;
use platzwart_core::content_cache::ContentCache;
use platzwart_core::format;

/// The sizes the setting offers, in MB (0: off).
pub const STEPS_MB: &[u64] = &[0, 64, 128, 256, 512, 1024, 2048, 4096, 8192];
const DEFAULT_MB: u64 = 512;
const MB: u64 = 1024 * 1024;

struct Memory {
    cache: Arc<ContentCache>,
    mb: u64,
}

impl Global for Memory {}

fn memory(cx: &mut App) -> &Memory {
    if !cx.has_global::<Memory>() {
        cx.set_global(Memory { cache: Arc::new(ContentCache::new(DEFAULT_MB * MB)), mb: DEFAULT_MB });
    }
    cx.global::<Memory>()
}

/// The cache content searches read from and fill.
pub fn cache(cx: &mut App) -> Arc<ContentCache> {
    memory(cx).cache.clone()
}

/// The size set, in MB.
pub fn size_mb(cx: &mut App) -> u64 {
    memory(cx).mb
}

/// Changes the size (a smaller one drops files right away) and remembers it.
pub fn set_size_mb(mb: u64, cx: &mut App) {
    let cache = cache(cx);
    cache.set_budget(mb * MB);
    cx.set_global(Memory { cache, mb });
    // Tests must not touch the real settings.
    if let Some(file) = file().filter(|_| !cfg!(test)) {
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(file, format!("{mb}\n"));
    }
}

/// Applies the remembered size (at startup).
pub fn restore(cx: &mut App) {
    let mb = file()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|t| t.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_MB);
    cx.set_global(Memory { cache: Arc::new(ContentCache::new(mb * MB)), mb });
}

/// A size of the setting as shown: "512 MB", "2 GB" or "Off".
pub fn size_label(mb: u64) -> String {
    if mb == 0 { tr!("Off").to_string() } else { format::bytes(mb * MB) }
}

/// The position of `mb` among [`STEPS_MB`] (the nearest one below).
pub fn step_of(mb: u64) -> usize {
    STEPS_MB.iter().rposition(|&step| step <= mb).unwrap_or(0)
}

/// One line for the status bar: how full the cache is, and how much of the
/// last content search came from it.
pub fn status_line(last_search: Option<(u64, u64)>, cx: &mut App) -> String {
    let stats = cache(cx).stats();
    let mut line = if stats.budget == 0 {
        tr!("Content cache: off").to_string()
    } else {
        trn!(
            stats.files,
            "Content cache: {n} file, {unpacked} kept in {used} of {budget}",
            "Content cache: {n} files, {unpacked} kept in {used} of {budget}",
            unpacked = format::bytes(stats.unpacked),
            used = format::bytes(stats.used),
            budget = format::bytes(stats.budget)
        )
    };
    if let Some((from_memory, searched)) = last_search.filter(|(_, searched)| *searched > 0) {
        line.push_str(" · ");
        line.push_str(&tr!(
            "last search: {memory} of {files} files from memory",
            memory = format::count(from_memory),
            files = format::count(searched)
        ));
    }
    line
}

fn file() -> Option<std::path::PathBuf> {
    browse::config_dir().map(|d| d.join("inhaltscache.txt"))
}

#[cfg(test)]
mod tests {
    use super::{STEPS_MB, cache, set_size_mb, size_mb, step_of};
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn size_setting_reaches_the_cache(cx: &mut TestAppContext) {
        cx.update(|cx| {
            assert_eq!(size_mb(cx), 512);
            let before = cache(cx);
            set_size_mb(64, cx);
            assert_eq!(before.budget(), 64 * 1024 * 1024, "the same cache, resized");
            set_size_mb(0, cx);
            assert_eq!(cache(cx).budget(), 0);
        });
        assert_eq!(STEPS_MB[step_of(512)], 512);
        assert_eq!(STEPS_MB[step_of(700)], 512);
        assert_eq!(step_of(0), 0);
    }
}
