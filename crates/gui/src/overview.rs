//! "What Platzwart can do": twelve tiles, one feature each – its title on
//! top, a torn-off glimpse of it and two short lines. The glimpses are
//! drawn here, with made-up entries, so they follow the language, light or
//! dark and the zoom. Shown at the first start (or at every start, if asked
//! for) and from the settings; where the window is too small, it scrolls.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;
use platzwart_core::{browse, format};

use crate::chip_help::Look;
use crate::search_chips::ChipKind;

/// A tile's width, and the room between tiles.
const TILE: f32 = 224.;
const GAP: f32 = 12.;
/// The glimpse's height.
const GLIMPSE: f32 = 88.;
/// At most this many tiles side by side.
const MAX_COLUMNS: usize = 4;

/// What the settings file says: shown at every start, or the first start is past.
const EVERY_START: &str = "bei-jedem-start";
const SHOWN: &str = "gezeigt";

/// "Show at every start", as last read or set.
static AT_EVERY_START: AtomicBool = AtomicBool::new(false);

struct Feature {
    icon: IconName,
    title: &'static str,
    lines: [&'static str; 2],
    glimpse: fn(&App) -> AnyElement,
}

fn features() -> [Feature; 12] {
    [
        Feature {
            icon: IconName::ChartPie,
            title: tr!("Space at a glance"),
            lines: [tr!("All drives are read at the start"), tr!("Every folder shows its size")],
            glimpse: space,
        },
        Feature {
            icon: IconName::Search,
            title: tr!("Search with chips"),
            lines: [tr!("Names at once, contents alongside"), tr!("*.pdf, folder/ and @code narrow it down")],
            glimpse: search,
        },
        Feature {
            icon: IconName::EyeOff,
            title: tr!("Exclusions"),
            lines: [tr!("Hide files and folders everywhere"), tr!("By name, type or size")],
            glimpse: exclusions,
        },
        Feature {
            icon: IconName::Copy,
            title: tr!("Copy and paste"),
            lines: [tr!("Works both ways with Explorer"), tr!("Takes only what is shown – exclusions count")],
            glimpse: copy_paste,
        },
        Feature {
            icon: IconName::ClipboardList,
            title: tr!("Clipboard"),
            lines: [tr!("Shows what is on it right now"), tr!("Every format, as a view or as source")],
            glimpse: clipboard,
        },
        Feature {
            icon: IconName::Eye,
            title: tr!("Preview"),
            lines: [tr!("Code, Markdown, JSON, PDF, Office"), tr!("Archives show what they hold")],
            glimpse: preview,
        },
        Feature {
            icon: IconName::Image,
            title: tr!("Pictures with zoom"),
            lines: [tr!("Fast – the next ones load ahead"), tr!("Space for full screen, hold the mouse for 100 %")],
            glimpse: picture,
        },
        Feature {
            icon: IconName::Images,
            title: tr!("Photos and marks"),
            lines: [tr!("Date taken, camera, dimensions"), tr!("[1] … [9] put files on lists")],
            glimpse: photos,
        },
        Feature {
            icon: IconName::TextCursorInput,
            title: tr!("Rename many"),
            lines: [tr!("See every new name before anything changes"), tr!("Ctrl+Z undoes it")],
            glimpse: rename,
        },
        Feature {
            icon: IconName::FileArchive,
            title: tr!("Archives and GnuPG"),
            lines: [tr!("Pack ZIP, 7z and tar, unpack safely"), tr!("Encrypt and decrypt")],
            glimpse: archives,
        },
        Feature {
            icon: IconName::SquareTerminal,
            title: tr!("Console and network"),
            lines: [tr!("PowerShell, Git Bash … in a panel"), tr!("SSH hosts and LocalSend")],
            glimpse: console,
        },
        Feature {
            icon: IconName::LayoutGrid,
            title: tr!("Treemap"),
            lines: [tr!("Area is size, color is type"), tr!("Double-click zooms in")],
            glimpse: treemap,
        },
    ]
}

/// The dialog. `Esc`, the button or a click beside it closes it.
pub fn open(window: &mut Window, cx: &mut App) {
    AT_EVERY_START.store(read().as_deref().is_some_and(|s| s.trim() == EVERY_START), Ordering::Relaxed);
    window.open_dialog(cx, |dialog, window, cx| {
        let columns = columns(window.viewport_size().width);
        let tiles: Vec<AnyElement> = features().iter().enumerate().map(|(ix, feature)| tile(ix, feature, cx)).collect();
        dialog
            .title(tr!("What Platzwart can do"))
            .w(px(columns as f32 * TILE + (columns - 1) as f32 * GAP + 48.))
            .child(div().grid().grid_cols(columns as u16).gap(px(GAP)).children(tiles))
            .footer(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .child(
                        Checkbox::new("overview-every-start")
                            .label(tr!("Show at every start"))
                            .checked(AT_EVERY_START.load(Ordering::Relaxed))
                            .on_click(|checked: &bool, window, _| {
                                AT_EVERY_START.store(*checked, Ordering::Relaxed);
                                write(if *checked { EVERY_START } else { SHOWN });
                                window.refresh();
                            }),
                    )
                    .child(Button::new("overview-close").primary().label(tr!("Let’s go")).on_click(|_, window, cx| window.close_dialog(cx))),
            )
    });
}

/// At the start: the overview, if it is due – at the first start, or at
/// every one if asked for. From then on the first start is past.
pub fn open_if_due(window: &mut Window, cx: &mut App) {
    let saved = read();
    if !due(saved.as_deref()) {
        return;
    }
    if saved.is_none() {
        write(SHOWN);
    }
    open(window, cx);
}

/// Due: nothing saved yet (the first start), or "at every start".
fn due(saved: Option<&str>) -> bool {
    saved.is_none_or(|s| s.trim() == EVERY_START)
}

/// As many tiles side by side as fit (the dialog keeps a margin), at most four.
fn columns(width: Pixels) -> usize {
    let room = width.as_f32() - 96.;
    (((room + GAP) / (TILE + GAP)).floor().max(1.) as usize).min(MAX_COLUMNS)
}

fn file() -> Option<PathBuf> {
    browse::config_dir().map(|d| d.join("uebersicht.txt"))
}

fn read() -> Option<String> {
    file().and_then(|f| std::fs::read_to_string(f).ok())
}

fn write(text: &str) {
    // Tests must not touch the real settings.
    let Some(file) = file().filter(|_| !cfg!(test)) else { return };
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(file, format!("{text}\n"));
}

/// One tile: title on top, the glimpse, two lines.
fn tile(ix: usize, feature: &Feature, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let lines = feature.lines.iter().map(|line| {
        h_flex().items_start().gap_1p5().child("•").child(div().flex_1().min_w(px(0.)).child(*line))
    });
    v_flex()
        .id(("feature", ix))
        .debug_selector(move || format!("feature-{ix}"))
        .rounded_lg()
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .overflow_hidden()
        .child(
            h_flex()
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(theme.border)
                .child(Icon::new(feature.icon).small().text_color(theme.muted_foreground))
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(feature.title)),
        )
        .child(
            div()
                .relative()
                .h(px(GLIMPSE))
                .overflow_hidden()
                .bg(theme.secondary)
                .px_3()
                .py_2()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child((feature.glimpse)(cx))
                .child(torn(theme.background)),
        )
        .child(v_flex().px_3().pt_1p5().pb_3().gap_0p5().text_xs().text_color(theme.foreground).children(lines))
        .into_any_element()
}

/// The glimpse's lower edge, torn off: a jagged strip in the tile's color.
fn torn(color: Hsla) -> impl IntoElement {
    const DEPTHS: [f32; 17] = [0.3, 0.9, 0.2, 0.7, 0.4, 1.0, 0.1, 0.6, 0.3, 0.8, 0.2, 0.9, 0.5, 0.1, 0.7, 0.3, 0.8];
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let mut path = PathBuilder::fill();
            let (left, bottom, width, depth) = (bounds.left(), bounds.bottom(), bounds.size.width, bounds.size.height);
            path.move_to(point(left, bottom));
            for (ix, d) in DEPTHS.iter().enumerate() {
                let x = left + width * (ix as f32 / (DEPTHS.len() - 1) as f32);
                path.line_to(point(x, bottom - depth * *d));
            }
            path.line_to(point(left + width, bottom));
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .absolute()
    .left_0()
    .right_0()
    .bottom_0()
    .h(px(9.))
}

// --- the glimpses ------------------------------------------------------------

fn mono() -> &'static str {
    if cfg!(target_os = "macos") { "Menlo" } else { "Consolas" }
}

/// An entry as the lists show it: icon, name, something at the end.
fn entry(icon: IconName, name: impl Into<SharedString>, end: Option<String>) -> Div {
    h_flex()
        .gap_1p5()
        .whitespace_nowrap()
        .overflow_hidden()
        .child(Icon::new(icon).xsmall())
        .child(div().flex_1().min_w(px(0.)).overflow_hidden().child(name.into()))
        .children(end)
}

/// A chip as in the search field.
fn chip(kind: ChipKind) -> AnyElement {
    let look = Look::of(&kind);
    let color = look.color();
    h_flex()
        .flex_shrink_0()
        .gap_0p5()
        .px_1()
        .rounded_md()
        .border_1()
        .border_color(color.opacity(0.45))
        .bg(color.opacity(0.12))
        .child(Icon::new(look.icon()).xsmall().text_color(color))
        .child(kind.label())
        .into_any_element()
}

fn space(cx: &App) -> AnyElement {
    let bar = cx.theme().primary;
    let folders = [(tr!("Documents"), 48_300_000_000u64, 0.8), (tr!("Pictures"), 21_700_000_000, 0.36), (tr!("Music"), 6_200_000_000, 0.1)];
    v_flex()
        .gap_1()
        .children(folders.into_iter().map(|(name, size, share)| {
            v_flex()
                .gap_0p5()
                .child(entry(IconName::Folder, name, Some(format::bytes(size))))
                .child(div().h(px(3.)).w(relative(share)).rounded_sm().bg(bar))
        }))
        .into_any_element()
}

fn search(cx: &App) -> AnyElement {
    let theme = cx.theme();
    v_flex()
        .gap_1()
        .child(
            h_flex()
                .gap_1()
                .px_1()
                .py_0p5()
                .rounded_md()
                .border_1()
                .border_color(theme.input)
                .bg(theme.background)
                .text_color(theme.foreground)
                .overflow_hidden()
                .child(chip(ChipKind::Extension("pdf".into())))
                .child(chip(ChipKind::Group("code")))
                .child("2026"),
        )
        .child(entry(IconName::FileText, "2026_03.pdf", Some(format::bytes(840_000))))
        .child(entry(IconName::FileCode, "report_2026.rs", Some(format::bytes(12_400))))
        .into_any_element()
}

fn exclusions(cx: &App) -> AnyElement {
    let theme = cx.theme();
    v_flex()
        .gap_1p5()
        .child(
            h_flex()
                .gap_1()
                .flex_wrap()
                .child(chip(ChipKind::Folder("node_modules".into())))
                .child(chip(ChipKind::Extension("log".into()))),
        )
        .child(
            div()
                .relative()
                .h(px(4.))
                .rounded_sm()
                .bg(theme.border)
                .child(div().absolute().top_0().bottom_0().left(relative(0.2)).w(relative(0.45)).rounded_sm().bg(theme.primary)),
        )
        .child(format!("{} – {}", format::bytes(1_000_000), format::bytes(2_000_000_000)))
        .into_any_element()
}

fn copy_paste(cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground.opacity(0.6);
    v_flex()
        .gap_0p5()
        .child(entry(IconName::Folder, "src", None))
        .child(entry(IconName::Folder, "node_modules", None).text_color(muted).line_through())
        .child(entry(IconName::File, "README.md", None))
        .child(entry(IconName::ClipboardPaste, "D:\\Backup", None))
        .into_any_element()
}

fn clipboard(_: &App) -> AnyElement {
    v_flex()
        .gap_0p5()
        .font_family(mono())
        .child(entry(IconName::Code, "text/html", Some(format::bytes(4_200))))
        .child(entry(IconName::Image, "image/png", Some(format::bytes(120_000))))
        .child(entry(IconName::FileText, "text/plain", Some(format::bytes(900))))
        .into_any_element()
}

fn preview(cx: &App) -> AnyElement {
    let text = cx.theme().foreground;
    let (keyword, call, string) = (hsla(0.92, 0.55, 0.55, 1.), hsla(0.58, 0.6, 0.55, 1.), hsla(0.4, 0.5, 0.42, 1.));
    let span = |s: &'static str, color: Hsla| div().text_color(color).child(s);
    v_flex()
        .font_family(mono())
        .text_color(text)
        .child(h_flex().child(span("fn ", keyword)).child("main() {"))
        .child(h_flex().child("    ").child(span("scan", call)).child("(").child(span("\"C:\\\\\"", string)).child(");"))
        .child("}")
        .into_any_element()
}

fn picture(_: &App) -> AnyElement {
    let landscape = canvas(
        |_, _, _| {},
        |bounds, _, window, _| {
            let (left, top, w, h) = (bounds.left(), bounds.top(), bounds.size.width, bounds.size.height);
            window.paint_quad(fill(bounds, hsla(0.57, 0.45, 0.72, 1.)));
            let sun = Bounds::centered_at(point(left + w * 0.72, top + h * 0.3), size(px(18.), px(18.)));
            window.paint_quad(fill(sun, hsla(0.13, 0.9, 0.62, 1.)).corner_radii(px(9.)));
            let mut hills = PathBuilder::fill();
            hills.add_polygon(
                &[
                    point(left, top + h),
                    point(left, top + h * 0.7),
                    point(left + w * 0.28, top + h * 0.38),
                    point(left + w * 0.5, top + h * 0.66),
                    point(left + w * 0.68, top + h * 0.5),
                    point(left + w, top + h * 0.78),
                    point(left + w, top + h),
                ],
                true,
            );
            if let Ok(hills) = hills.build() {
                window.paint_path(hills, hsla(0.36, 0.35, 0.4, 1.));
            }
        },
    )
    .size_full();
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .child(landscape)
        .child(
            div()
                .absolute()
                .right(px(10.))
                .bottom(px(14.))
                .px_1()
                .rounded_sm()
                .bg(hsla(0., 0., 0., 0.6))
                .text_color(white())
                .child("100 %"),
        )
        .into_any_element()
}

fn photos(cx: &App) -> AnyElement {
    let marked = || crate::marks::badges(&["1".to_string()], cx);
    let photo = |hue: f32, badge: Option<AnyElement>| {
        div()
            .relative()
            .w(px(48.))
            .h(px(36.))
            .rounded_sm()
            .bg(hsla(hue, 0.4, 0.62, 1.))
            .children(badge.map(|b| div().absolute().top(px(2.)).left(px(2.)).child(b)))
    };
    v_flex()
        .gap_1()
        .child(h_flex().gap_1().child(photo(0.45, marked())).child(photo(0.58, None)).child(photo(0.05, marked())))
        .child(div().whitespace_nowrap().child("6000 × 4000 · 2026-07-14"))
        .into_any_element()
}

fn rename(cx: &App) -> AnyElement {
    let new = cx.theme().foreground;
    let pair = |old: &'static str, renamed: &'static str| {
        h_flex()
            .gap_1()
            .whitespace_nowrap()
            .child(old)
            .child(Icon::new(IconName::ArrowRight).xsmall())
            .child(div().text_color(new).child(renamed))
    };
    v_flex()
        .gap_0p5()
        .child(pair("IMG_0412.jpg", "0714_01.jpg"))
        .child(pair("IMG_0413.jpg", "0714_02.jpg"))
        .child(pair("IMG_0415.jpg", "0714_03.jpg"))
        .into_any_element()
}

fn archives(_: &App) -> AnyElement {
    v_flex()
        .gap_0p5()
        .child(entry(IconName::FileArchive, "backup.7z", Some(format::bytes(1_240_000_000))))
        .child(entry(IconName::PackageOpen, "photos.zip", Some(format::bytes(310_000_000))))
        .child(entry(IconName::Lock, "2026.pdf.gpg", Some(format::bytes(2_100_000))))
        .into_any_element()
}

fn console(cx: &App) -> AnyElement {
    let text = cx.theme().foreground;
    v_flex()
        .gap_0p5()
        .child(div().font_family(mono()).text_color(text).child("PS C:\\> git status"))
        .child(div().font_family(mono()).text_color(hsla(0.4, 0.5, 0.42, 1.)).child("On branch main"))
        .child(entry(IconName::Server, "nas.local", None))
        .into_any_element()
}

fn treemap(cx: &App) -> AnyElement {
    let lightness = if cx.theme().is_dark() { 0.58 } else { 0.68 };
    let block = |hue: f32| div().rounded_sm().bg(hsla(hue, 0.5, lightness, 1.));
    h_flex()
        .gap_0p5()
        .h(px(GLIMPSE - 16.))
        .child(block(0.75).w(relative(0.46)).h_full())
        .child(
            v_flex()
                .flex_1()
                .h_full()
                .gap_0p5()
                .child(h_flex().flex_1().gap_0p5().child(block(0.08).flex_1().h_full()).child(block(0.33).w(relative(0.35)).h_full()))
                .child(h_flex().flex_1().gap_0p5().child(block(0.58).w(relative(0.6)).h_full()).child(block(0.95).flex_1().h_full())),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{MAX_COLUMNS, columns, due, open};
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{
        AppContext as _, Bounds, Context, IntoElement, Render, Styled as _, TestAppContext, VisualTestContext, Window, WindowBounds,
        WindowOptions, div, point, px, size,
    };

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    /// Shown at the first start (nothing saved yet) and when asked for at
    /// every start – not after it was shown once.
    #[test]
    fn when_it_is_shown() {
        assert!(due(None));
        assert!(due(Some("bei-jedem-start\n")));
        assert!(!due(Some("gezeigt\n")));
    }

    /// Four side by side where there is room, fewer in a narrow window –
    /// always at least one.
    #[test]
    fn tiles_side_by_side() {
        assert_eq!(columns(px(1600.)), MAX_COLUMNS);
        assert_eq!(columns(px(800.)), 3);
        assert_eq!(columns(px(560.)), 2);
        assert_eq!(columns(px(200.)), 1);
    }

    /// All twelve tiles are drawn, in a window too small for them (it
    /// scrolls); Esc closes it. (A window that is never shown.)
    #[gpui_kit::test]
    fn twelve_tiles(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.update(|cx| {
            let bounds = Bounds { origin: point(px(0.), px(0.)), size: size(px(900.), px(500.)) };
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| Blank)).expect("test window").0
        });
        let cx = &mut VisualTestContext::from_window(window, cx);
        cx.update(open);
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        for ix in 0..12 {
            assert!(cx.debug_bounds(Box::leak(format!("feature-{ix}").into_boxed_str())).is_some(), "tile {ix} drawn");
        }
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.executor().advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
    }
}
