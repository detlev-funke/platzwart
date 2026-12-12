//! Exclusions as colored chips in one large field, plus a file size range
//! slider. Everything is remembered between runs.
//!
//! Typing `folder/` makes a folder chip, `*.log` an extension chip,
//! `name.txt` or `report*.pdf` a file chip (see `Exclusions::classify`),
//! `@code` or `@name` a group chip: a type group or a search group of
//! one's own, which leaves out what it holds (as it is when applied);
//! `&1` a list chip: leaves out the files on that list (see `marks`).
//! Enter, comma or semicolon turn the text into a chip; Backspace in the
//! empty field removes the last one. Clicking a chip switches it on or off,
//! its symbol switches the kind, × removes it. While typing, a list below
//! suggests groups and what is often left out (see `chip_help`).

use std::time::{Duration, Instant};

use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::search::{ExclusionKind, Exclusions};

use crate::chip::{self, Paint};
use crate::chip_help::{self, ChipHelp, ChipHelpEvent, Look};
use crate::search_chips::{self, ChipKind, ChipText as _};
use platzwart_core::{format, settings};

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
    kind: Kind,
    enabled: bool,
}

/// What a chip leaves out.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    /// A folder, file or extension (see `Exclusions::classify`).
    Plain(ExclusionKind, String),
    /// A chip as the search field has it: a search group (built in, or one's
    /// own by name) or a list (its files are found by the app).
    Search(ChipKind),
}

impl Kind {
    /// What a typed group or list chip becomes; other search chips are
    /// plain ones.
    fn of(chip: ChipKind) -> Self {
        match chip {
            ChipKind::Extension(ext) => Kind::Plain(ExclusionKind::Extension, ext),
            ChipKind::Folder(name) => Kind::Plain(ExclusionKind::Folder, name),
            other => Kind::Search(other),
        }
    }

    /// As remembered: the kind's word in the file and the value (a group by
    /// its key or name).
    fn stored(&self) -> (&'static str, &str) {
        match self {
            Kind::Plain(ExclusionKind::Folder, value) => ("ordner", value),
            Kind::Plain(ExclusionKind::File, value) => ("datei", value),
            Kind::Plain(ExclusionKind::Extension, value) => ("endung", value),
            Kind::Search(ChipKind::Group(key)) => ("gruppe", key),
            Kind::Search(ChipKind::Own(name)) => ("gruppe", name),
            Kind::Search(ChipKind::List(name)) => ("liste", name),
            // Not made by `of`, but saved the same way.
            Kind::Search(ChipKind::Folder(name)) => ("ordner", name),
            Kind::Search(ChipKind::Extension(ext)) => ("endung", ext),
        }
    }

    /// Back from the file: a group by key or name as `@…` is typed (one's
    /// own first); a group of one's own that is gone stays one, leaving
    /// out nothing.
    fn restored(word: &str, value: &str) -> Option<Self> {
        Some(match word {
            "ordner" => Kind::Plain(ExclusionKind::Folder, value.to_string()),
            "datei" => Kind::Plain(ExclusionKind::File, value.to_string()),
            "endung" => Kind::Plain(ExclusionKind::Extension, value.to_string()),
            "gruppe" => Kind::Search(
                search_chips::parse(&format!("@{value}"))
                    .filter(|c| matches!(c, ChipKind::Group(_) | ChipKind::Own(_)))
                    .unwrap_or_else(|| ChipKind::Own(value.to_string())),
            ),
            "liste" => Kind::Search(ChipKind::List(value.to_string())),
            _ => return None,
        })
    }

    fn is_group(&self) -> bool {
        matches!(self, Kind::Search(ChipKind::Group(_) | ChipKind::Own(_)))
    }
}

/// What is remembered: the chips (also switched-off ones) and the size range.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Saved {
    chips: Vec<Chip>,
    min_size: Option<u64>,
    max_size: Option<u64>,
}

impl Saved {
    const FILE: &str = "ausschluesse.txt";

    fn load(file: &str) -> Self {
        settings::read(file).map(|text| Self::parse(&text)).unwrap_or_default()
    }

    fn save(&self, file: &str) {
        let _ = settings::write(file, &self.text());
    }

    /// `kind<TAB>an|aus<TAB>value` lines (kind `ordner`, `datei`,
    /// `endung`, `gruppe` or `liste`), plus `groesse<TAB>min<TAB>max`. The
    /// German words are the file format, not UI texts.
    fn parse(text: &str) -> Self {
        let mut saved = Self::default();
        for line in text.lines() {
            let mut parts = line.splitn(3, '\t');
            let (Some(a), Some(b), Some(c)) = (parts.next(), parts.next(), parts.next()) else { continue };
            if a == "groesse" {
                saved.min_size = b.parse().ok();
                saved.max_size = c.parse().ok();
                continue;
            }
            if let Some(kind) = Kind::restored(a, c) {
                saved.chips.push(Chip { kind, enabled: b == "an" });
            }
        }
        saved
    }

    /// See [`Self::parse`].
    fn text(&self) -> String {
        let mut text = String::new();
        for chip in &self.chips {
            let (kind, value) = chip.kind.stored();
            let state = if chip.enabled { "an" } else { "aus" };
            text.push_str(&format!("{kind}\t{state}\t{value}\n"));
        }
        let size = |s: Option<u64>| s.map(|s| s.to_string()).unwrap_or_default();
        text.push_str(&format!("groesse\t{}\t{}\n", size(self.min_size), size(self.max_size)));
        text
    }
}

pub struct ExclusionEditor {
    saved: Saved,
    /// The active exclusions: enabled chips and the size range.
    exclusions: Exclusions,
    input: Entity<InputState>,
    /// The typing help below the field.
    help: Entity<ChipHelp>,
    slider: Entity<SliderState>,
    /// Main switch; off means no exclusions apply, whatever the chips say.
    active: bool,
    /// When the slider last applied its value while being dragged.
    last_live: Option<Instant>,
    /// Shows a "Reset" button in the head row (the search card does).
    offers_reset: bool,
    /// The settings file the chips are remembered in.
    file: &'static str,
    /// What the main switch says.
    label: &'static str,
    _subscriptions: Vec<Subscription>,
}

impl ExclusionEditor {
    /// The app's editor: the remembered chips with their own on/off state,
    /// behind a main switch that starts off, so nothing is hidden by surprise.
    pub fn remembered(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::with(Saved::load(Saved::FILE), window, cx);
        this.active = false;
        this.update_exclusions();
        this
    }

    /// An editor of its own (the Changes panel's filter): its chips
    /// remembered in `file`, the main switch `active` as handed over and
    /// saying `label`.
    pub fn stored_in(file: &'static str, active: bool, label: &'static str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::with(Saved::load(file), window, cx);
        (this.file, this.active, this.label) = (file, active, label);
        this.update_exclusions();
        this
    }

    /// The main switch: whether the exclusions apply at all.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// The main switch as handed over, without telling anyone (the app
    /// applies the exclusions itself, then).
    pub fn restore_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.active = active;
        self.update_exclusions();
        cx.notify();
    }

    /// See [`Self::is_active`].
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active != active {
            self.active = active;
            self.update_exclusions();
            cx.emit(ExclusionEditorEvent::Changed);
            cx.notify();
        }
    }

    fn with(saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("node_modules/, *.log, Thumbs.db, @code …")));
        let range = SliderValue::Range(
            saved.min_size.map_or(0.0, position_of),
            saved.max_size.map_or(STEPS, position_of),
        );
        let slider = cx.new(|_| SliderState::new().min(0.).max(STEPS).step(1.).default_value(range));
        let help = cx.new(|cx| ChipHelp::new(&input, chip_help::Field::Exclusions, 380., window, cx));
        let subscriptions = vec![
            cx.subscribe(&help, |this, _, event: &ChipHelpEvent, cx| {
                let ChipHelpEvent::Pick(pick) = event;
                if this.add_typed(&pick.typed) {
                    this.active = true;
                    this.changed(cx);
                }
            }),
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
        let mut this = Self {
            saved,
            exclusions: Exclusions::default(),
            input,
            help,
            slider,
            active: true,
            last_live: None,
            offers_reset: false,
            file: Saved::FILE,
            label: tr!("Exclusions"),
            _subscriptions: subscriptions,
        };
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

    /// The lists whose files are left out (switched on, and the
    /// exclusions on as a whole).
    pub fn lists(&self) -> Vec<String> {
        if !self.active {
            return Vec::new();
        }
        // A group of one's own may hold lists too.
        let chips: Vec<search_chips::Chip> = self
            .saved
            .chips
            .iter()
            .filter_map(|c| match &c.kind {
                Kind::Search(kind) => Some(search_chips::Chip { kind: kind.clone(), on: c.enabled }),
                Kind::Plain(..) => None,
            })
            .collect();
        search_chips::lists(&chips)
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
            match &chip.kind {
                Kind::Plain(kind, value) => exclusions.add(*kind, value.clone()),
                // Groups leave out what they hold; lists nothing here, their
                // files are found by the app, see `lists`.
                Kind::Search(chip) => search_chips::into_exclusions(std::slice::from_ref(chip), &mut exclusions),
            }
        }
        self.exclusions = exclusions;
    }

    /// Search groups of one's own changed: groups among the chips leave
    /// out what they hold now.
    pub fn groups_changed(&mut self, cx: &mut Context<Self>) {
        if self.saved.chips.iter().any(|c| c.kind.is_group()) {
            self.update_exclusions();
            cx.emit(ExclusionEditorEvent::Changed);
            cx.notify();
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.update_exclusions();
        self.saved.save(self.file);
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
            added |= self.add_typed(part);
        }
        self.input.update(cx, |i, cx| i.set_value("", window, cx));
        if added {
            self.active = true;
            self.changed(cx);
        }
    }

    /// Pasted text of several parts (any whitespace, `,` or `;` between
    /// them): each part becomes a chip; whether it was taken (otherwise the
    /// field inserts it as usual). What is being typed stays.
    fn paste(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let parts = search_chips::pasted_parts(text, true);
        if parts.len() < 2 {
            return false;
        }
        let mut added = false;
        for part in &parts {
            added |= self.add_typed(part);
        }
        if added {
            self.active = true;
            self.changed(cx);
        }
        true
    }

    /// One typed entry as a chip (switched on if it is there already);
    /// whether it was one.
    fn add_typed(&mut self, part: &str) -> bool {
        let kind = match search_chips::parse(part.trim()) {
            // `@code`, `@name`, `&1`: as the search field takes them.
            Some(chip @ (ChipKind::Group(_) | ChipKind::Own(_) | ChipKind::List(_))) => Kind::of(chip),
            _ if part.trim().starts_with('@') => return false,
            _ => match Exclusions::classify(part) {
                Some((kind, value)) => Kind::Plain(kind, value),
                None => return false,
            },
        };
        self.add_chip(kind);
        true
    }

    /// Adds a chip (switched on); the same again, any case – a group by
    /// key or name – is switched on instead.
    fn add_chip(&mut self, kind: Kind) {
        let (word, value) = kind.stored();
        let same = |c: &&mut Chip| {
            let (w, v) = c.kind.stored();
            w == word && v.eq_ignore_ascii_case(value)
        };
        match self.saved.chips.iter_mut().find(same) {
            Some(existing) => existing.enabled = true,
            None => self.saved.chips.push(Chip { kind, enabled: true }),
        }
    }

    /// Leaves out `value` (a folder, a file, an extension – also by its
    /// whole path, as `C:\Daten\Cache/` would be typed): a chip of its own,
    /// the exclusions switched on.
    pub fn exclude(&mut self, kind: ExclusionKind, value: String, cx: &mut Context<Self>) {
        self.add_chip(Kind::Plain(kind, value));
        self.active = true;
        self.changed(cx);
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
        let (kind, value) = match &chip.kind {
            Kind::Plain(ExclusionKind::Folder, value) => (ExclusionKind::File, value.clone()),
            Kind::Plain(ExclusionKind::File, value) => {
                let ext = value.rsplit_once('.').map_or(value.as_str(), |(_, e)| e).trim_start_matches('*');
                (ExclusionKind::Extension, ext.to_lowercase())
            }
            Kind::Plain(ExclusionKind::Extension, value) => (ExclusionKind::Folder, value.clone()),
            // A group stays a group, a list a list.
            Kind::Search(_) => return,
        };
        if !value.is_empty() {
            chip.kind = Kind::Plain(kind, value);
            self.changed(cx);
        }
    }

    fn render_chip(&self, ix: usize, chip: &Chip, cx: &mut Context<Self>) -> AnyElement {
        // Colors and symbols as in the search field (see `Look`).
        let (paint, label, what): (Paint, String, String) = match &chip.kind {
            Kind::Plain(kind, value) => {
                let (look, label, name) = match kind {
                    ExclusionKind::Folder => (Look::Folder, format!("{value}/"), tr!("Folder")),
                    ExclusionKind::File => (Look::File, value.clone(), tr!("File")),
                    ExclusionKind::Extension => (Look::Extension, format!("*.{value}"), tr!("Extension")),
                };
                (look.into(), label, tr!("{kind} – click to change the type", kind = name))
            }
            // A group of one's own that is gone: red, as a warning.
            Kind::Search(ChipKind::Own(name)) if !search_chips::own_group_exists(name) => (
                Paint::new(hsla(0.0, 0.6, 0.5, 1.), Look::Own.icon()),
                format!("@{name}"),
                tr!("No search group of this name (any more)").to_string(),
            ),
            Kind::Search(kind) => (Look::of(kind).into(), kind.label(), kind.explain()),
        };
        let color = paint.color;
        // The symbol switches the kind.
        let cycle = cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.cycle(ix, cx);
        });
        let symbol = move |icon: Icon| {
            div()
                .id(("chip-kind", ix))
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(what.clone()).build(window, cx))
                .child(icon)
                .on_click(cycle)
                .into_any_element()
        };
        chip::chip_with_symbol(("chip", ix), paint, label, chip.enabled, None, symbol, cx)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(ix, cx)))
            .child(chip::remove_button(("chip-remove", ix), color, cx).on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.remove(ix, cx);
            })))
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
        // A single line would glue a pasted list together.
        let this = cx.entity().downgrade();
        let input = Input::new(&self.input).small().appearance(false).on_paste(move |item, _, cx| {
            item.text().is_some_and(|text| this.update(cx, |this, cx| this.paste(&text, cx)).unwrap_or(false))
        });
        let field = h_flex()
            .id("exclusion-field")
            .relative()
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
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "backspace" && input_empty && !this.saved.chips.is_empty() {
                    let last = this.saved.chips.len() - 1;
                    this.remove(last, cx);
                    cx.stop_propagation();
                }
            }))
            .children(chips)
            .child(div().flex_1().min_w(px(160.)).child(input))
            .child(self.help.clone());
        // Up, Down, Enter, Tab and Escape reach the list below first.
        let field = chip_help::keys(field, &self.help);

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
                                    .label(self.label)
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
                                    .child(tr!("folder/ · *.ext · name* · @group · &list – ↓ lists suggestions")),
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
                    .child(field)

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
    use super::{Chip, ChipKind, ExclusionKind, Kind, STEPS, Saved, position_of, size_at};

    /// The remembered chips come back as they were and are written the
    /// same way: groups by key or name (a group of one's own that is gone
    /// too), lists by name.
    #[test]
    fn remembered_as_before() {
        let text = "ordner\tan\tnode_modules\ndatei\taus\tThumbs.db\nendung\tan\tlog\ngruppe\tan\tcode\n\
                    gruppe\taus\tLängst Weg\nliste\tan\t1\ngroesse\t1024\t\n";
        let saved = Saved::parse(text);
        let kinds: Vec<Kind> = saved.chips.iter().map(|c| c.kind.clone()).collect();
        assert_eq!(
            kinds,
            [
                Kind::Plain(ExclusionKind::Folder, "node_modules".into()),
                Kind::Plain(ExclusionKind::File, "Thumbs.db".into()),
                Kind::Plain(ExclusionKind::Extension, "log".into()),
                Kind::Search(ChipKind::Group("code")),
                Kind::Search(ChipKind::Own("Längst Weg".into())),
                Kind::Search(ChipKind::List("1".into())),
            ]
        );
        assert_eq!(saved.chips[1], Chip { kind: kinds[1].clone(), enabled: false });
        assert_eq!((saved.min_size, saved.max_size), (Some(1024), None));
        assert_eq!(saved.text(), text);
    }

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
mod group_tests {
    use super::{ExclusionEditor, Kind, Saved};
    use crate::search_chips::{self, ChipKind};
    use gpui_kit::TestAppContext;

    /// `@code` and a search group of one's own become group chips and leave
    /// out what they hold; an unknown `@name` is no chip (drawn in a window
    /// that is never shown).
    #[gpui_kit::test]
    fn search_groups_as_exclusions(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        search_chips::save_group("Bauzeug", &[ChipKind::Folder("build".into()), ChipKind::Extension("obj".into())]).unwrap();
        let (editor, cx) = cx.add_window_view(|window, cx| ExclusionEditor::with(Saved::default(), window, cx));
        editor.update_in(cx, |e, window, cx| {
            e.input.update(cx, |i, cx| i.set_value("@code, @bauzeug; @gibtsnicht", window, cx));
            e.commit(window, cx);
        });
        cx.run_until_parked();
        editor.read_with(cx, |e, _| {
            assert_eq!(e.saved.chips.iter().filter(|c| c.kind.is_group()).count(), 2);
            let ex = e.exclusions();
            assert!(ex.extensions.iter().any(|x| x == "rs") && ex.extensions.iter().any(|x| x == "obj"), "{ex:?}");
            assert!(ex.folders.iter().any(|f| f == "build"));
            assert!(ex.excludes("main.rs", false, 10) && ex.excludes("build", true, 0) && !ex.excludes("notiz.txt", false, 10));
        });
    }

    /// `&1` is a list chip: its files are left out (found by the app);
    /// it is remembered as such.
    #[gpui_kit::test]
    fn lists_as_exclusions(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (editor, cx) = cx.add_window_view(|window, cx| ExclusionEditor::with(Saved::default(), window, cx));
        editor.update_in(cx, |e, window, cx| {
            e.input.update(cx, |i, cx| i.set_value("&1, *.tmp", window, cx));
            e.commit(window, cx);
        });
        editor.read_with(cx, |e, _| {
            assert_eq!(e.lists(), ["1"]);
            assert_eq!(e.saved.chips.iter().filter(|c| matches!(c.kind, Kind::Search(ChipKind::List(_)))).count(), 1);
            assert!(e.exclusions().excludes("a.tmp", false, 1), "the others still apply");
        });
        editor.update(cx, |e, cx| e.set_active(false, cx));
        assert!(editor.read_with(cx, |e, _| e.lists().is_empty()), "switched off: none");
    }

    /// Pasted, a list comes apart at any whitespace, `,` and `;`: every
    /// part a chip, what is being typed stays (through the test platform's
    /// own clipboard, not the system's).
    #[gpui_kit::test]
    fn pasting_a_list_makes_chips(cx: &mut TestAppContext) {
        use gpui_kit::Focusable as _;
        cx.update(gpui_kit::init);
        let (editor, cx) = cx.add_window_view(|window, cx| ExclusionEditor::with(Saved::default(), window, cx));
        let input = editor.read_with(cx, |e, _| e.input.clone());
        cx.update(|window, cx| input.focus_handle(cx).focus(window, cx));
        cx.simulate_input("tm");
        cx.update(|_, cx| {
            let text = "node_modules/\r\n*.log Thumbs.db;\t\"Program Files/\"\n@code, @gibtsnicht\n";
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.to_string()));
        });
        cx.dispatch_action(gpui_kit::component::input::Paste);
        cx.run_until_parked();
        editor.read_with(cx, |e, cx| {
            let ex = e.exclusions();
            assert_eq!(ex.folders, ["node_modules", "Program Files"], "{ex:?}");
            assert!(ex.extensions.iter().any(|x| x == "log") && ex.extensions.iter().any(|x| x == "rs"), "{ex:?}");
            assert_eq!(ex.files, ["Thumbs.db"]);
            assert_eq!(e.saved.chips.len(), 5, "no chip for an unknown group");
            assert_eq!(e.input.read(cx).value(), "tm", "what is being typed stays");
        });
    }

    /// A suggestion taken with Tab in the field becomes a chip; a group
    /// by its short code too, and an earlier long code still counts.
    #[gpui_kit::test]
    fn suggestions_and_codes(cx: &mut TestAppContext) {
        use gpui_kit::Focusable as _;
        cx.update(gpui_kit::init);
        let (editor, cx) = cx.add_window_view(|window, cx| ExclusionEditor::with(Saved::default(), window, cx));
        cx.run_until_parked();
        editor.update_in(cx, |e, window, cx| {
            e.input.update(cx, |i, cx| i.set_value("@img; @music", window, cx));
            e.commit(window, cx);
        });
        editor.read_with(cx, |e, _| {
            assert!(e.exclusions().excludes("foto.png", false, 10) && e.exclusions().excludes("lied.mp3", false, 10));
        });

        let input = editor.read_with(cx, |e, _| e.input.clone());
        cx.update(|window, cx| input.focus_handle(cx).focus(window, cx));
        cx.simulate_input("node");
        cx.run_until_parked();
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        editor.read_with(cx, |e, cx| {
            assert!(e.exclusions().folders.iter().any(|f| f == "node_modules"), "{:?}", e.exclusions());
            assert_eq!(e.input.read(cx).value(), "");
        });
    }
}
