//! "What Platzwart can do": thirteen tiles, one feature each – its title on
//! top, a torn-off glimpse of it and two short lines. The glimpses are
//! drawn here, with made-up entries, so they follow the language, light or
//! dark and the zoom. A click on a tile moves all tiles into one column
//! (they can be chosen from there too) and shows beside it how that feature
//! is used: a line about it, a "screenshot" (see `scenes`) and the steps,
//! keys and buttons set off; the X or `Esc` goes back to the tiles. Shown at
//! the first start and from the settings; where the window is too small, it
//! scrolls.

mod scenes;

use std::ops::Range;
use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::base::actions::Cancel;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::{browse, format};

use crate::chip_help::Look;
use crate::search_chips::ChipKind;

/// A tile's width, and the room between tiles.
const TILE: f32 = 224.;
const GAP: f32 = 12.;
/// The glimpse's height.
const GLIMPSE: f32 = 88.;
/// About how tall a tile is (for the height of the column and the instructions).
const TILE_HEIGHT: f32 = 228.;
/// At most this many tiles side by side.
const MAX_COLUMNS: usize = 4;

/// What the settings file says once the first start is past.
const SHOWN: &str = "gezeigt";

struct Feature {
    icon: IconName,
    title: &'static str,
    lines: [&'static str; 2],
    glimpse: fn(&App) -> AnyElement,
    /// What it is good for, in a line – then how it is used, step by step.
    /// In the steps `Ctrl+C` is a key (or something typed) and “…” a
    /// button or menu entry (in each language's own quotes); see [`rich`].
    tagline: &'static str,
    steps: Vec<&'static str>,
}

/// How many tiles there are.
const FEATURES: usize = 13;

fn features() -> [Feature; FEATURES] {
    [
        Feature {
            icon: IconName::ChartPie,
            title: tr!("Space at a glance"),
            lines: [tr!("All drives are read at the start"), tr!("Every folder shows its size")],
            glimpse: space,
            tagline: tr!("See at once where your disk space went – down to the last folder."),
            steps: vec![
                tr!("Right after the start Platzwart reads all drives; tree, list and treemap fill up while you work."),
                tr!("Every folder shows its size and how much of the folder above it takes up."),
                tr!("“This PC” shows how full each drive is."),
                tr!("The “Details” panel sums up the selection: size, file types and the largest files."),
                tr!("`F5` reads the folder shown again."),
            ],
        },
        Feature {
            icon: IconName::Search,
            title: tr!("Search with chips"),
            lines: [tr!("Names at once, contents alongside"), tr!("*.pdf, folder/ and @code narrow it down")],
            glimpse: search,
            tagline: tr!("Type and find – names at once, file contents in the background."),
            steps: vec![
                tr!("Just type into the search field: `*` stands for any text, `?` for one character."),
                tr!("`*.pdf`, `Projects/` or `@code` turn into chips that narrow the search to a type, a folder or a group."),
                tr!("The button in the field lists file types, your own search groups and file lists."),
                tr!("The arrow at its end opens more: several terms, options, exclusions and file size."),
                tr!("“Flat” lists all matches below the folder in one list."),
                tr!("`Esc` turns search and filters off – `Esc` again brings them back."),
            ],
        },
        Feature {
            icon: IconName::EyeOff,
            title: tr!("Exclusions"),
            lines: [tr!("Hide files and folders everywhere"), tr!("By name, type or size")],
            glimpse: exclusions,
            tagline: tr!("Hide what you never want to see – everywhere, with or without a search."),
            steps: vec![
                tr!("The arrow at the end of the search field opens the exclusions."),
                tr!("`node_modules/`, `*.log` or `@video` each become a chip; a click switches it off and on again."),
                tr!("The size slider leaves out files that are too small or too large."),
                tr!("“Exclusions active” in the status bar turns them all off with one click."),
                tr!("Sizes, copying and deleting count only what is shown."),
            ],
        },
        Feature {
            icon: IconName::Copy,
            title: tr!("Copy and paste"),
            lines: [tr!("Works both ways with Explorer"), tr!("Takes only what is shown – exclusions count")],
            glimpse: copy_paste,
            tagline: tr!("Copy as in Explorer – but only what you see."),
            steps: vec![
                tr!("`Ctrl+C`, `Ctrl+X` and `Ctrl+V` work in the list and in the tree – and with Explorer, both ways."),
                tr!("Dragging moves on the same drive and copies to another one; hold `Ctrl` to copy, `Shift` to move."),
                tr!("What exclusions hide stays behind; the folders keep their structure."),
                tr!("`Del` moves to the Recycle Bin, `Shift+Del` deletes for good."),
                tr!("`Ctrl+Z` undoes copying, moving, deleting and renaming."),
            ],
        },
        Feature {
            icon: IconName::ClipboardList,
            title: tr!("Clipboard"),
            lines: [tr!("Shows what is on it right now"), tr!("Every format, as a view or as source")],
            glimpse: clipboard,
            tagline: tr!("Always know what is on the clipboard."),
            steps: vec![
                tr!("The clipboard field in the command bar shows it: files with their number and size, anything else with its type and size."),
                tr!("A click unfolds a card with every format the clipboard holds."),
                tr!("Each format can be seen as a view – text, web page, picture, file list – or as source and hex dump."),
            ],
        },
        Feature {
            icon: IconName::Eye,
            title: tr!("Preview"),
            lines: [tr!("Code, Markdown, JSON, PDF, Office"), tr!("Archives show what they hold")],
            glimpse: preview,
            tagline: tr!("Look inside files without opening them."),
            steps: vec![
                tr!("“Preview” in the command bar shows the selected file beside the list."),
                tr!("Source code in about two hundred languages, with colors and line numbers."),
                tr!("Markdown, web pages and SVG rendered or as source; JSON and XML neatly formatted."),
                tr!("PDF, Office and Outlook files the way Explorer shows them; archives as a table of what they hold."),
            ],
        },
        Feature {
            icon: IconName::Image,
            title: tr!("Pictures with zoom"),
            lines: [tr!("Fast – the next ones load ahead"), tr!("Space for full screen, hold the mouse for 100 %")],
            glimpse: picture,
            tagline: tr!("Flip through pictures as fast as you can look."),
            steps: vec![
                tr!("`Space` or a double-click shows the picture full screen on black."),
                tr!("The arrow keys or `Space` go to the next picture – it is loaded already."),
                tr!("Hold the left mouse button for 100 % and move the mouse to look around."),
                tr!("`I` shows the photo data, `F` or `Esc` leaves full screen."),
            ],
        },
        Feature {
            icon: IconName::Camera,
            title: tr!("Photo data"),
            lines: [tr!("Date taken, camera, dimensions"), tr!("Sorted by when they were taken")],
            glimpse: photos,
            tagline: tr!("Sort photos by when they were taken – with camera and dimensions beside them."),
            steps: vec![
                tr!("Date taken, camera and dimensions come as columns – from JPEG, HEIF, raw, PNG and WebP."),
                tr!("The button at the right end of the list's header switches them on."),
                tr!("As soon as a folder holds photos, “Sort” in the command bar offers “Date taken” – the newest first."),
                tr!("The photo data is read in the background; the order follows as it comes in."),
                tr!("In full screen `I` shows it beside the picture."),
            ],
        },
        Feature {
            icon: IconName::Tags,
            title: tr!("Marks and file lists"),
            lines: [tr!("[1] … [9] put any file on a list"), tr!("&1 finds or hides a list's files")],
            glimpse: marks,
            tagline: tr!("Put any files on lists with a single key – then search for them or hide them."),
            steps: vec![
                tr!("`1` … `9` and `^` put the selected files on a list; the same key takes them off again."),
                tr!("Any files: documents, music, code, pictures – in the folder, in search results and in the preview."),
                tr!("Files on a list carry a colored badge."),
                tr!("In the search field `&1` becomes a chip: the search shows only the files on list 1 – in the folder and all folders below it."),
                tr!("With other chips or a search text it narrows down further: `&1 *.pdf` finds the PDFs on list 1."),
                tr!("In the exclusions `&1` hides the files on list 1 instead – everywhere, until the chip is switched off."),
                tr!("Saved in a search group of your own, a list comes back with one click."),
                tr!("Each list is a file of its own in the folder, `1.filelist`; any `name.filelist` – even one written by hand – works with `&name`."),
            ],
        },
        Feature {
            icon: IconName::TextCursorInput,
            title: tr!("Rename many"),
            lines: [tr!("Match by pattern: text, template or regex"), tr!("Preview every name, then apply all at once")],
            glimpse: rename,
            tagline: tr!("Rename hundreds of files by a pattern – and see every new name first."),
            steps: vec![
                tr!("Select the files – or search for them – and click “Rename” in the command bar."),
                tr!("Replace a text, use a template like `[Artist] - [Title].mp3` or a regular expression."),
                tr!("`[#]` numbers the files, `[###]` with leading zeros."),
                tr!("The table shows every new name and every conflict before anything changes."),
                tr!("“Rename now” renames them all at once – `Ctrl+Z` undoes it."),
            ],
        },
        Feature {
            icon: IconName::FileArchive,
            title: tr!("Archives and GnuPG"),
            lines: [tr!("Pack ZIP, 7z and tar, unpack safely"), tr!("Encrypt and decrypt")],
            glimpse: archives,
            tagline: tr!("Pack, unpack and encrypt – without another program."),
            steps: vec![
                tr!("“Compress to archive…” in the context menu: ZIP, 7z, tar.gz or tar.zst; exclusions count."),
                tr!("“Extract here” or “Extract to …” – also docx, epub, jar and apk; nothing lands outside the target folder."),
                tr!("The archive dialog encrypts with a password or with GnuPG keys."),
                tr!("“Decrypt …” opens encrypted files; “Manage keys …” needs GnuPG (Gpg4win)."),
            ],
        },
        Feature {
            icon: IconName::SquareTerminal,
            title: tr!("Console and network"),
            lines: [tr!("PowerShell, Git Bash … in a panel"), tr!("SSH hosts and LocalSend")],
            glimpse: console,
            tagline: tr!("A shell right where you are – and other computers in the folder tree."),
            steps: vec![
                tr!("“Console” in the command bar opens PowerShell, Command Prompt or Git Bash in the folder shown."),
                tr!("Several tabs; each can become a panel of its own, and `Tab` completes."),
                tr!("“Open in console” in the context menu of a folder."),
                tr!("“Add a host (SFTP, SCP) …” in the folder tree opens it in a panel; files dropped there are uploaded."),
                tr!("“Find devices nearby (LocalSend) …” exchanges files with phones and computers."),
            ],
        },
        Feature {
            icon: IconName::LayoutGrid,
            title: tr!("Treemap"),
            lines: [tr!("Area is size, color is type"), tr!("Double-click zooms in")],
            glimpse: treemap,
            tagline: tr!("Your folders as a map: the larger the area, the larger the file."),
            steps: vec![
                tr!("“Treemap” in the command bar opens it beside the list."),
                tr!("Folders are frames with a title, files are tiles colored by type."),
                tr!("A click selects the file in the list, a double-click zooms into a folder, a right-click zooms out."),
                tr!("While searching it shows only the matches."),
            ],
        },
    ]
}

/// The dialog. `Esc`, the button or a click beside it closes it.
pub fn open(window: &mut Window, cx: &mut App) {
    let overview = cx.new(Overview::new);
    window.open_dialog(cx, move |dialog, window, _| {
        let columns = columns(window.viewport_size().width);
        dialog
            .title(tr!("What Platzwart can do"))
            .w(px(columns as f32 * TILE + (columns - 1) as f32 * GAP + 48.))
            .child(overview.clone())
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .child(Button::new("overview-close").primary().label(tr!("Let’s go")).on_click(|_, window, cx| window.close_dialog(cx))),
            )
    });
}

/// At the start: the overview, if it is due – at the first start only.
pub fn open_if_due(window: &mut Window, cx: &mut App) {
    if !due(read().as_deref()) {
        return;
    }
    write(SHOWN);
    open(window, cx);
}

/// Due: nothing saved yet – the first start. (What once stood for "at
/// every start" no longer counts.)
fn due(saved: Option<&str>) -> bool {
    saved.is_none()
}

/// The dialog's content: the tiles side by side – or, once one is chosen,
/// all of them in a column, and beside it how the chosen feature is used.
struct Overview {
    chosen: Option<usize>,
    column: ScrollHandle,
    instructions: ScrollHandle,
    /// A tile to scroll to the top of the column, and how many frames that
    /// has been tried: the tiles' heights settle only after a frame or two.
    to_top: Option<(usize, u8)>,
    /// Taken when a tile is chosen, so that `Esc` reaches the overview
    /// (back to the tiles) before the dialog (closing).
    focus: FocusHandle,
}

impl Overview {
    fn new(cx: &mut Context<Self>) -> Self {
        Self { chosen: None, column: ScrollHandle::new(), instructions: ScrollHandle::new(), to_top: None, focus: cx.focus_handle() }
    }

    /// Shows the instructions for the tile `ix`, or (`None`) all tiles again.
    fn choose(&mut self, ix: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if ix.is_some() {
            self.focus.focus(window, cx);
        }
        if self.chosen == ix {
            return;
        }
        // From the tiles into the column: the chosen one at the top. Within
        // the column it is in view already.
        if let (None, Some(ix)) = (self.chosen, ix) {
            self.to_top = Some((ix, 0));
        }
        self.chosen = ix;
        self.instructions.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    /// `Esc`: from the instructions back to the tiles; on the tiles it
    /// closes the dialog.
    fn on_cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.chosen.is_some() {
            self.choose(None, window, cx);
        } else {
            cx.propagate();
        }
    }

    /// Scrolls the tile waiting for it to the top of the column – again in
    /// the next frame, until it is there (near the end of the column it
    /// cannot get there; then it is given up).
    fn bring_to_top(&mut self, window: &mut Window) {
        let Some((ix, frames)) = self.to_top else { return };
        let column = &self.column;
        // Where the tile was laid out last frame (not scrolled), and the
        // offset that puts it on top – as far as the column scrolls.
        if let Some(tile) = column.bounds_for_item(ix) {
            let target = (column.bounds().top() - tile.top()).max(-column.max_offset().y);
            if (column.offset().y - target).abs() < px(1.) {
                self.to_top = None;
                return;
            }
            column.set_offset(point(px(0.), target));
        }
        self.to_top = (frames < 8).then_some((ix, frames + 1));
        window.request_animation_frame();
    }

    /// The instructions for `feature`: its icon, title and line, the X that
    /// goes back to the tiles; below the "screenshot" and the numbered steps.
    fn instructions(&self, ix: usize, feature: &Feature, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let steps: Vec<_> = feature
            .steps
            .iter()
            .enumerate()
            .map(|(n, step)| {
                h_flex()
                    .items_start()
                    .gap_2p5()
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(px(20.))
                            .rounded_full()
                            .bg(theme.primary.opacity(0.15))
                            .text_color(theme.primary)
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child((n + 1).to_string()),
                    )
                    .child(div().flex_1().min_w(px(0.)).pt(px(1.)).line_height(rems(1.35)).child(rich(step, cx)))
            })
            .collect();
        let badge = div()
            .flex_shrink_0()
            .size(px(36.))
            .rounded_lg()
            .bg(theme.primary.opacity(0.12))
            .flex()
            .items_center()
            .justify_center()
            .child(Icon::new(feature.icon).text_color(theme.primary));
        v_flex()
            .id("overview-instructions")
            .debug_selector(move || format!("overview-detail-{ix}"))
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .overflow_hidden()
            .child(
                h_flex()
                    .items_start()
                    .gap_3()
                    .pl_4()
                    .pr_2()
                    .py_3()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(badge)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(0.))
                            .gap_0p5()
                            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(feature.title))
                            .child(div().text_sm().text_color(theme.muted_foreground).child(feature.tagline)),
                    )
                    .child(
                        div().debug_selector(|| "overview-back".into()).child(
                            Button::new("overview-back")
                                .ghost()
                                .small()
                                .icon(Icon::new(IconName::X))
                                .tooltip(tr!("Back to all tiles (Esc)"))
                                .on_click(cx.listener(|this, _, window, cx| this.choose(None, window, cx))),
                        ),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .child(
                        v_flex()
                            .id("overview-steps")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.instructions)
                            .px_4()
                            .py_3()
                            .gap_3()
                            .text_sm()
                            .child(div().debug_selector(move || format!("overview-scene-{ix}")).child(scenes::scene(ix, cx)))
                            .child(div().pt_1().font_weight(FontWeight::SEMIBOLD).child(tr!("How it works")))
                            .child(v_flex().gap_2().children(steps)),
                    )
                    .vertical_scrollbar(&self.instructions),
            )
    }
}

impl Render for Overview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.bring_to_top(window);
        let viewport = window.viewport_size();
        let columns = columns(viewport.width);
        let features = features();
        let chosen = self.chosen.filter(|&ix| ix < features.len());
        let tiles: Vec<_> = features
            .iter()
            .enumerate()
            .map(|(ix, feature)| {
                tile(ix, feature, chosen == Some(ix), cx)
                    .flex_shrink_0()
                    .on_click(cx.listener(move |this, _, window, cx| this.choose(Some(ix), window, cx)))
            })
            .collect();
        let root = div().track_focus(&self.focus).on_action(cx.listener(Self::on_cancel));
        let Some(chosen) = chosen else {
            return root.child(div().grid().grid_cols(columns as u16).gap(px(GAP)).children(tiles));
        };
        // As tall as the tiles side by side were, as far as the window allows.
        let rows = features.len().div_ceil(columns) as f32;
        let height = (rows * TILE_HEIGHT + (rows - 1.) * GAP).min(viewport.height.as_f32() - 220.).max(240.);
        let content = h_flex()
            .items_start()
            .gap(px(GAP))
            .h(px(height))
            // In a window with room for one tile only, the instructions alone.
            .when(columns > 1, |row| {
                row.child(
                    div()
                        .debug_selector(|| "overview-column".into())
                        .relative()
                        .w(px(TILE))
                        .h_full()
                        .flex_shrink_0()
                        .child(
                            v_flex()
                                .id("overview-column")
                                .size_full()
                                .overflow_y_scroll()
                                .track_scroll(&self.column)
                                .gap(px(GAP))
                                .children(tiles),
                        )
                        .vertical_scrollbar(&self.column),
                )
            })
            .child(self.instructions(chosen, &features[chosen], cx));
        root.child(content)
    }
}

/// A step as text: `Ctrl+C` set off like a key (the backticks dropped),
/// “Rename now” – in any language's quotes: „…“, “…”, « … », „…” – in the
/// accent color, as the button or menu entry it names.
fn rich(step: &str, cx: &App) -> StyledText {
    let theme = cx.theme();
    let key = HighlightStyle {
        background_color: Some(theme.secondary),
        color: Some(theme.foreground),
        font_weight: Some(FontWeight::SEMIBOLD),
        ..Default::default()
    };
    let label = HighlightStyle { color: Some(theme.primary), font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() };
    let (text, marks) = marked(step);
    StyledText::new(text).with_highlights(marks.into_iter().map(|(range, is_key)| (range, if is_key { key } else { label })))
}

/// `step` without its marks, and where they were: `true` a key, `false` a
/// label. A key keeps a thin space on either side, inside its background.
pub(crate) fn marked(step: &str) -> (String, Vec<(Range<usize>, bool)>) {
    const THIN: char = '\u{2009}';
    let (mut text, mut marks) = (String::new(), Vec::new());
    let mut open: Option<(usize, bool)> = None;
    for c in step.chars() {
        match (open, c) {
            (None, '`') => {
                open = Some((text.len(), true));
                text.push(THIN);
            }
            (Some((start, true)), '`') => {
                text.push(THIN);
                marks.push((start..text.len(), true));
                open = None;
            }
            (None, '„' | '“' | '«') => open = Some((text.len(), false)),
            (Some((start, false)), '“' | '”' | '»') => {
                let label = text[start..].trim_end().len();
                text.truncate(start + label);
                marks.push((start..text.len(), false));
                open = None;
            }
            (Some((start, false)), ' ' | '\u{a0}' | '\u{202f}') if text.len() == start => {}
            _ => text.push(c),
        }
    }
    (text, marks)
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

/// One tile: title on top, the glimpse, two lines. `chosen`: its
/// instructions are shown.
fn tile(ix: usize, feature: &Feature, chosen: bool, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let lines = feature.lines.iter().map(|line| {
        h_flex().items_start().gap_1p5().child("•").child(div().flex_1().min_w(px(0.)).child(*line))
    });
    let hovered = theme.primary.opacity(0.5);
    v_flex()
        .id(("feature", ix))
        .debug_selector(move || format!("feature-{ix}"))
        .cursor_pointer()
        .rounded_lg()
        .border_1()
        .border_color(if chosen { theme.primary } else { theme.border })
        .when(!chosen, |tile| tile.hover(move |style| style.border_color(hovered)))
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

fn photos(_: &App) -> AnyElement {
    let photo = |hue: f32| div().w(px(48.)).h(px(36.)).rounded_sm().bg(hsla(hue, 0.4, 0.62, 1.));
    v_flex()
        .gap_1()
        .child(h_flex().gap_1().child(photo(0.45)).child(photo(0.58)).child(photo(0.05)))
        .child(div().whitespace_nowrap().child("2026-07-14 18:32 · X-T5"))
        .child(div().whitespace_nowrap().child("6000 × 4000"))
        .into_any_element()
}

/// A file with the badges of the lists it is on.
fn marked_file(icon: IconName, name: &'static str, lists: &[&str], cx: &App) -> Div {
    let lists: Vec<String> = lists.iter().map(|l| l.to_string()).collect();
    h_flex()
        .gap_1p5()
        .whitespace_nowrap()
        .overflow_hidden()
        .child(Icon::new(icon).xsmall())
        .child(div().min_w(px(0.)).overflow_hidden().child(name))
        .children(crate::marks::badges(&lists, cx))
}

fn marks(cx: &App) -> AnyElement {
    v_flex()
        .gap_1()
        .child(h_flex().child(chip(ChipKind::List("1".into()))))
        .child(marked_file(IconName::FileText, "Angebot.docx", &["1"], cx))
        .child(marked_file(IconName::Music, "Demo.mp3", &["1", "2"], cx))
        .child(marked_file(IconName::FileCode, "main.rs", &["1"], cx))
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
    use super::{FEATURES, MAX_COLUMNS, columns, due, marked, open};
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{
        AnyWindowHandle, AppContext as _, Bounds, Context, IntoElement, Modifiers, Pixels, Render, ScrollDelta, ScrollEvent,
        Styled as _, TestAppContext, VisualTestContext, Window, WindowBounds, WindowOptions, div, point, px, size,
    };

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    /// Shown at the first start only (nothing saved yet) – not after it was
    /// shown once, and no longer at every start either.
    #[test]
    fn when_it_is_shown() {
        assert!(due(None));
        assert!(!due(Some("gezeigt\n")));
        assert!(!due(Some("bei-jedem-start\n")));
    }

    /// A window of `width` × `height` (never shown) with nothing in it.
    fn blank_window(cx: &mut TestAppContext, width: f32, height: f32) -> AnyWindowHandle {
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            let bounds = Bounds { origin: point(px(0.), px(0.)), size: size(px(width), px(height)) };
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| Blank)).expect("test window").0
        })
    }

    fn drawn(cx: &mut VisualTestContext, selector: String) -> Option<Bounds<Pixels>> {
        cx.debug_bounds(Box::leak(selector.into_boxed_str()))
    }

    fn click(cx: &mut VisualTestContext, selector: &str) {
        let at = drawn(cx, selector.to_string()).unwrap_or_else(|| panic!("{selector} drawn")).center();
        cx.simulate_click(at, Modifiers::none());
        cx.run_until_parked();
    }

    /// A click on a tile: all tiles in one column, the instructions beside
    /// it; another tile from the column switches them; the X goes back to
    /// the tiles side by side.
    #[gpui_kit::test]
    fn a_tile_shows_how_it_works(cx: &mut TestAppContext) {
        let window = blank_window(cx, 1200., 800.);
        let cx = &mut VisualTestContext::from_window(window, cx);
        cx.update(open);
        cx.run_until_parked();
        let shown = |cx: &mut VisualTestContext| (0..FEATURES).filter(|ix| drawn(cx, format!("overview-detail-{ix}")).is_some()).collect::<Vec<_>>();
        assert!(shown(cx).is_empty());

        click(cx, "feature-6");
        assert_eq!(shown(cx), [6]);
        let (first, second) = (drawn(cx, "feature-0".into()).unwrap(), drawn(cx, "feature-1".into()).unwrap());
        assert_eq!(first.left(), second.left(), "one column");
        assert!(second.top() > first.top());
        let detail = drawn(cx, "overview-detail-6".into()).unwrap();
        assert!(detail.left() > first.right() && detail.size.width > first.size.width * 2., "beside the column, wider: {detail:?}");

        // The chosen tile at the top of the column, level with the
        // instructions – once the tiles' heights have settled. (Here frames
        // are drawn on demand only; on screen the next ones follow anyway.)
        for _ in 0..4 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
        assert_eq!(drawn(cx, "feature-6".into()).unwrap().top(), detail.top(), "the chosen tile on top");
        click(cx, "feature-7");
        assert_eq!(shown(cx), [7], "chosen from the column");

        click(cx, "overview-back");
        assert!(shown(cx).is_empty());
        let (first, second) = (drawn(cx, "feature-0".into()).unwrap(), drawn(cx, "feature-1".into()).unwrap());
        assert!(second.left() > first.left() && second.top() == first.top(), "side by side again");
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)), "still open");

        // Esc: from the instructions back to the tiles, then it closes.
        click(cx, "feature-3");
        assert_eq!(shown(cx), [3]);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(shown(cx).is_empty(), "back to the tiles");
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)), "still open after the first Esc");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.executor().advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)), "the second Esc closes it");
    }

    /// Every tile opens its instructions with its picture – drawn, as tall as
    /// planned, not wider than the instructions – in a narrow window, too.
    #[gpui_kit::test]
    fn every_tile_has_its_picture(cx: &mut TestAppContext) {
        for (width, height) in [(1200., 800.), (700., 500.)] {
            let window = blank_window(cx, width, height);
            let cx = &mut VisualTestContext::from_window(window, cx);
            cx.update(open);
            cx.run_until_parked();
            click(cx, "feature-0");
            for ix in 0..FEATURES {
                // Like a user: the mouse wheel over the column until the
                // tile is in view.
                let tile = format!("feature-{ix}");
                for _ in 0..20 {
                    let column = drawn(cx, "overview-column".into()).expect("the column");
                    if drawn(cx, tile.clone()).unwrap().bottom() <= column.bottom() {
                        break;
                    }
                    let delta = ScrollDelta::Pixels(point(px(0.), px(-120.)));
                    cx.simulate_event(ScrollEvent { position: column.center(), delta, ..Default::default() });
                    cx.update(|window, _| window.refresh());
                    cx.run_until_parked();
                }
                click(cx, &tile);
                let detail = drawn(cx, format!("overview-detail-{ix}")).unwrap_or_else(|| panic!("instructions {ix}"));
                let scene = drawn(cx, format!("overview-scene-{ix}")).unwrap_or_else(|| panic!("picture {ix}"));
                assert_eq!(scene.size.height, px(super::scenes::HEIGHT), "picture {ix}");
                assert!(scene.left() >= detail.left() && scene.right() <= detail.right(), "picture {ix} {scene:?} in {detail:?}");
            }
        }
    }

    /// Taller than the window, the tiles scroll: the mouse wheel over them
    /// brings the last one fully into view.
    #[gpui_kit::test]
    fn the_tiles_scroll(cx: &mut TestAppContext) {
        let (width, height) = (1200., 600.);
        let window = blank_window(cx, width, height);
        let cx = &mut VisualTestContext::from_window(window, cx);
        cx.update(open);
        cx.run_until_parked();
        let last = format!("feature-{}", FEATURES - 1);
        let first = drawn(cx, "feature-0".into()).unwrap();
        assert!(drawn(cx, last.clone()).unwrap().bottom() > px(height), "the last tile below the window at first");
        for _ in 0..20 {
            if drawn(cx, last.clone()).unwrap().bottom() <= px(height) {
                break;
            }
            let delta = ScrollDelta::Pixels(point(px(0.), px(-120.)));
            cx.simulate_event(ScrollEvent { position: first.center(), delta, ..Default::default() });
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
        assert!(drawn(cx, last.clone()).unwrap().bottom() <= px(height), "the last tile scrolled into view");
        assert!(drawn(cx, "feature-0".into()).unwrap().top() < first.top(), "the first one went up");
    }

    /// Keys lose their backticks and keep a thin space on either side; a
    /// button's name loses its quotes – in each language's style.
    #[test]
    fn keys_and_buttons_are_set_off() {
        let (text, marks) = marked("`Ctrl+C` copies");
        assert_eq!(text, "\u{2009}Ctrl+C\u{2009} copies");
        assert_eq!(marks, [(0..text.find(" copies").unwrap(), true)]);
        for (step, label) in [
            ("“Rename now” renames", "Rename now"),
            ("„Jetzt umbenennen“ benennt", "Jetzt umbenennen"),
            ("« Renommer maintenant » renomme", "Renommer maintenant"),
            ("„Zmień nazwy teraz” zmienia", "Zmień nazwy teraz"),
        ] {
            let (text, marks) = marked(step);
            assert_eq!(marks.len(), 1, "{step}");
            assert_eq!(&text[marks[0].0.clone()], label, "{step}");
            assert!(!marks[0].1);
            assert!(!text.contains(['“', '”', '„', '«', '»']), "{text}");
        }
        assert_eq!(marked("nothing set off").1, []);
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

    /// All tiles are drawn, in a window too small for them (it scrolls);
    /// Esc closes it. (A window that is never shown.)
    #[gpui_kit::test]
    fn all_tiles(cx: &mut TestAppContext) {
        let window = blank_window(cx, 900., 500.);
        let cx = &mut VisualTestContext::from_window(window, cx);
        cx.update(open);
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        for ix in 0..FEATURES {
            assert!(cx.debug_bounds(Box::leak(format!("feature-{ix}").into_boxed_str())).is_some(), "tile {ix} drawn");
        }
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.executor().advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
    }
}
