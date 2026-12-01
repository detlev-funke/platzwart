//! Zoom: scales fonts and row heights. Set with Strg + mouse wheel or the
//! slider in the settings card; remembered between runs.

use gpui_kit::component::{ActiveTheme as _, Theme};
use gpui_kit::{App, Pixels, Window, px};
use platzwart_core::browse;

const BASE_FONT: f32 = 16.0;
const BASE_MONO: f32 = 13.0;
pub const MIN: f32 = 0.7;
pub const MAX: f32 = 2.0;

/// The current zoom factor (1.0 = 100 %).
pub fn factor(cx: &App) -> f32 {
    cx.theme().font_size.as_f32() / BASE_FONT
}

/// A length scaled with the zoom.
pub fn scaled(value: f32, cx: &App) -> Pixels {
    px((value * factor(cx)).round())
}

pub fn set(factor: f32, window: &mut Window, cx: &mut App) {
    let factor = (factor * 20.0).round() / 20.0; // 5 % steps
    let factor = factor.clamp(MIN, MAX);
    let theme = Theme::global_mut(cx);
    theme.font_size = px(BASE_FONT * factor);
    theme.mono_font_size = px(BASE_MONO * factor);
    window.refresh();
    if let Some(file) = file() {
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(file, format!("{factor}\n"));
    }
}

/// Apply the remembered zoom (at startup).
pub fn restore(window: &mut Window, cx: &mut App) {
    let saved = file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| t.trim().parse::<f32>().ok());
    if let Some(factor) = saved.filter(|f| (MIN..=MAX).contains(f)) {
        set(factor, window, cx);
    }
}

fn file() -> Option<std::path::PathBuf> {
    browse::config_dir().map(|d| d.join("zoom.txt"))
}
