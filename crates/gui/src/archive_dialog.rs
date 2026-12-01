//! "Als Archiv packen": the form shown in a dialog, and the running jobs.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::*;
use platzwart_archive::{ArchiveSpec, Format, Progress};
use platzwart_core::format;
use platzwart_core::search::Exclusions;

use crate::model;

const FORMATS: [(Format, &str); 4] =
    [(Format::Zip, "ZIP"), (Format::SevenZ, "7z"), (Format::TarGz, "tar.gz"), (Format::TarZst, "tar.zst")];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Strength {
    Store,
    Fast,
    Normal,
    Max,
}

const STRENGTHS: [(Strength, &str); 4] =
    [(Strength::Store, "Keine"), (Strength::Fast, "Schnell"), (Strength::Normal, "Normal"), (Strength::Max, "Maximal")];

impl Strength {
    fn level(self, format: Format) -> u32 {
        let range = format.level_range();
        let (lo, hi) = (*range.start(), *range.end());
        match self {
            Strength::Store => lo,
            Strength::Fast => (lo + 1).min(hi),
            Strength::Normal => format.default_level(),
            Strength::Max => hi,
        }
    }
}

/// The form's state; rendered inside the dialog.
pub struct ArchiveForm {
    entries: Vec<PathBuf>,
    total_size: u64,
    output: Entity<InputState>,
    base: Entity<InputState>,
    extensions: Entity<InputState>,
    names: Entity<InputState>,
    min_size: Entity<InputState>,
    max_size: Entity<InputState>,
    format: Format,
    strength: Strength,
    error: Option<SharedString>,
}

impl ArchiveForm {
    /// `exclusions`: what the views currently hide, prefilled so it stays out
    /// of the archive too.
    pub fn new(
        entries: Vec<PathBuf>,
        total_size: u64,
        exclusions: &Exclusions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let base = platzwart_archive::common_base(&entries).unwrap_or_default();
        let name = match entries.as_slice() {
            [single] => single.file_stem().map(|s| s.to_string_lossy().into_owned()),
            _ => base.file_name().map(|s| s.to_string_lossy().into_owned()),
        }
        .unwrap_or_else(|| "Archiv".into());
        let format = Format::Zip;
        let output = base.join(format!("{name}.{}", format.extension()));
        let input = |value: String, placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value))
        };
        Self {
            output: input(output.display().to_string(), "Zieldatei", window, cx),
            base: input(base.display().to_string(), "Basisordner", window, cx),
            extensions: input(exclusions.extensions.join(", "), "z. B. tmp, log", window, cx),
            names: input(exclusions.names.join(", "), "z. B. node_modules, .git", window, cx),
            min_size: input(exclusions.min_size.map(format::bytes).unwrap_or_default(), "z. B. 1 KB", window, cx),
            max_size: input(exclusions.max_size.map(format::bytes).unwrap_or_default(), "z. B. 500 MB", window, cx),
            entries,
            total_size,
            format,
            strength: Strength::Normal,
            error: None,
        }
    }

    fn set_format(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        // Swap the extension of the target file along with the format.
        let output = self.output.read(cx).value().to_string();
        let stem = FORMATS
            .iter()
            .map(|(f, _)| format!(".{}", f.extension()))
            .find_map(|ext| output.strip_suffix(&ext).map(str::to_string))
            .unwrap_or(output);
        let new = format!("{stem}.{}", format.extension());
        self.output.update(cx, |i, cx| i.set_value(new, window, cx));
        self.format = format;
        cx.notify();
    }

    /// The archive spec and exclusions, or why they are not valid.
    pub fn spec(&self, cx: &App) -> Result<(ArchiveSpec, Exclusions), String> {
        let output = PathBuf::from(self.output.read(cx).value().trim());
        let base = PathBuf::from(self.base.read(cx).value().trim());
        if output.as_os_str().is_empty() || output.parent().is_none_or(|p| !p.is_dir()) {
            return Err("Der Zielordner existiert nicht.".into());
        }
        if output.exists() {
            return Err("Die Zieldatei existiert bereits.".into());
        }
        if !base.is_dir() || !self.entries.iter().all(|e| e.starts_with(&base)) {
            return Err("Alle Elemente müssen im Basisordner liegen.".into());
        }
        let value = |e: &Entity<InputState>| e.read(cx).value().to_string();
        let exclusions = Exclusions {
            extensions: Exclusions::parse_extensions(&value(&self.extensions)),
            names: Exclusions::parse_names(&value(&self.names)),
            min_size: model::parse_size(&value(&self.min_size)),
            max_size: model::parse_size(&value(&self.max_size)),
        };
        let spec = ArchiveSpec {
            output,
            format: self.format,
            level: self.strength.level(self.format),
            base,
            entries: self.entries.clone(),
        };
        Ok((spec, exclusions))
    }

    pub fn set_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.error = Some(error.into());
        cx.notify();
    }
}

impl Render for ArchiveForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let label = |text: &'static str| div().text_xs().text_color(theme.muted_foreground).child(text);
        let summary = match self.entries.as_slice() {
            [single] => format!("{} ({})", single.display(), format::bytes(self.total_size)),
            entries => format!("{} Elemente ({})", entries.len(), format::bytes(self.total_size)),
        };

        v_flex()
            .gap_3()
            .child(div().text_sm().child(summary))
            .child(v_flex().gap_1().child(label("Format")).child(h_flex().gap_1().children(FORMATS.iter().map(|&(format, name)| {
                Button::new(name)
                    .small()
                    .label(name)
                    .selected(self.format == format)
                    .on_click(cx.listener(move |this, _, window, cx| this.set_format(format, window, cx)))
            }))))
            .child(v_flex().gap_1().child(label("Kompression")).child(h_flex().gap_1().children(STRENGTHS.iter().map(
                |&(strength, name)| {
                    Button::new(name)
                        .small()
                        .label(name)
                        .selected(self.strength == strength)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.strength = strength;
                            cx.notify();
                        }))
                },
            ))))
            .child(v_flex().gap_1().child(label("Zieldatei")).child(Input::new(&self.output).small()))
            .child(v_flex().gap_1().child(label("Pfade im Archiv relativ zu")).child(Input::new(&self.base).small()))
            .child(
                h_flex()
                    .gap_2()
                    .child(v_flex().flex_1().gap_1().child(label("Endungen ausschließen")).child(Input::new(&self.extensions).small()))
                    .child(v_flex().flex_1().gap_1().child(label("Namen ausschließen")).child(Input::new(&self.names).small()))
                    .child(v_flex().w(px(100.)).gap_1().child(label("Mindestgröße")).child(Input::new(&self.min_size).small()))
                    .child(v_flex().w(px(100.)).gap_1().child(label("Höchstgröße")).child(Input::new(&self.max_size).small())),
            )
            .children(self.error.clone().map(|e| div().text_sm().text_color(theme.danger).child(e)))
    }
}

/// A running archive job, shown in the status bar.
pub struct ArchiveJob {
    pub output: PathBuf,
    pub progress: Arc<Progress>,
    pub _task: Task<()>,
}

impl ArchiveJob {
    pub fn status(&self) -> String {
        let p = &self.progress;
        let (done, total) = (p.bytes_done(), p.total_bytes().max(1));
        format!(
            "Packe {}: {} % ({} / {} Dateien)",
            self.output.file_name().map(|n| n.to_string_lossy()).unwrap_or_default(),
            done * 100 / total,
            format::count(p.files_done()),
            format::count(p.total_files()),
        )
    }
}

/// The filter the archive crate calls per entry.
pub fn exclusion_filter(exclusions: Exclusions) -> Box<platzwart_archive::Filter> {
    Box::new(move |path: &Path, metadata: &std::fs::Metadata| {
        let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
        !exclusions.excludes(&name, metadata.is_dir(), metadata.len())
    })
}
