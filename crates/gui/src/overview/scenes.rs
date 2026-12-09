//! The "screenshots" beside the instructions: each feature as it looks in
//! Platzwart, in a small window. Drawn here, with made-up entries, like the
//! glimpses on the tiles – so they follow the language, light or dark and
//! the zoom, and never show anyone's real files.

use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::format;

use super::{chip, entry, mono};
use crate::search_chips::ChipKind;

/// A scene's height, title bar included.
pub const HEIGHT: f32 = 200.;

/// The scene for the feature `ix` (in the order of `features`).
pub fn scene(ix: usize, cx: &App) -> AnyElement {
    match ix {
        0 => space(cx),
        1 => search(cx),
        2 => exclusions(cx),
        3 => copy_paste(cx),
        4 => clipboard(cx),
        5 => preview(cx),
        6 => picture(cx),
        7 => photos(cx),
        8 => marks(cx),
        9 => rename(cx),
        10 => archives(cx),
        11 => console(cx),
        _ => treemap(cx),
    }
}

// --- the pieces ---------------------------------------------------------------

/// A window: a title bar with `title`, `body` below.
fn window(title: impl Into<SharedString>, body: impl IntoElement, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let control = |icon: IconName| Icon::new(icon).xsmall().text_color(theme.muted_foreground);
    v_flex()
        .w_full()
        .h(px(HEIGHT))
        .flex_shrink_0()
        .rounded_lg()
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .shadow_md()
        .overflow_hidden()
        .child(
            h_flex()
                .h(px(24.))
                .flex_shrink_0()
                .px_2()
                .gap_1p5()
                .bg(theme.secondary)
                .border_b_1()
                .border_color(theme.border)
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(Icon::new(IconName::FolderOpen).xsmall().text_color(theme.primary))
                .child(div().flex_1().min_w(px(0.)).overflow_hidden().whitespace_nowrap().child(title.into()))
                .child(h_flex().gap_3().child(control(IconName::Minus)).child(control(IconName::Square)).child(control(IconName::X))),
        )
        .child(div().flex_1().min_h(px(0.)).overflow_hidden().text_xs().text_color(theme.foreground).child(body))
        .into_any_element()
}

/// A table's head: the first column takes what is left, the others have
/// the widths given.
fn head(first: &str, rest: &[(&str, f32)], cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .px_2()
        .py_0p5()
        .gap_2()
        .bg(theme.table_head)
        .border_b_1()
        .border_color(theme.border)
        .text_color(theme.muted_foreground)
        .child(div().flex_1().min_w(px(0.)).whitespace_nowrap().overflow_hidden().child(first.to_string()))
        .children(rest.iter().map(|(title, width)| div().w(px(*width)).whitespace_nowrap().overflow_hidden().child(title.to_string())))
}

/// A row: `first` takes what is left, the cells after it their widths.
fn row(first: impl IntoElement, rest: Vec<(AnyElement, f32)>) -> Div {
    h_flex()
        .px_2()
        .py(px(3.))
        .gap_2()
        .whitespace_nowrap()
        .child(div().flex_1().min_w(px(0.)).overflow_hidden().child(first))
        .children(rest.into_iter().map(|(cell, width)| div().w(px(width)).overflow_hidden().child(cell)))
}

fn text(s: impl Into<SharedString>) -> AnyElement {
    div().child(s.into()).into_any_element()
}

fn muted(s: impl Into<SharedString>, cx: &App) -> AnyElement {
    div().text_color(cx.theme().muted_foreground).child(s.into()).into_any_element()
}

/// A bar `share` full, as the lists show a folder's share.
fn share(share: f32, cx: &App) -> AnyElement {
    let theme = cx.theme();
    div()
        .h(px(5.))
        .w_full()
        .rounded_sm()
        .bg(theme.border)
        .child(div().h_full().w(relative(share)).rounded_sm().bg(theme.primary))
        .into_any_element()
}

/// Choices side by side, `on` the chosen one.
fn segments(choices: &[&str], on: usize, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex().rounded_md().border_1().border_color(theme.border).overflow_hidden().children(choices.iter().enumerate().map(|(ix, choice)| {
        div()
            .px_1p5()
            .py(px(1.))
            .whitespace_nowrap()
            .when(ix > 0, |s| s.border_l_1().border_color(theme.border))
            .when(ix == on, |s| s.bg(theme.primary.opacity(0.15)).text_color(theme.primary).font_weight(FontWeight::SEMIBOLD))
            .child(choice.to_string())
    }))
}

/// A text field holding `value`.
fn field(value: impl Into<SharedString>, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .px_1p5()
        .py(px(2.))
        .rounded_md()
        .border_1()
        .border_color(theme.input)
        .bg(theme.background)
        .whitespace_nowrap()
        .overflow_hidden()
        .child(value.into())
}

/// The selected look of a row.
fn selected(row: Div, cx: &App) -> Div {
    row.bg(cx.theme().list_active)
}

/// A landscape, as a photo.
fn landscape(hue: f32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let (left, top, w, h) = (bounds.left(), bounds.top(), bounds.size.width, bounds.size.height);
            window.paint_quad(fill(bounds, hsla(hue, 0.45, 0.72, 1.)));
            let sun = Bounds::centered_at(point(left + w * 0.72, top + h * 0.3), size(h * 0.2, h * 0.2));
            window.paint_quad(fill(sun, hsla(0.13, 0.9, 0.62, 1.)).corner_radii(h * 0.1));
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
                window.paint_path(hills, hsla((hue + 0.8) % 1., 0.35, 0.4, 1.));
            }
        },
    )
    .size_full()
}

// --- the scenes ---------------------------------------------------------------

fn space(cx: &App) -> AnyElement {
    let theme = cx.theme();
    let drive = |name: &'static str, used: f32, total: u64| {
        let free = format::bytes((total as f32 * (1. - used)) as u64);
        v_flex()
            .gap_0p5()
            .child(entry(IconName::HardDrive, name, None))
            .child(share(used, cx))
            .child(muted(tr!("{free} free of {total}", free = free, total = format::bytes(total)), cx))
    };
    let tree = v_flex()
        .w(relative(0.36))
        .h_full()
        .p_2()
        .gap_2()
        .border_r_1()
        .border_color(theme.border)
        .child(entry(IconName::Monitor, tr!("This PC"), None).font_weight(FontWeight::SEMIBOLD))
        .child(drive("Windows (C:)", 0.72, 951_000_000_000))
        .child(drive("Daten (D:)", 0.41, 1_990_000_000_000));
    let folders = [
        (tr!("Documents"), 48_300_000_000u64, 0.52),
        (tr!("Pictures"), 21_700_000_000, 0.23),
        (tr!("Videos"), 12_900_000_000, 0.14),
        (tr!("Music"), 6_200_000_000, 0.07),
        (tr!("Downloads"), 3_400_000_000, 0.04),
    ];
    let list = v_flex()
        .flex_1()
        .h_full()
        .child(head(tr!("Name"), &[(tr!("Size"), 64.), ("", 72.)], cx))
        .children(folders.into_iter().enumerate().map(|(ix, (name, size, part))| {
            let line = row(entry(IconName::Folder, name, None), vec![(text(format::bytes(size)), 64.), (share(part, cx), 72.)]);
            if ix == 1 { selected(line, cx) } else { line }
        }));
    window(tr!("This PC"), h_flex().size_full().child(tree).child(list), cx)
}

fn search(cx: &App) -> AnyElement {
    let theme = cx.theme();
    let found = |icon: IconName, before: &'static str, after: &'static str, folder: &'static str, size: u64| {
        let name = h_flex()
            .gap_1p5()
            .child(Icon::new(icon).xsmall())
            .child(h_flex().child(before).child(div().font_weight(FontWeight::BOLD).text_color(theme.primary).child("report")).child(after));
        row(name, vec![(muted(folder, cx), 110.), (text(format::bytes(size)), 60.)])
    };
    let field = h_flex()
        .m_2()
        .px_1p5()
        .py_1()
        .gap_1()
        .rounded_md()
        .border_1()
        .border_color(theme.ring)
        .bg(theme.background)
        .child(Icon::new(IconName::Search).xsmall().text_color(theme.muted_foreground))
        .child(chip(ChipKind::Extension("pdf".into())))
        .child(chip(ChipKind::Folder("2026".into())))
        .child("report")
        .child(div().w(px(1.)).h(px(12.)).bg(theme.foreground))
        .child(div().flex_1())
        .child(Icon::new(IconName::ChevronDown).xsmall().text_color(theme.muted_foreground));
    let body = v_flex()
        .size_full()
        .child(field)
        .child(head(tr!("Name"), &[(tr!("Folder"), 110.), (tr!("Size"), 60.)], cx))
        .child(found(IconName::FileText, "", "_q1.pdf", "2026\\Finanzen", 840_000))
        .child(selected(found(IconName::FileText, "annual_", ".pdf", "2026\\Finanzen", 2_300_000), cx))
        .child(found(IconName::FileText, "", "_q2.pdf", "2026\\Finanzen", 910_000))
        .child(found(IconName::FileText, "travel_", "_july.pdf", "2026\\Reisen", 420_000));
    window(tr!("Search results"), body, cx)
}

fn exclusions(cx: &App) -> AnyElement {
    let theme = cx.theme();
    let off = div().opacity(0.4).child(chip(ChipKind::Group("video")));
    let slider = div()
        .relative()
        .flex_1()
        .h(px(14.))
        .child(div().absolute().top(px(5.)).left_0().right_0().h(px(4.)).rounded_sm().bg(theme.border))
        .child(div().absolute().top(px(5.)).left(relative(0.18)).w(relative(0.5)).h(px(4.)).rounded_sm().bg(theme.primary))
        .children([0.18, 0.68].map(|at| {
            div().absolute().top_0().left(relative(at)).ml(px(-7.)).size(px(14.)).rounded_full().border_2().border_color(theme.primary).bg(theme.background)
        }));
    let card = v_flex()
        .p_2()
        .gap_2()
        .child(div().font_weight(FontWeight::SEMIBOLD).child(tr!("Exclusions")))
        .child(
            h_flex()
                .gap_1()
                .flex_wrap()
                .child(chip(ChipKind::Folder("node_modules".into())))
                .child(chip(ChipKind::Extension("log".into())))
                .child(chip(ChipKind::Extension("tmp".into())))
                .child(off),
        )
        .child(
            h_flex()
                .gap_2()
                .child(div().w(px(76.)).text_color(theme.muted_foreground).child(tr!("File size")))
                .child(slider)
                .child(div().w(px(96.)).text_right().child(format!("{} – {}", format::bytes(1_000_000), format::bytes(2_000_000_000)))),
        );
    let status = h_flex()
        .px_2()
        .py_1()
        .gap_2()
        .border_t_1()
        .border_color(theme.border)
        .bg(theme.secondary)
        .text_color(theme.muted_foreground)
        .child(div().flex_1().child(format::bytes(184_000_000_000)))
        .child(
            h_flex()
                .gap_1()
                .px_1p5()
                .rounded_full()
                .bg(theme.primary.opacity(0.15))
                .text_color(theme.primary)
                .child(Icon::new(IconName::EyeOff).xsmall())
                .child(tr!("Exclusions active")),
        );
    window(tr!("Exclusions"), v_flex().size_full().child(card).child(div().flex_1()).child(status), cx)
}

fn copy_paste(cx: &App) -> AnyElement {
    let theme = cx.theme();
    let hidden = theme.muted_foreground.opacity(0.55);
    let fresh = theme.success.opacity(0.14);
    let pane = |path: &'static str, rows: Vec<Div>| {
        v_flex()
            .flex_1()
            .h_full()
            .child(h_flex().px_2().py_0p5().bg(theme.table_head).text_color(theme.muted_foreground).child(path))
            .children(rows)
    };
    let line = |icon: IconName, name: &'static str| row(entry(icon, name, None), vec![]);
    let left = pane(
        "C:\\Projekte\\app",
        vec![
            selected(line(IconName::Folder, "src"), cx),
            line(IconName::Folder, "node_modules").text_color(hidden).line_through(),
            selected(line(IconName::FileText, "README.md"), cx),
            selected(line(IconName::FileCode, "Cargo.toml"), cx),
        ],
    );
    let right = pane(
        "D:\\Backup\\app",
        vec![
            line(IconName::Folder, "src").bg(fresh),
            line(IconName::FileText, "README.md").bg(fresh),
            line(IconName::FileCode, "Cargo.toml").bg(fresh),
        ],
    );
    let arrow = v_flex()
        .w(px(44.))
        .h_full()
        .items_center()
        .justify_center()
        .border_l_1()
        .border_r_1()
        .border_color(theme.border)
        .child(div().p_1p5().rounded_full().bg(theme.primary.opacity(0.15)).child(Icon::new(IconName::ArrowRight).small().text_color(theme.primary)));
    let undo = tr!("Undo: {action} (Ctrl+Z)", action = trn!(3, "Copy {n} item", "Copy {n} items"));
    let body = v_flex()
        .size_full()
        .child(h_flex().flex_1().child(left).child(arrow).child(right))
        .child(h_flex().px_2().py_1().border_t_1().border_color(theme.border).bg(theme.secondary).text_color(theme.muted_foreground).child(undo));
    window(tr!("Files"), body, cx)
}

fn clipboard(cx: &App) -> AnyElement {
    let theme = cx.theme();
    let summary = h_flex()
        .m_2()
        .px_1p5()
        .py_0p5()
        .gap_1()
        .rounded_md()
        .bg(theme.primary.opacity(0.12))
        .child(Icon::new(IconName::Code).xsmall())
        .child(format!("HTML · {}", format::bytes(4_200)))
        .child(Icon::new(IconName::ChevronDown).xsmall());
    let forms = v_flex()
        .w(relative(0.56))
        .h_full()
        .border_r_1()
        .border_color(theme.border)
        .child(head(tr!("Format"), &[(tr!("MIME type"), 70.), (tr!("Size"), 48.)], cx))
        .child(selected(row(text("HTML Format"), vec![(muted("text/html", cx), 70.), (text(format::bytes(4_200)), 48.)]), cx))
        .child(row(text("CF_UNICODETEXT"), vec![(muted("text/plain", cx), 70.), (text(format::bytes(900)), 48.)]))
        .child(row(text("PNG"), vec![(muted("image/png", cx), 70.), (text(format::bytes(120_000)), 48.)]))
        .child(row(text("CF_DIB"), vec![(muted("image/bmp", cx), 70.), (text(format::bytes(480_000)), 48.)]));
    let shown = v_flex()
        .flex_1()
        .h_full()
        .p_2()
        .gap_2()
        .child(segments(&[tr!("View"), tr!("Source")], 0, cx))
        .child(div().text_sm().font_weight(FontWeight::BOLD).child("Quarterly report"))
        .child(h_flex().gap_1().child("Revenue").child(div().font_weight(FontWeight::BOLD).text_color(theme.success).child("+12 %")));
    let card = h_flex().flex_1().mx_2().mb_2().rounded_md().border_1().border_color(theme.border).overflow_hidden().child(forms).child(shown);
    window(tr!("Clipboard"), v_flex().size_full().child(summary).child(card), cx)
}

fn preview(cx: &App) -> AnyElement {
    let theme = cx.theme();
    let (keyword, call, string, comment) =
        (hsla(0.92, 0.55, 0.55, 1.), hsla(0.58, 0.6, 0.55, 1.), hsla(0.4, 0.5, 0.42, 1.), theme.muted_foreground);
    let span = |s: &'static str, color: Hsla| div().text_color(color).child(s);
    let lines: Vec<Div> = vec![
        h_flex().child(span("// Reads every drive", comment)),
        h_flex().child(span("fn ", keyword)).child("main() {"),
        h_flex().child("    ").child(span("let ", keyword)).child("tree = ").child(span("scan", call)).child("(").child(span("\"C:\\\\\"", string)).child(");"),
        h_flex().child("    ").child(span("for ", keyword)).child("dir ").child(span("in ", keyword)).child("tree.").child(span("largest", call)).child("(5) {"),
        h_flex().child("        ").child(span("println!", call)).child("(").child(span("\"{dir}\"", string)).child(");"),
        h_flex().child("    }"),
        h_flex().child("}"),
    ];
    let code = v_flex().flex_1().h_full().py_1().font_family(mono(cx)).children(lines.into_iter().enumerate().map(|(ix, line)| {
        h_flex()
            .whitespace_nowrap()
            .child(div().w(px(26.)).pr_2().text_right().text_color(theme.muted_foreground).child((ix + 1).to_string()))
            .child(line)
    }));
    let list = v_flex()
        .w(relative(0.34))
        .h_full()
        .border_r_1()
        .border_color(theme.border)
        .child(head(tr!("Name"), &[], cx))
        .child(selected(row(entry(IconName::FileCode, "main.rs", None), vec![]), cx))
        .child(row(entry(IconName::FileText, "README.md", None), vec![]))
        .child(row(entry(IconName::FileCode, "Cargo.toml", None), vec![]))
        .child(row(entry(IconName::Image, "logo.png", None), vec![]))
        .child(row(entry(IconName::FileArchive, "release.zip", None), vec![]));
    window(tr!("Preview"), h_flex().size_full().child(list).child(code), cx)
}

fn picture(cx: &App) -> AnyElement {
    let overlay = |label: &'static str, value: &'static str| {
        h_flex().gap_2().child(div().w(px(84.)).text_color(hsla(0., 0., 1., 0.6)).child(label)).child(value)
    };
    let photo = div().relative().w(px(240.)).h(px(160.)).child(landscape(0.57)).child(
        div().absolute().right(px(8.)).bottom(px(8.)).px_1().rounded_sm().bg(hsla(0., 0., 0., 0.6)).child("100 %"),
    );
    let info = v_flex()
        .absolute()
        .top(px(10.))
        .left(px(10.))
        .p_2()
        .gap_0p5()
        .rounded_md()
        .bg(hsla(0., 0., 0., 0.65))
        .child(overlay(tr!("Camera"), "X-T5 · 23 mm"))
        .child(overlay(tr!("Date taken"), "2026-07-14 18:32"))
        .child(overlay(tr!("Dimensions"), "6000 × 4000"));
    let body = div()
        .relative()
        .size_full()
        .bg(black())
        .text_color(white())
        .child(h_flex().size_full().items_center().justify_center().child(photo))
        .child(info)
        .child(div().absolute().bottom(px(6.)).right(px(10.)).text_color(hsla(0., 0., 1., 0.6)).child("12 / 48"));
    let _ = cx;
    window("IMG_0412.jpg", body, cx)
}

fn photos(cx: &App) -> AnyElement {
    let tile = |hue: f32, name: &'static str| {
        v_flex()
            .flex_1()
            .min_w(px(0.))
            .gap_0p5()
            .child(div().h(px(52.)).rounded_sm().overflow_hidden().child(landscape(hue)))
            .child(div().whitespace_nowrap().overflow_hidden().child(name))
    };
    let tiles = h_flex()
        .p_2()
        .gap_2()
        .child(tile(0.45, "IMG_0415.jpg"))
        .child(tile(0.57, "PXL_0714.jpg"))
        .child(tile(0.08, "IMG_0412.jpg"))
        .child(tile(0.75, "DSC_2210.NEF"))
        .child(tile(0.95, "IMG_0409.HEIC"));
    // Sorted by when they were taken, the newest first – from three cameras.
    let taken = format!("{} ↓", tr!("Date taken"));
    let columns = [(taken.as_str(), 110.), (tr!("Camera"), 70.), (tr!("Dimensions"), 80.)];
    let photo = |name: &'static str, taken: &'static str, camera: &'static str, dimensions: &'static str| {
        row(text(name), vec![(text(taken), 110.), (text(camera), 70.), (text(dimensions), 80.)])
    };
    let table = v_flex()
        .child(head(tr!("Name"), &columns, cx))
        .child(photo("IMG_0415.jpg", "2026-07-15 07:05", "X-T5", "6000 × 4000"))
        .child(selected(photo("PXL_0714.jpg", "2026-07-14 19:10", "Pixel 9", "4080 × 3072"), cx))
        .child(photo("IMG_0412.jpg", "2026-07-14 18:32", "X-T5", "6000 × 4000"));
    window(tr!("Pictures"), v_flex().size_full().child(tiles).child(table), cx)
}

/// Files of every kind on list 1 – found with the chip `&1` in the
/// search; list 9 is hidden by the exclusions.
fn marks(cx: &App) -> AnyElement {
    let theme = cx.theme();
    let name = |icon: IconName, name: &'static str, lists: &[&str]| super::marked_file(icon, name, lists, cx);
    let file = |icon: IconName, file: &'static str, lists: &[&str], folder: &'static str, size: u64| {
        row(name(icon, file, lists), vec![(muted(folder, cx), 104.), (text(format::bytes(size)), 60.)])
    };
    let field = h_flex()
        .m_2()
        .px_1p5()
        .py_1()
        .gap_1()
        .rounded_md()
        .border_1()
        .border_color(theme.ring)
        .bg(theme.background)
        .child(Icon::new(IconName::Search).xsmall().text_color(theme.muted_foreground))
        .child(chip(ChipKind::List("1".into())))
        .child(div().w(px(1.)).h(px(12.)).bg(theme.foreground))
        .child(div().flex_1())
        .child(Icon::new(IconName::ChevronDown).xsmall().text_color(theme.muted_foreground));
    let hidden = h_flex()
        .px_2()
        .py_1()
        .gap_1p5()
        .border_t_1()
        .border_color(theme.border)
        .bg(theme.secondary)
        .text_color(theme.muted_foreground)
        .child(Icon::new(IconName::EyeOff).xsmall())
        .child(tr!("Exclusions"))
        .child(chip(ChipKind::List("9".into())));
    let body = v_flex()
        .size_full()
        .child(field)
        .child(head(tr!("Name"), &[(tr!("Folder"), 104.), (tr!("Size"), 60.)], cx))
        .child(file(IconName::FileText, "Angebot_Weber.docx", &["1"], "Kunden\\Weber", 48_000))
        .child(selected(file(IconName::Music, "Demo_Mix.mp3", &["1", "2"], "Musik\\2026", 7_400_000), cx))
        .child(file(IconName::FileText, "Rechnung_0714.pdf", &["1"], "Finanzen", 210_000))
        .child(file(IconName::FileCode, "main.rs", &["1", "^"], "Projekte\\app\\src", 12_400))
        .child(div().flex_1())
        .child(hidden);
    window(tr!("Search results"), body, cx)
}

fn rename(cx: &App) -> AnyElement {
    let theme = cx.theme();
    let status = |label: &'static str, color: Hsla| div().text_color(color).child(label).into_any_element();
    let line = |old: &'static str, new: &'static str, done: AnyElement| row(text(old), vec![(text(new), 170.), (done, 92.)]);
    let rule = h_flex()
        .gap_1p5()
        .child(field("[Artist] - [Title].mp3", cx).flex_1())
        .child(Icon::new(IconName::ArrowRight).xsmall().text_color(theme.muted_foreground))
        .child(field("[Title] ([Artist]).mp3", cx).flex_1());
    let footer = h_flex()
        .px_2()
        .py_1()
        .gap_2()
        .border_t_1()
        .border_color(theme.border)
        .child(div().flex_1().text_color(theme.muted_foreground).child(tr!("{renamed} of {total} will be renamed", renamed = 2, total = 3)))
        .child(div().px_2().py_0p5().rounded_md().bg(theme.primary).text_color(theme.primary_foreground).child(tr!("Rename now")));
    let body = v_flex()
        .size_full()
        .child(v_flex().p_2().gap_1p5().child(segments(&[tr!("Replace text"), tr!("Template"), tr!("Regular expression")], 1, cx)).child(rule))
        .child(head(tr!("Current name"), &[(tr!("New name"), 170.), (tr!("Status"), 92.)], cx))
        .child(line("Aurora Lane - Midnight.mp3", "Midnight (Aurora Lane).mp3", status(tr!("will be renamed"), theme.success)))
        .child(line("Aurora Lane - Harbor.mp3", "Harbor (Aurora Lane).mp3", status(tr!("will be renamed"), theme.success)))
        .child(line("Pale Rivers - Dusk.mp3", "Dusk (Pale Rivers).mp3", status(tr!("exists already"), theme.danger)))
        .child(div().flex_1())
        .child(footer);
    window(tr!("Rename many"), body, cx)
}

fn archives(cx: &App) -> AnyElement {
    let theme = cx.theme();
    let line = |label: &'static str, value: AnyElement| {
        h_flex().gap_2().child(div().w(px(104.)).text_color(theme.muted_foreground).whitespace_nowrap().overflow_hidden().child(label)).child(value)
    };
    let progress = h_flex()
        .gap_2()
        .child(
            div()
                .flex_1()
                .h(px(6.))
                .rounded_sm()
                .bg(theme.border)
                .child(div().h_full().w(relative(0.62)).rounded_sm().bg(theme.primary)),
        )
        .child("62 %");
    let body = v_flex()
        .size_full()
        .p_2()
        .gap_1p5()
        .child(line(tr!("Destination file"), field("D:\\Backup\\projekte.7z", cx).flex_1().into_any_element()))
        .child(line(tr!("Format"), segments(&["ZIP", "7z", "tar.gz", "tar.zst"], 1, cx).into_any_element()))
        .child(line(tr!("Compression"), segments(&[tr!("Fast"), tr!("Normal"), tr!("Maximum")], 1, cx).into_any_element()))
        .child(line(tr!("Encryption"), segments(&[tr!("None"), tr!("Password"), tr!("GnuPG keys")], 1, cx).into_any_element()))
        .child(line(tr!("Password"), field("••••••••••••", cx).w(px(140.)).into_any_element()))
        .child(div().flex_1())
        .child(progress);
    window(tr!("Compress to archive"), body, cx)
}

fn console(cx: &App) -> AnyElement {
    let theme = cx.theme();
    let green = hsla(0.4, 0.5, 0.42, 1.);
    let tab = |name: &'static str, on: bool| {
        h_flex()
            .gap_1()
            .px_2()
            .py_0p5()
            .when(on, |t| t.bg(theme.background).border_t_2().border_color(theme.primary))
            .when(!on, |t| t.text_color(theme.muted_foreground))
            .child(Icon::new(IconName::SquareTerminal).xsmall())
            .child(name)
    };
    let tree = v_flex()
        .w(relative(0.32))
        .h_full()
        .p_2()
        .gap_1()
        .border_r_1()
        .border_color(theme.border)
        .child(entry(IconName::Folder, "Projekte", None))
        .child(entry(IconName::Folder, "app", None).pl_3())
        .child(div().h(px(1.)).my_1().bg(theme.border))
        .child(entry(IconName::Server, "nas.local", Some("SFTP".into())))
        .child(entry(IconName::Smartphone, "Pixel", Some("LocalSend".into())));
    let shell = v_flex()
        .flex_1()
        .h_full()
        .child(h_flex().bg(theme.secondary).child(tab("PowerShell", true)).child(tab("Git Bash", false)).child(div().px_2().child(Icon::new(IconName::Plus).xsmall())))
        .child(
            v_flex()
                .flex_1()
                .p_2()
                .gap_0p5()
                .font_family(mono(cx))
                .whitespace_nowrap()
                .child("PS C:\\Projekte\\app> git status")
                .child("On branch main")
                .child(div().text_color(green).child("nothing to commit, working tree clean"))
                .child(
                    h_flex()
                        .child("PS C:\\Projekte\\app> cargo bu")
                        .child(div().text_color(theme.muted_foreground).child("ild --release"))
                        .child(div().w(px(6.)).h(px(12.)).bg(theme.foreground)),
                ),
        );
    window(tr!("Console"), h_flex().size_full().child(tree).child(shell), cx)
}

fn treemap(cx: &App) -> AnyElement {
    let theme = cx.theme();
    let lightness = if theme.is_dark() { 0.55 } else { 0.68 };
    let block = |hue: f32| div().rounded_sm().bg(hsla(hue, 0.5, lightness, 1.));
    let folder = |title: &'static str, inner: Div| {
        v_flex()
            .p_0p5()
            .gap_0p5()
            .rounded_sm()
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .child(div().px_0p5().whitespace_nowrap().overflow_hidden().text_color(theme.muted_foreground).child(title))
            .child(inner.flex_1())
    };
    let fotos = folder(
        "Fotos",
        h_flex()
            .gap_0p5()
            .child(block(0.08).flex_1().h_full())
            .child(v_flex().w(relative(0.4)).h_full().gap_0p5().child(block(0.08).flex_1().w_full()).child(block(0.1).h(relative(0.35)).w_full())),
    );
    let videos = folder("Videos", v_flex().gap_0p5().child(block(0.75).flex_1().w_full().border_2().border_color(theme.foreground)).child(block(0.77).h(relative(0.3)).w_full()));
    let code = folder(
        "Projekte",
        h_flex().gap_0p5().child(block(0.58).flex_1().h_full()).child(block(0.6).w(relative(0.3)).h_full()).child(block(0.95).w(relative(0.18)).h_full()),
    );
    let music = folder("Musik", h_flex().gap_0p5().child(block(0.33).flex_1().h_full()).child(block(0.35).w(relative(0.4)).h_full()));
    let body = h_flex()
        .size_full()
        .p_1()
        .gap_1()
        .child(fotos.w(relative(0.42)).h_full())
        .child(
            v_flex()
                .flex_1()
                .h_full()
                .gap_1()
                .child(videos.h(relative(0.5)).w_full())
                .child(h_flex().flex_1().w_full().gap_1().child(code.flex_1().h_full()).child(music.w(relative(0.38)).h_full())),
        );
    window(tr!("Treemap"), body, cx)
}
