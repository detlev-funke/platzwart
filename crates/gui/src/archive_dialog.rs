//! "Compress to archive…": the form shown in a dialog, and the running jobs.
//! What goes in is filtered before, in the main window: the exclusions
//! active there (with the file size range) apply to the archive too.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_archive::{ArchiveSpec, Format, Progress};
use platzwart_core::format;
use platzwart_core::search::Exclusions;

use crate::model::SharedTree;
use platzwart_core::NodeId;

const FORMATS: [(Format, &str); 4] =
    [(Format::Zip, "ZIP"), (Format::SevenZ, "7z"), (Format::TarGz, "tar.gz"), (Format::TarZst, "tar.zst")];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Strength {
    Store,
    Fast,
    Normal,
    Max,
}

const STRENGTHS: [Strength; 4] = [Strength::Store, Strength::Fast, Strength::Normal, Strength::Max];

impl Strength {
    fn label(self) -> &'static str {
        match self {
            Strength::Store => tr!("None"),
            Strength::Fast => tr!("Fast"),
            Strength::Normal => tr!("Normal"),
            Strength::Max => tr!("Maximum"),
        }
    }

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
    /// Those of the main window, if active there.
    exclusions: Exclusions,
    format: Format,
    strength: Strength,
    error: Option<SharedString>,
    /// For the expected totals: the selection in the scanned tree.
    tree: SharedTree,
    nodes: Vec<NodeId>,
    /// Files and bytes that go into the archive with the exclusions.
    totals: (u64, u64),
}

impl ArchiveForm {
    /// `exclusions`: what the views currently hide; it stays out of the
    /// archive too.
    pub fn new(
        entries: Vec<PathBuf>,
        total_size: u64,
        exclusions: &Exclusions,
        tree: SharedTree,
        nodes: Vec<NodeId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let base = platzwart_archive::common_base(&entries).unwrap_or_default();
        let name = match entries.as_slice() {
            [single] => single.file_stem().map(|s| s.to_string_lossy().into_owned()),
            _ => base.file_name().map(|s| s.to_string_lossy().into_owned()),
        }
        .unwrap_or_else(|| tr!("Archive").into());
        let format = Format::Zip;
        let output = base.join(format!("{name}.{}", format.extension()));
        let input = |value: String, placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value))
        };
        let mut form = Self {
            output: input(output.display().to_string(), tr!("Destination file"), window, cx),
            base: input(base.display().to_string(), tr!("Base folder"), window, cx),
            exclusions: exclusions.clone(),
            entries,
            total_size,
            format,
            strength: Strength::Normal,
            error: None,
            tree,
            nodes,
            totals: (0, 0),
        };
        form.recount();
        form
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
            return Err(tr!("The destination folder does not exist.").into());
        }
        if output.exists() {
            return Err(tr!("The destination file already exists.").into());
        }
        if !base.is_dir() || !self.entries.iter().all(|e| e.starts_with(&base)) {
            return Err(tr!("All items must be inside the base folder.").into());
        }
        let exclusions = self.exclusions.clone();
        let spec = ArchiveSpec {
            output,
            format: self.format,
            level: self.strength.level(self.format),
            base,
            entries: self.entries.clone(),
        };
        Ok((spec, exclusions))
    }

    /// Counts what the archive will hold: the selection without what the
    /// exclusions leave out (as far as it is scanned).
    fn recount(&mut self) {
        let matcher = self.exclusions.matcher();
        let tree = self.tree.borrow();
        let (mut files, mut bytes) = (0u64, 0u64);
        let mut stack = self.nodes.clone();
        while let Some(id) = stack.pop() {
            let node = tree.node(id);
            if node.removed || matcher.excludes(tree.name(id), node.is_dir(), node.size) {
                continue;
            }
            if node.is_dir() {
                stack.extend(node.children());
            } else {
                files += 1;
                bytes += node.size;
            }
        }
        self.totals = (files, bytes);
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
            entries => trn!(entries.len(), "{n} item ({size})", "{n} items ({size})", size = format::bytes(self.total_size)),
        };

        v_flex()
            .gap_3()
            .child(div().text_sm().child(summary))
            .child(div().text_sm().text_color(theme.primary).child(trn!(
                self.totals.0,
                "Goes into the archive: {n} file, {size}",
                "Goes into the archive: {n} files, {size}",
                size = format::bytes(self.totals.1),
            )))
            .child(v_flex().gap_1().child(label(tr!("Format"))).child(h_flex().gap_1().children(FORMATS.iter().map(|&(format, name)| {
                Button::new(name)
                    .small()
                    .label(name)
                    .selected(self.format == format)
                    .on_click(cx.listener(move |this, _, window, cx| this.set_format(format, window, cx)))
            }))))
            .child(v_flex().gap_1().child(label(tr!("Compression"))).child(h_flex().gap_1().children(
                STRENGTHS.iter().enumerate().map(|(ix, &strength)| {
                    Button::new(("strength", ix))
                        .small()
                        .label(strength.label())
                        .selected(self.strength == strength)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.strength = strength;
                            cx.notify();
                        }))
                }),
            )))
            .child(v_flex().gap_1().child(label(tr!("Destination file"))).child(Input::new(&self.output).small()))
            .child(v_flex().gap_1().child(label(tr!("Paths in the archive relative to"))).child(Input::new(&self.base).small()))
            .when(!self.exclusions.is_empty(), |this| {
                this.child(div().text_xs().text_color(theme.muted_foreground).child(tr!(
                    "The exclusions active in the main window apply (also the file size)."
                )))
            })
            .children(self.error.clone().map(|e| div().text_sm().text_color(theme.danger).child(e)))
    }
}

/// A running archive job (packing or unpacking), shown in the status bar.
pub struct ArchiveJob {
    /// The archive being written, or the folder being extracted into.
    pub output: PathBuf,
    /// Unpacking `output`'s archive (else packing into `output`).
    pub extracting: Option<PathBuf>,
    pub progress: Arc<Progress>,
    pub _task: Task<()>,
}

impl ArchiveJob {
    /// How far it is, 0.0 to 1.0.
    pub fn fraction(&self) -> f32 {
        let p = &self.progress;
        (p.bytes_done() as f64 / p.total_bytes().max(1) as f64).clamp(0.0, 1.0) as f32
    }

    pub fn status(&self) -> String {
        let p = &self.progress;
        let (bytes_done, total_bytes) = (p.bytes_done(), p.total_bytes().max(1));
        if let Some(archive) = &self.extracting {
            return tr!(
                "Extracting {name}: {percent}%",
                name = archive.file_name().map(|n| n.to_string_lossy()).unwrap_or_default(),
                percent = (bytes_done * 100 / total_bytes).min(99)
            );
        }
        trn!(
            p.total_files(),
            "Compressing {name}: {percent}% ({done} / {n} file)",
            "Compressing {name}: {percent}% ({done} / {n} files)",
            name = self.output.file_name().map(|n| n.to_string_lossy()).unwrap_or_default(),
            percent = bytes_done * 100 / total_bytes,
            done = format::count(p.files_done()),
        )
    }
}

/// The filter the archive crate calls per entry.
pub fn exclusion_filter(exclusions: Exclusions) -> Box<platzwart_archive::Filter> {
    let matcher = exclusions.matcher();
    Box::new(move |path: &Path, metadata: &std::fs::Metadata| {
        let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
        !matcher.excludes(&name, metadata.is_dir(), metadata.len())
    })
}
