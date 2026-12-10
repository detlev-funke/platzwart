//! "Compress to archive…": the form shown in a dialog, and the running jobs.
//! What goes in is filtered before, in the main window: the exclusions
//! active there (with the file size range) apply to the archive too.
//!
//! The archive can be encrypted with GnuPG: with a password, or for keys
//! (whoever holds one of their secret keys opens it). It is then saved as
//! `….gpg`; the unencrypted archive is removed once that worked.

use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Disableable as _, Icon};
use platzwart_archive::gpg::{Encryption, Key};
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

/// What a button beside the destination file puts into its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stamp {
    /// Today, as 2026-12-05.
    Date,
    /// The time, as 1523 for 15:23.
    Time,
    /// The number after the highest one already in the destination folder
    /// at that place in the name; 1 if there is none.
    Counter,
}

const STAMPS: [(Stamp, IconName); 3] =
    [(Stamp::Date, IconName::CalendarDays), (Stamp::Time, IconName::Clock), (Stamp::Counter, IconName::Hash)];

impl Stamp {
    fn tooltip(self, now: chrono::NaiveDateTime) -> String {
        match self {
            Stamp::Date => tr!("Insert today's date: {date}", date = Stamp::Date.text(now)),
            Stamp::Time => tr!("Insert the time: {time}", time = Stamp::Time.text(now)),
            Stamp::Counter => tr!("Insert the next number not taken in the destination folder").into(),
        }
    }

    /// The date or time; the counter depends on the folder (see `stamped`).
    fn text(self, now: chrono::NaiveDateTime) -> String {
        now.format(if self == Stamp::Time { "%H%M" } else { "%Y-%m-%d" }).to_string()
    }
}

/// `text` without `suffix`, letters' case aside (Windows' file names).
fn strip_suffix_ignoring_case<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let at = text.len().checked_sub(suffix.len())?;
    (text.is_char_boundary(at) && text[at..].eq_ignore_ascii_case(suffix)).then(|| &text[..at])
}

/// The file name `name` without an archive's extension (a `.gpg` behind
/// it too), if it has one.
fn archive_stem(name: &str) -> Option<&str> {
    let name = strip_suffix_ignoring_case(name, ".gpg").unwrap_or(name);
    FORMATS.iter().find_map(|(format, _)| strip_suffix_ignoring_case(name, &format!(".{}", format.extension())))
}

/// Where the file's name stands in the destination `output` (a path):
/// after its folder, before the archive's extension.
fn name_span(output: &str) -> Range<usize> {
    let start = output.rfind(std::path::is_separator).map_or(0, |ix| ix + 1);
    let end = archive_stem(&output[start..]).map_or(output.len(), |stem| start + stem.len());
    start..end
}

/// What a button puts into the destination `output`: the range it replaces
/// – the selection or the caret `at` where that lies in the file's name,
/// else the name's end – and the text, set off with "-" from letters and
/// digits beside it. `existing`: the file names in the destination folder,
/// for the counter.
fn stamped(output: &str, at: Range<usize>, stamp: Stamp, now: chrono::NaiveDateTime, existing: &[String]) -> (Range<usize>, String) {
    let name = name_span(output);
    let at = if name.start <= at.start && at.end <= name.end && at.start <= at.end { at } else { name.end..name.end };
    let joins = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let before = if joins(output[name.start..at.start].chars().next_back()) { "-" } else { "" };
    let after = if joins(output[at.end..name.end].chars().next()) { "-" } else { "" };
    let value = match stamp {
        Stamp::Counter => {
            let (head, tail) = (&output[name.start..at.start], &output[at.end..name.end]);
            next_number(&format!("{head}{before}"), &format!("{after}{tail}"), existing).to_string()
        }
        _ => stamp.text(now),
    };
    (at, format!("{before}{value}{after}"))
}

/// The number after the highest among the archives named `prefix`, a
/// number, `suffix` (in any format, sealed or not); 1 if there is none.
fn next_number(prefix: &str, suffix: &str, existing: &[String]) -> u64 {
    let (prefix, suffix) = (prefix.to_lowercase(), suffix.to_lowercase());
    existing
        .iter()
        .filter_map(|file| {
            let stem = archive_stem(file)?.to_lowercase();
            let number = stem.strip_prefix(&prefix)?.strip_suffix(&suffix)?;
            if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            number.parse::<u64>().ok()
        })
        .max()
        .map_or(1, |n| n.saturating_add(1))
}

/// The names of the files in `folder` (none if it cannot be read).
fn file_names(folder: &Path) -> Vec<String> {
    std::fs::read_dir(folder)
        .map(|entries| entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default()
}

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lock {
    None,
    Password,
    Keys,
}

/// The form's state; rendered inside the dialog.
pub struct ArchiveForm {
    lock: Lock,
    password: Entity<InputState>,
    repeat: Entity<InputState>,
    /// The keys of the key ring that can encrypt.
    keys: Vec<Key>,
    /// Fingerprints of the keys chosen.
    chosen: HashSet<String>,
    _keys: Option<Task<()>>,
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
    totals: Option<(u64, u64)>,
    /// The thread counting them.
    _counting: Option<Task<()>>,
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
        let masked = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).masked(true))
        };
        let mut form = Self {
            lock: Lock::None,
            password: masked(tr!("Password"), window, cx),
            repeat: masked(tr!("Repeat the password"), window, cx),
            keys: Vec::new(),
            chosen: HashSet::new(),
            _keys: None,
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
            totals: None,
            _counting: None,
        };
        form.recount(cx);
        form.reload_keys(cx);
        form
    }

    /// Reads the keys that can encrypt (after the key manager changed them too).
    pub fn reload_keys(&mut self, cx: &mut Context<Self>) {
        // Tests never read the real key ring.
        let Some(gpg) = crate::crypto::gpg().filter(|_| !cfg!(test)) else { return };
        let read = cx.background_executor().spawn(async move { gpg.keys() });
        self._keys = Some(cx.spawn(async move |this, cx| {
            let keys = read.await.unwrap_or_default();
            this.update(cx, |this, cx| {
                this.keys = keys.into_iter().filter(|k| k.can_encrypt).collect();
                let present: HashSet<String> = this.keys.iter().map(|k| k.fingerprint.clone()).collect();
                this.chosen.retain(|f| present.contains(f));
                cx.notify();
            })
            .ok();
        }));
    }

    fn manage_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = cx.entity().downgrade();
        crate::crypto::open_key_manager(
            window,
            cx,
            Rc::new(move |cx| {
                form.update(cx, |form, cx| form.reload_keys(cx)).ok();
            }),
        );
    }

    /// How the archive is to be encrypted, or why that cannot be.
    fn encryption(&self, cx: &App) -> Result<Option<Encryption>, String> {
        match self.lock {
            Lock::None => Ok(None),
            Lock::Password => {
                let (password, repeat) = (self.password.read(cx).value().to_string(), self.repeat.read(cx).value().to_string());
                if password.chars().count() < 8 {
                    Err(tr!("The password needs at least 8 characters.").into())
                } else if password != repeat {
                    Err(tr!("The passwords differ.").into())
                } else {
                    Ok(Some(Encryption::Password(password)))
                }
            }
            Lock::Keys if self.chosen.is_empty() => Err(tr!("Choose at least one key.").into()),
            Lock::Keys => Ok(Some(Encryption::Keys(self.chosen.iter().cloned().collect()))),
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

    /// A button beside the destination file: `stamp` into the file's name
    /// (undone with Ctrl+Z), the caret behind it.
    fn put_stamp(&mut self, stamp: Stamp, window: &mut Window, cx: &mut Context<Self>) {
        let (output, at) = {
            let input = self.output.read(cx);
            (input.value().to_string(), input.selected_range())
        };
        let existing = match (stamp, Path::new(output.trim()).parent()) {
            (Stamp::Counter, Some(folder)) => file_names(folder),
            _ => Vec::new(),
        };
        let (range, text) = stamped(&output, at, stamp, chrono::Local::now().naive_local(), &existing);
        self.output.update(cx, |input, cx| {
            input.set_selected_range(range, cx);
            input.replace(text, window, cx);
        });
        window.focus(&self.output.focus_handle(cx), cx);
    }

    /// The archive spec, exclusions and encryption, or why they are not valid.
    pub fn spec(&self, cx: &App) -> Result<(ArchiveSpec, Exclusions, Option<Encryption>), String> {
        let output = PathBuf::from(self.output.read(cx).value().trim());
        let base = PathBuf::from(self.base.read(cx).value().trim());
        if output.as_os_str().is_empty() || output.parent().is_none_or(|p| !p.is_dir()) {
            return Err(tr!("The destination folder does not exist.").into());
        }
        if output.exists() {
            return Err(tr!("The destination file already exists.").into());
        }
        let encryption = self.encryption(cx)?;
        if encryption.is_some() && sealed_path(&output).exists() {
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
        Ok((spec, exclusions, encryption))
    }

    /// Counts what the archive will hold: the selection without what the
    /// exclusions leave out (as far as it is scanned) – on a thread, it goes
    /// through all of it; told once counted.
    fn recount(&mut self, cx: &mut Context<Self>) {
        let (matcher, tree, nodes) = (self.exclusions.matcher(), self.tree.handle(), self.nodes.clone());
        let work = cx.background_executor().spawn(async move {
            let tree = tree.view();
            let (mut files, mut bytes) = (0u64, 0u64);
            let mut stack = nodes;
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
            (files, bytes)
        });
        self._counting = Some(cx.spawn(async move |this, cx| {
            let totals = work.await;
            this.update(cx, |this, cx| {
                this.totals = Some(totals);
                cx.notify();
            })
            .ok();
        }));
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
            .children(self.totals.map(|(files, bytes)| {
                div().text_sm().text_color(theme.primary).child(trn!(
                    files,
                    "Goes into the archive: {n} file, {size}",
                    "Goes into the archive: {n} files, {size}",
                    size = format::bytes(bytes),
                ))
            }))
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
            // The buttons for the name right beside the field's label.
            .child(
                v_flex()
                    .gap_1()
                    .child({
                        let now = chrono::Local::now().naive_local();
                        let title = label(tr!("Destination file")).debug_selector(|| "destination-label".into());
                        h_flex().gap_1().items_center().child(title).children(
                            STAMPS.iter().enumerate().map(|(ix, &(stamp, icon))| {
                                div().debug_selector(move || format!("stamp-{ix}")).child(
                                    Button::new(("stamp", ix))
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::new(icon))
                                        .tooltip(stamp.tooltip(now))
                                        .on_click(cx.listener(move |this, _, window, cx| this.put_stamp(stamp, window, cx))),
                                )
                            }),
                        )
                    })
                    .child(div().debug_selector(|| "destination".into()).child(Input::new(&self.output).small())),
            )
            .child(v_flex().gap_1().child(label(tr!("Paths in the archive relative to"))).child(Input::new(&self.base).small()))
            .child(self.render_encryption(cx))
            .when(!self.exclusions.is_empty(), |this| {
                this.child(div().text_xs().text_color(theme.muted_foreground).child(tr!(
                    "The exclusions active in the main window apply (also the file size)."
                )))
            })
            .children(self.error.clone().map(|e| div().text_sm().text_color(theme.danger).child(e)))
    }
}

impl ArchiveForm {
    fn render_encryption(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let available = crate::crypto::gpg().is_some();
        let choice = |id: &'static str, label: &'static str, lock: Lock, cx: &mut Context<Self>| {
            Button::new(id)
                .small()
                .label(label)
                .selected(self.lock == lock)
                .disabled(lock != Lock::None && !available)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.lock = lock;
                    if lock == Lock::Password {
                        window.focus(&this.password.focus_handle(cx), cx);
                    }
                    cx.notify();
                }))
        };
        let output = PathBuf::from(self.output.read(cx).value().trim());
        let sealed = sealed_path(&output).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let keys: Vec<AnyElement> = self
            .keys
            .iter()
            .enumerate()
            .map(|(ix, key)| {
                let fingerprint = key.fingerprint.clone();
                let label = format!("{} · {}{}", key.name(), key.short_id(), if key.secret { format!(" · {}", tr!("yours")) } else { String::new() });
                Checkbox::new(("archive-key", ix))
                    .label(label)
                    .checked(self.chosen.contains(&key.fingerprint))
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        if *checked {
                            this.chosen.insert(fingerprint.clone());
                        } else {
                            this.chosen.remove(&fingerprint);
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        let no_keys = keys.is_empty();
        v_flex()
            .gap_1()
            .child(div().text_xs().text_color(muted).child(tr!("Encryption")))
            .child(
                h_flex()
                    .gap_1()
                    .child(choice("lock-none", tr!("None"), Lock::None, cx))
                    .child(choice("lock-password", tr!("Password"), Lock::Password, cx))
                    .child(choice("lock-keys", tr!("GnuPG keys"), Lock::Keys, cx)),
            )
            .when(!available, |this| {
                this.child(div().text_xs().text_color(muted).child(tr!(
                    "GnuPG is not installed. Install Gpg4win (gpg4win.org) – or GnuPG from Homebrew on a Mac – to encrypt with keys."
                )))
            })
            .when(self.lock == Lock::Password, |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().child(Input::new(&self.password).small()))
                        .child(div().flex_1().child(Input::new(&self.repeat).small())),
                )
            })
            .when(self.lock == Lock::Keys, |this| {
                this.child(
                    v_flex()
                        .gap_1()
                        .when(no_keys, |this| {
                            this.child(div().text_xs().text_color(muted).child(tr!(
                                "No keys yet: create one, or import the key of whoever the archive is for."
                            )))
                        })
                        .children(keys)
                        .child(
                            h_flex().child(
                                Button::new("archive-manage-keys")
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(IconName::KeyRound))
                                    .label(tr!("Manage keys …"))
                                    .on_click(cx.listener(|this, _, window, cx| this.manage_keys(window, cx))),
                            ),
                        ),
                )
            })
            .when(self.lock != Lock::None, |this| {
                this.child(div().text_xs().text_color(muted).child(tr!(
                    "Saved as {name}: opens with GnuPG (Gpg4win, Kleopatra) – or here with “Decrypt” in the context menu.",
                    name = sealed
                )))
            })
    }
}

/// Packs the archive (blocking); with `encryption`, seals it into `….gpg`
/// and removes the plain archive once that worked. The second part tells
/// how sealing went (`None`: not asked for).
pub fn pack(
    spec: &ArchiveSpec,
    exclusions: Exclusions,
    encryption: Option<(Encryption, &platzwart_archive::gpg::Gpg)>,
    progress: &Progress,
) -> (Result<platzwart_archive::Summary, platzwart_archive::ArchiveError>, Option<Result<PathBuf, String>>) {
    let filter = exclusion_filter(exclusions);
    let created = platzwart_archive::create(spec, Some(&*filter), progress);
    let sealed = match (&created, encryption) {
        (Ok(_), Some((encryption, gpg))) => {
            let sealed = sealed_path(&spec.output);
            Some(match gpg.encrypt(&spec.output, &sealed, &encryption) {
                Ok(()) => std::fs::remove_file(&spec.output).map(|()| sealed).map_err(|e| e.to_string()),
                Err(err) => {
                    let _ = std::fs::remove_file(&sealed);
                    Err(err.to_string())
                }
            })
        }
        _ => None,
    };
    (created, sealed)
}

/// The encrypted archive's name: `….gpg` next to it.
pub fn sealed_path(archive: &Path) -> PathBuf {
    let mut name = archive.as_os_str().to_os_string();
    name.push(".gpg");
    PathBuf::from(name)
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

#[cfg(test)]
mod tests {
    use super::{ArchiveForm, Lock, pack, sealed_path};
    use gpui_kit::TestAppContext;
    use platzwart_archive::gpg::{Encryption, Gpg};
    use platzwart_archive::{ArchiveSpec, Format, Progress};
    use platzwart_core::FsTree;
    use platzwart_core::search::Exclusions;

    /// What goes into the archive is counted on a thread – it goes through
    /// all that is selected –, shown once counted.
    #[gpui_kit::test]
    fn what_goes_in_is_counted_on_a_thread(cx: &mut TestAppContext) {
        use gpui_kit::AppContext as _;
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(format!("platzwart-archive-count-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("ordner")).unwrap();
        std::fs::write(dir.join("a.txt"), "Hallo").unwrap();
        std::fs::write(dir.join("ordner").join("b.txt"), "abc").unwrap();
        let scanned = platzwart_core::scan(&dir).unwrap();
        let nodes = vec![scanned.find_path(&dir.join("a.txt")).unwrap(), scanned.find_path(&dir.join("ordner")).unwrap()];
        let tree = crate::model::SharedTree::new(scanned, platzwart_core::ALL);
        let cx = cx.add_empty_window();
        let entries = vec![dir.join("a.txt"), dir.join("ordner")];
        let form = cx.update(|window, cx| {
            cx.new(|cx| ArchiveForm::new(entries, 8, &Exclusions::default(), tree.clone(), nodes, window, cx))
        });
        assert_eq!(form.read_with(cx, |f, _| f.totals), None, "not yet");
        cx.run_until_parked();
        assert_eq!(form.read_with(cx, |f, _| f.totals), Some((2, 8)));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Passwords must match and be long enough; keys must be chosen.
    #[gpui_kit::test]
    fn encryption_is_checked(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(format!("platzwart-archive-form-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "Hallo").unwrap();
        let tree = crate::model::SharedTree::new(FsTree::new([(dir.as_path(), "Test")]), platzwart_core::ALL);
        let (form, cx) = cx.add_window_view(|window, cx| {
            ArchiveForm::new(vec![dir.join("a.txt")], 5, &Exclusions::default(), tree.clone(), Vec::new(), window, cx)
        });
        let check = |cx: &mut gpui_kit::VisualTestContext| form.read_with(cx, |f, cx| f.spec(cx).map(|(_, _, e)| e));
        assert_eq!(check(cx), Ok(None));
        form.update_in(cx, |f, window, cx| {
            f.lock = Lock::Password;
            f.password.update(cx, |i, cx| i.set_value("geheim123", window, cx));
            f.repeat.update(cx, |i, cx| i.set_value("geheim124", window, cx));
        });
        assert!(check(cx).is_err());
        form.update_in(cx, |f, window, cx| f.repeat.update(cx, |i, cx| i.set_value("geheim123", window, cx)));
        assert_eq!(check(cx), Ok(Some(Encryption::Password("geheim123".into()))));
        form.update(cx, |f, _| f.lock = Lock::Keys);
        assert!(check(cx).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Packed and sealed with the installed gpg (a key ring of its own): only
    /// the `.gpg` stays, and it opens to the archive again.
    #[test]
    fn packs_and_seals() {
        let Some(found) = Gpg::find() else {
            eprintln!("no gpg installed – skipped");
            return;
        };
        let dir = tempfile_dir();
        let home = dir.join("gnupg");
        std::fs::create_dir_all(&home).unwrap();
        let gpg = Gpg::with_home(found.program().to_path_buf(), home.clone());
        let source = dir.join("Projekt");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("notiz.txt"), "streng geheim").unwrap();
        let spec = ArchiveSpec {
            output: dir.join("Projekt.zip"),
            format: Format::Zip,
            level: Format::Zip.default_level(),
            base: dir.clone(),
            entries: vec![source.clone()],
        };
        let (created, sealed) =
            pack(&spec, Exclusions::default(), Some((Encryption::Password("Kennwort!".into()), &gpg)), &Progress::new());
        assert!(created.is_ok());
        assert_eq!(sealed, Some(Ok(sealed_path(&spec.output))));
        assert!(!spec.output.exists(), "the plain archive is gone");
        gpg.decrypt(&sealed_path(&spec.output), &spec.output, "Kennwort!").unwrap();
        let extracted = dir.join("ausgepackt");
        platzwart_archive::extract(&spec.output, &extracted, &Progress::new()).unwrap();
        assert_eq!(std::fs::read_to_string(extracted.join("Projekt/notiz.txt")).unwrap(), "streng geheim");

        gpg.stop_agent();
        std::fs::remove_dir_all(&dir).ok();
    }

    fn tempfile_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("platzwart-pack-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}

#[cfg(test)]
mod stamp_tests {
    use super::{ArchiveForm, Stamp, stamped};
    use gpui_kit::{Modifiers, TestAppContext, VisualTestContext};
    use platzwart_core::FsTree;
    use platzwart_core::search::Exclusions;
    use std::ops::Range;

    fn now() -> chrono::NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, 12, 5).unwrap().and_hms_opt(9, 7, 0).unwrap()
    }

    /// `output` after the button `stamp`, the caret or selection at `at`.
    /// A Windows path is taken as this system writes it – "\" divides on
    /// Windows alone, "/" everywhere; one byte too, so the offsets stay –
    /// and the result told back the same way (nothing stamped holds "/").
    fn after(output: &str, at: Range<usize>, stamp: Stamp, existing: &[&str]) -> String {
        let windows_path = !cfg!(windows) && output.contains('\\');
        let output = if windows_path { output.replace('\\', "/") } else { output.to_string() };
        let existing: Vec<String> = existing.iter().map(|s| s.to_string()).collect();
        let (range, text) = stamped(&output, at, stamp, now(), &existing);
        let result = format!("{}{text}{}", &output[..range.start], &output[range.end..]);
        if windows_path { result.replace('/', "\\") } else { result }
    }

    /// Date and time go to the end of the name, before the extension, set
    /// off with "-"; where the caret is in the name, there – over what is
    /// selected; a caret in the folder or behind the extension counts as
    /// the name's end.
    #[test]
    fn date_and_time_in_the_name() {
        let out = r"C:\Daten\Projekt.zip";
        let end = out.len();
        assert_eq!(after(out, end..end, Stamp::Date, &[]), r"C:\Daten\Projekt-2026-12-05.zip");
        assert_eq!(after(out, end..end, Stamp::Time, &[]), r"C:\Daten\Projekt-0907.zip");
        assert_eq!(after(out, 3..3, Stamp::Date, &[]), r"C:\Daten\Projekt-2026-12-05.zip", "the caret in the folder");
        assert_eq!(after(out, 9..9, Stamp::Date, &[]), r"C:\Daten\2026-12-05-Projekt.zip", "the caret before the name");
        assert_eq!(after(out, 12..12, Stamp::Time, &[]), r"C:\Daten\Pro-0907-jekt.zip", "the caret inside it");
        assert_eq!(after(out, 9..16, Stamp::Date, &[]), r"C:\Daten\2026-12-05.zip", "over the selected name");
        assert_eq!(after("/home/me/Fotos-.tar.zst", 23..23, Stamp::Date, &[]), "/home/me/Fotos-2026-12-05.tar.zst", "a dash there already");
        assert_eq!(after(r"C:\Daten\Projekt", 16..16, Stamp::Time, &[]), r"C:\Daten\Projekt-0907", "no extension");
        assert_eq!(after(r"C:\Daten\Ärger.ZIP", 18..18, Stamp::Date, &[]), r"C:\Daten\Ärger-2026-12-05.ZIP", "in capitals");
    }

    /// The counter looks at the destination folder: the number after the
    /// highest at that place in the name, in any format, sealed too; 1 if
    /// there is none.
    #[test]
    fn the_counter_takes_the_next_free_number() {
        let out = r"C:\Daten\Projekt.zip";
        let end = out.len();
        assert_eq!(after(out, end..end, Stamp::Counter, &[]), r"C:\Daten\Projekt-1.zip");
        let existing = ["Projekt-1.zip", "projekt-3.7Z.gpg", "Projekt-2.tar.gz", "Projekt-x.zip", "Projekt-9.txt", "Projekt-2026-12-05.zip"];
        assert_eq!(after(out, end..end, Stamp::Counter, &existing), r"C:\Daten\Projekt-4.zip");
        // Beside a date: counted where the caret is.
        let dated = r"C:\Daten\Projekt-2026-12-05.zip";
        let existing = ["Projekt-2026-12-05-1.zip", "Projekt-2026-12-05-2.zip", "Projekt-7.zip"];
        assert_eq!(after(dated, dated.len()..dated.len(), Stamp::Counter, &existing), r"C:\Daten\Projekt-2026-12-05-3.zip");
        let existing = ["Projekt-5-2026-12-05.zip"];
        assert_eq!(after(dated, 17..17, Stamp::Counter, &existing), r"C:\Daten\Projekt-6-2026-12-05.zip");
    }

    /// The buttons beside the destination file put the date, the time and
    /// the next number into its name; Ctrl+Z takes it out again (drawn in
    /// a window never shown, on a folder of its own).
    #[gpui_kit::test]
    fn the_buttons_beside_the_destination(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(format!("platzwart-archive-stamps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for file in ["notiz.txt", "notiz-1.zip", "notiz-3.7z.gpg"] {
            std::fs::write(dir.join(file), "x").unwrap();
        }
        let tree = crate::model::SharedTree::new(FsTree::new([(dir.as_path(), "Test")]), platzwart_core::ALL);
        let (form, cx) = cx.add_window_view(|window, cx| {
            ArchiveForm::new(vec![dir.join("notiz.txt")], 1, &Exclusions::default(), tree.clone(), Vec::new(), window, cx)
        });
        cx.run_until_parked();
        let output = |cx: &mut VisualTestContext| form.read_with(cx, |f, cx| f.output.read(cx).value().to_string());
        let click = |ix: usize, cx: &mut VisualTestContext| {
            let button = cx.debug_bounds(format!("stamp-{ix}").leak()).expect("the button is drawn");
            cx.simulate_click(button.center(), Modifiers::none());
            cx.run_until_parked();
        };
        let plain = dir.join("notiz.zip").display().to_string();
        assert_eq!(output(cx), plain);

        // The buttons stand right beside the label, above the field.
        let title = cx.debug_bounds("destination-label").expect("the label is drawn");
        let field = cx.debug_bounds("destination").expect("the field is drawn");
        let buttons: Vec<_> = (0..3).map(|ix| cx.debug_bounds(format!("stamp-{ix}").leak()).expect("the button is drawn")).collect();
        assert!(buttons[0].left() >= title.right() && buttons[0].left() - title.right() < gpui_kit::px(12.), "{title:?} {:?}", buttons[0]);
        for pair in buttons.windows(2) {
            assert!(pair[1].left() >= pair[0].right(), "side by side: {pair:?}");
        }
        for button in &buttons {
            assert!(button.bottom() <= field.top(), "above the field: {button:?} {field:?}");
            assert!(button.center().y > title.top() && button.center().y < title.bottom(), "on the label's line: {button:?} {title:?}");
        }

        click(2, cx);
        assert_eq!(output(cx), dir.join("notiz-4.zip").display().to_string(), "after 3, sealed as 7z");
        // The text field's undo: Cmd+Z on a Mac, Ctrl+Z elsewhere.
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(output(cx), plain, "Ctrl+Z takes it out");

        // Around midnight the day may change while clicking.
        let today = || chrono::Local::now().format("%Y-%m-%d").to_string();
        let before = today();
        click(0, cx);
        let dated = output(cx);
        assert!(
            [before, today()].iter().any(|day| dated == dir.join(format!("notiz-{day}.zip")).display().to_string()),
            "{dated}"
        );
        click(1, cx);
        let timed = output(cx);
        let time = timed.strip_prefix(&dated[..dated.len() - 4]).and_then(|t| t.strip_suffix(".zip")).unwrap_or_default();
        assert!(time.len() == 5 && time.starts_with('-') && time[1..].bytes().all(|b| b.is_ascii_digit()), "{timed}");
        std::fs::remove_dir_all(&dir).ok();
    }
}
