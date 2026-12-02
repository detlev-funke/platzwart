//! "Compress to archive…": the form shown in a dialog, and the running jobs.
//! What goes in is filtered before, in the main window: the exclusions
//! active there (with the file size range) apply to the archive too.
//!
//! The archive can be encrypted with GnuPG: with a password, or for keys
//! (whoever holds one of their secret keys opens it). It is then saved as
//! `….gpg`; the unencrypted archive is removed once that worked.

use std::collections::HashSet;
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
            totals: (0, 0),
        };
        form.recount();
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
    use std::cell::RefCell;
    use std::rc::Rc;

    /// Passwords must match and be long enough; keys must be chosen.
    #[gpui_kit::test]
    fn encryption_is_checked(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(format!("platzwart-archive-form-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "Hallo").unwrap();
        let tree = Rc::new(RefCell::new(FsTree::new([(dir.as_path(), "Test")])));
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
