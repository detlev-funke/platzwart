//! How much of a file the preview reads – and of a form the clipboard card
//! shows: a setting, remembered; 100 MB at first. Text beyond it (or beyond
//! 8 MB) is shown in the line view: read-only, but whole.

use gpui_kit::{App, Global};
use platzwart_core::{format, settings};

/// The sizes the setting offers, in MB.
pub const STEPS_MB: &[u64] = &[1, 4, 16, 64, 100, 256, 512, 1024];
const DEFAULT_MB: u64 = 100;
const MB: u64 = 1024 * 1024;

struct Limit(u64);

impl Global for Limit {}

/// The size set, in MB.
pub fn mb(cx: &App) -> u64 {
    cx.try_global::<Limit>().map_or(DEFAULT_MB, |limit| limit.0)
}

/// The size set, in bytes.
pub fn bytes(cx: &App) -> u64 {
    mb(cx) * MB
}

/// Changes the size and remembers it.
pub fn set_mb(mb: u64, cx: &mut App) {
    cx.set_global(Limit(mb));
    let _ = settings::write(FILE, &format!("{mb}\n"));
}

/// Applies the remembered size (at startup).
pub fn restore(cx: &mut App) {
    let mb = settings::read(FILE)
        .and_then(|t| t.trim().parse::<u64>().ok())
        .filter(|&mb| mb > 0)
        .unwrap_or(DEFAULT_MB);
    cx.set_global(Limit(mb));
}

/// A size of the setting as shown: "100 MB", "1 GB".
pub fn label(mb: u64) -> String {
    format::bytes(mb * MB)
}

/// The position of `mb` among [`STEPS_MB`] (the nearest one below).
pub fn step_of(mb: u64) -> usize {
    STEPS_MB.iter().rposition(|&step| step <= mb).unwrap_or(0)
}

const FILE: &str = "vorschau.txt";

#[cfg(test)]
mod tests {
    use super::{STEPS_MB, bytes, mb, set_mb, step_of};
    use gpui_kit::TestAppContext;

    /// 100 MB unless set otherwise (here not written to the settings).
    #[gpui_kit::test]
    fn the_setting(cx: &mut TestAppContext) {
        cx.update(|cx| {
            assert_eq!(mb(cx), 100);
            assert_eq!(bytes(cx), 100 * 1024 * 1024);
            assert_eq!(STEPS_MB[step_of(100)], 100);
            assert_eq!(STEPS_MB[step_of(300)], 256);
            set_mb(4, cx);
            assert_eq!(mb(cx), 4);
        });
    }
}
