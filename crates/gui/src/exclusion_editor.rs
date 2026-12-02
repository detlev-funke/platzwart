//! Exclusions as colored chips in one large field, plus a file size range
//! slider. Everything is remembered between runs.
//!
//! Typing `folder/` makes a folder chip, `*.log` an extension chip,
//! `name.txt` or `report*.pdf` a file chip (see `Exclusions::classify`).
//! Enter, comma or semicolon turn the text into a chip; Backspace in the
//! empty field removes the last one. Clicking a chip switches it on or off,
//! its symbol switches the kind, × removes it.

use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::search::{ExclusionKind, Exclusions};
use platzwart_core::{browse, format};

actions!(exclusion_editor, [AddExclusion]);

const KEY_CONTEXT: &str = "ExclusionEditor";

/// Enter in the field adds the exclusion. A binding of its own, deeper than a
/// dialog's: bindings come before key listeners, and the dialog would
/// otherwise take Enter as "OK".
pub fn init(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("enter", AddExclusion, Some(KEY_CONTEXT))]);
}

pub enum ExclusionEditorEvent {
    Changed,
    /// "Reset" was clicked (only offered where `set_offers_reset` asked for it).
    Reset,
}

impl EventEmitter<ExclusionEditorEvent> for ExclusionEditor {}

/// Slider positions 0..=STEPS on a logarithmic scale; 0 is "no lower
/// limit", STEPS is "no upper limit".
const STEPS: f32 = 100.0;
/// While the size slider is dragged, apply it at most this often.
const LIVE_EVERY: Duration = Duration::from_millis(120);
/// log2 of the largest size the scale covers (16 TiB).
const MAX_LOG2: f32 = 44.0;

fn size_at(position: f32) -> u64 {
    2f64.powf(f64::from(position / STEPS * MAX_LOG2)) as u64
}

fn position_of(size: u64) -> f32 {
    ((size.max(1) as f64).log2() as f32 / MAX_LOG2 * STEPS).clamp(1.0, STEPS - 1.0)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Chip {
    kind: ExclusionKind,
    value: String,
    enabled: bool,
}

/// What is remembered: the chips (also switched-off ones) and the size range.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Saved {
    chips: Vec<Chip>,
    min_size: Option<u64>,
    max_size: Option<u64>,
}

impl Saved {
    fn file() -> Option<std::path::PathBuf> {
        browse::config_dir().map(|d| d.join("ausschluesse.txt"))
    }

    /// `kind<TAB>an|aus<TAB>value` lines (kind `ordner`, `datei` or
    /// `endung`), plus `groesse<TAB>min<TAB>max`. The German words are the
    /// file format, not UI texts.
    fn load() -> Self {
        let mut saved = Self::default();
        let Some(text) = Self::file().and_then(|f| std::fs::read_to_string(f).ok()) else { return saved };
        for line in text.lines() {
            let mut parts = line.splitn(3, '\t');
            let (Some(a), Some(b), Some(c)) = (parts.next(), parts.next(), parts.next()) else { continue };
            let kind = match a {
                "ordner" => ExclusionKind::Folder,
                "datei" => ExclusionKind::File,
                "endung" => ExclusionKind::Extension,
                "groesse" => {
                    saved.min_size = b.parse().ok();
                    saved.max_size = c.parse().ok();
                    continue;
                }
                _ => continue,
            };
            saved.chips.push(Chip { kind, value: c.to_string(), enabled: b == "an" });
        }
        saved
    }

    fn save(&self) {
        let Some(file) = Self::file() else { return };
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut text = String::new();
        for chip in &self.chips {
            let kind = match chip.kind {
                ExclusionKind::Folder => "ordner",
                ExclusionKind::File => "datei",
                ExclusionKind::Extension => "endung",
            };
            let state = if chip.enabled { "an" } else { "aus" };
            text.push_str(&format!("{kind}\t{state}\t{}\n", chip.value));
        }
        let size = |s: Option<u64>| s.map(|s| s.to_string()).unwrap_or_default();
        text.push_str(&format!("groesse\t{}\t{}\n", size(self.min_size), size(self.max_size)));
        let _ = std::fs::write(file, text);
    }
}

pub struct ExclusionEditor {
    saved: Saved,
    /// The active exclusions: enabled chips and the size range.
    exclusions: Exclusions,
    input: Entity<InputState>,
    slider: Entity<SliderState>,
    /// Main switch; off means no exclusions apply, whatever the chips say.
    active: bool,
    /// When the slider last applied its value while being dragged.
    last_live: Option<Instant>,
    /// Shows a "Reset" button in the head row (the search card does).
    offers_reset: bool,
    /// Whether changes are written to disk (not for the archive dialog's copy).
    persist: bool,
    _subscriptions: Vec<Subscription>,
}

impl ExclusionEditor {
    /// The app's editor: the remembered chips with their own on/off state,
    /// behind a main switch that starts off, so nothing is hidden by surprise.
    pub fn remembered(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::with(Saved::load(), true, window, cx);
        this.active = false;
        this.update_exclusions();
        this
    }

    /// The main switch: whether the exclusions apply at all.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active != active {
            self.active = active;
            self.update_exclusions();
            cx.emit(ExclusionEditorEvent::Changed);
            cx.notify();
        }
    }

    /// A one-off editor (archive dialog) starting from `initial`.
    pub fn new(initial: &Exclusions, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut saved = Saved { min_size: initial.min_size, max_size: initial.max_size, ..Default::default() };
        for (kind, list) in [
            (ExclusionKind::Folder, &initial.folders),
            (ExclusionKind::File, &initial.files),
            (ExclusionKind::Extension, &initial.extensions),
        ] {
            saved.chips.extend(list.iter().map(|value| Chip { kind, value: value.clone(), enabled: true }));
        }
        Self::with(saved, false, window, cx)
    }

    fn with(saved: Saved, persist: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("node_modules/, *.log, Thumbs.db…")));
        let range = SliderValue::Range(
            saved.min_size.map_or(0.0, position_of),
            saved.max_size.map_or(STEPS, position_of),
        );
        let slider = cx.new(|_| SliderState::new().min(0.).max(STEPS).step(1.).default_value(range));
        let subscriptions = vec![
            cx.subscribe_in(&input, window, |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => this.commit(window, cx),
                InputEvent::Change if input.read(cx).value().contains([',', ';']) => this.commit(window, cx),
                _ => {}
            }),
            cx.subscribe(&slider, |this, _, event: &SliderEvent, cx| match event {
                // Labels follow the drag; the (costly) filtering waits for the release.
                SliderEvent::Change(value) => {
                    // Filter while dragging, but not on every pixel: a recount
                    // of a whole drive takes a moment.
                    this.set_sizes(*value);
                    if this.last_live.is_none_or(|t| t.elapsed() >= LIVE_EVERY) {
                        this.last_live = Some(Instant::now());
                        this.changed(cx);
                    } else {
                        this.update_exclusions();
                        cx.notify();
                    }
                }
                SliderEvent::Release(value) => {
                    this.set_sizes(*value);
                    this.changed(cx);
                }
            }),
        ];
        let mut this =
            Self { saved, exclusions: Exclusions::default(), input, slider, active: true, last_live: None, offers_reset: false, persist, _subscriptions: subscriptions };
        this.update_exclusions();
        this
    }

    /// Offer a "Reset" button in the head row (it emits `Reset`).
    pub fn set_offers_reset(&mut self, offers: bool) {
        self.offers_reset = offers;
    }

    pub fn exclusions(&self) -> &Exclusions {
        &self.exclusions
    }

    /// "Reset": switch the exclusions off as a whole; the chips and
    /// their own state stay for next time.
    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |i, cx| i.set_value("", window, cx));
        self.active = false;
        self.changed(cx);
    }

    fn update_exclusions(&mut self) {
        if !self.active {
            self.exclusions = Exclusions::default();
            return;
        }
        let mut exclusions =
            Exclusions { min_size: self.saved.min_size, max_size: self.saved.max_size, ..Default::default() };
        for chip in self.saved.chips.iter().filter(|c| c.enabled) {
            exclusions.add(chip.kind, chip.value.clone());
        }
        self.exclusions = exclusions;
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.update_exclusions();
        if self.persist {
            self.saved.save();
        }
        cx.emit(ExclusionEditorEvent::Changed);
        cx.notify();
    }

    fn set_sizes(&mut self, value: SliderValue) {
        let SliderValue::Range(low, high) = value else { return };
        self.saved.min_size = (low > 0.0).then(|| size_at(low));
        self.saved.max_size = (high < STEPS).then(|| size_at(high));
        // Narrowing the range means the user wants it to apply.
        if self.saved.min_size.is_some() || self.saved.max_size.is_some() {
            self.active = true;
        }
    }

    /// Turn the typed text into chips.
    fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        let mut added = false;
        for part in text.split([',', ';']) {
            let Some((kind, value)) = Exclusions::classify(part) else { continue };
            match self.saved.chips.iter_mut().find(|c| c.kind == kind && c.value.eq_ignore_ascii_case(&value)) {
                Some(existing) => existing.enabled = true,
                None => self.saved.chips.push(Chip { kind, value, enabled: true }),
            }
            added = true;
        }
        self.input.update(cx, |i, cx| i.set_value("", window, cx));
        if added {
            self.active = true;
            self.changed(cx);
        }
    }

    fn toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(chip) = self.saved.chips.get_mut(ix) {
            chip.enabled = !chip.enabled;
            if chip.enabled {
                self.active = true;
            }
            self.changed(cx);
        }
    }

    fn remove(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.saved.chips.len() {
            self.saved.chips.remove(ix);
            self.changed(cx);
        }
    }

    /// Folder → file → extension → folder.
    fn cycle(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(chip) = self.saved.chips.get_mut(ix) else { return };
        let (kind, value) = match chip.kind {
            ExclusionKind::Folder => (ExclusionKind::File, chip.value.clone()),
            ExclusionKind::File => {
                let ext = chip.value.rsplit_once('.').map_or(chip.value.as_str(), |(_, e)| e).trim_start_matches('*');
                (ExclusionKind::Extension, ext.to_lowercase())
            }
            ExclusionKind::Extension => (ExclusionKind::Folder, chip.value.clone()),
        };
        if !value.is_empty() {
            chip.kind = kind;
            chip.value = value;
            self.changed(cx);
        }
    }

    fn render_chip(&self, ix: usize, chip: &Chip, cx: &mut Context<Self>) -> AnyElement {
        let (color, icon, label, what) = match chip.kind {
            ExclusionKind::Folder => (hsla(0.58, 0.65, 0.5, 1.), IconName::Folder, format!("{}/", chip.value), tr!("Folder")),
            ExclusionKind::File => (hsla(0.38, 0.55, 0.42, 1.), IconName::File, chip.value.clone(), tr!("File")),
            ExclusionKind::Extension => {
                (hsla(0.08, 0.85, 0.5, 1.), IconName::FileText, format!("*.{}", chip.value), tr!("Extension"))
            }
        };
        let muted = cx.theme().muted_foreground;
        let enabled = chip.enabled;
        h_flex()
            .id(("chip", ix))
            .gap_1()
            .pl_1()
            .pr_0p5()
            .rounded_md()
            .border_1()
            .text_xs()
            .cursor_pointer()
            .map(|this| {
                if enabled {
                    this.border_color(color.opacity(0.45)).bg(color.opacity(0.12))
                } else {
                    this.border_color(muted.opacity(0.3)).text_color(muted).line_through()
                }
            })
            .tooltip(move |window, cx| {
                let text = if enabled { tr!("On – click to switch off") } else { tr!("Off – click to switch on") };
                gpui_kit::component::tooltip::Tooltip::new(text).build(window, cx)
            })
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(ix, cx)))
            .child(
                div()
                    .id(("chip-kind", ix))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tr!("{kind} – click to change the type", kind = what))
                            .build(window, cx)
                    })
                    .child(Icon::new(icon).xsmall().text_color(if enabled { color } else { muted }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.cycle(ix, cx);
                    })),
            )
            .child(label)
            .child(
                div()
                    .id(("chip-remove", ix))
                    .px_0p5()
                    .text_color(muted)
                    .hover(|s| s.text_color(color))
                    .child("×")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.remove(ix, cx);
                    })),
            )
            .into_any_element()
    }
}

impl Render for ExclusionEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let chips: Vec<AnyElement> = self
            .saved
            .chips
            .clone()
            .iter()
            .enumerate()
            .map(|(ix, chip)| self.render_chip(ix, chip, cx))
            .collect();
        let range = match (self.saved.min_size, self.saved.max_size) {
            (None, None) => tr!("all sizes").to_string(),
            (Some(min), None) => tr!("from {size}", size = format::bytes(min)),
            (None, Some(max)) => tr!("up to {size}", size = format::bytes(max)),
            (Some(min), Some(max)) => format!("{} – {}", format::bytes(min), format::bytes(max)),
        };
        let input_empty = self.input.read(cx).value().is_empty();

        v_flex()
            .gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .justify_between()
                            // The switch says whether they apply; its label names them.
                            .child(
                                Switch::new("exclusions-active")
                                    .small()
                                    .checked(self.active)
                                    .label(tr!("Exclusions"))
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| this.set_active(*checked, cx))),
                            )
                            // How to type them, short, in the same line.
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .px_3()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(tr!("folder/ · *.ext · name* – Enter adds")),
                            )
                            .when(self.offers_reset, |this| {
                                this.child(
                                    Button::new("exclusions-reset")
                                        .xsmall()
                                        .label(tr!("Reset"))
                                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ExclusionEditorEvent::Reset))),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .id("exclusion-field")
                            .flex_wrap()
                            .items_start()
                            .content_start()
                            .gap_1()
                            .p_1p5()
                            .min_h(px(84.))
                            .rounded_md()
                            .border_1()
                            .border_color(theme.input)
                            .bg(theme.background)
                            .key_context(KEY_CONTEXT)
                            .on_action(cx.listener(|this, _: &AddExclusion, window, cx| this.commit(window, cx)))
                            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                                if event.keystroke.key == "backspace" && input_empty && !this.saved.chips.is_empty() {
                                    let last = this.saved.chips.len() - 1;
                                    this.remove(last, cx);
                                    cx.stop_propagation();
                                }
                            }))
                            .children(chips)
                            .child(div().flex_1().min_w(px(160.)).child(Input::new(&self.input).small().appearance(false))),
                    )

            )
            // Label, slider and the range in one line.
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .text_xs()
                    .child(div().flex_shrink_0().text_color(theme.muted_foreground).child(tr!("File size")))
                    .child(div().flex_1().min_w(px(80.)).child(Slider::new(&self.slider)))
                    .child(div().flex_shrink_0().min_w(px(120.)).text_right().child(range)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{STEPS, position_of, size_at};

    #[test]
    fn log_scale_round_trips() {
        for size in [1024u64, 1 << 20, 500 << 20, 3 << 30] {
            let back = size_at(position_of(size));
            let ratio = back as f64 / size as f64;
            assert!((0.7..1.45).contains(&ratio), "{size} -> {back}");
        }
        assert!(size_at(STEPS / 2.0) > 1 << 20 && size_at(STEPS / 2.0) < 1 << 24);
    }
}

#[cfg(test)]
mod dialog_tests {
    use super::ExclusionEditor;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AppContext as _, Bounds, Context, Focusable as _, IntoElement, ParentElement as _, Render, TestAppContext, Window,
        WindowBounds,
        WindowOptions, div, point, px, size,
    };
    use platzwart_core::search::Exclusions;

    struct Host;

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    /// In the archive dialog, Enter in the exclusion field adds the
    /// exclusion; it must not close the dialog.
    #[gpui_kit::test]
    fn enter_adds_an_exclusion_and_keeps_the_dialog_open(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(super::init);
        let window = cx.update(|cx| {
            let bounds = Bounds { origin: point(px(0.), px(0.)), size: size(px(800.), px(600.)) };
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| Host)).expect("test window").0
        });
        let editor = cx
            .update_window(window, |_, window, cx| {
                let editor = cx.new(|cx| ExclusionEditor::new(&Exclusions::default(), window, cx));
                let content = editor.clone();
                window.open_dialog(cx, move |dialog, _, _| dialog.child(content.clone()));
                window.render_frame(cx);
                let input = editor.read(cx).input.clone();
                window.focus(&input.focus_handle(cx), cx);
                window.input("*.log", cx);
                window.press("enter", cx);
                assert!(window.has_active_dialog(cx), "Enter closed the dialog");
                editor
            })
            .unwrap();
        cx.update(|cx| assert!(!editor.read(cx).exclusions().is_empty(), "Enter did not add the exclusion"));
    }
}
