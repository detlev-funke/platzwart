//! File and folder icons from the desktop's icon theme
//! ([`crate::icon_theme`]): what the system knows about types
//! (shared-mime-info) and the theme are read once, at the first icon;
//! icons drawn are kept.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};

use crate::icon_theme::{self, Globs, Themes};
use crate::{Icon, IconSize};

/// What the desktop says about types and icons.
struct Desktop {
    globs: Globs,
    icons: HashMap<String, String>,
    generic: HashMap<String, String>,
    themes: Themes,
    /// Icons drawn, by file and size.
    drawn: Mutex<HashMap<(PathBuf, u32), Option<Icon>>>,
}

static DESKTOP: OnceLock<Desktop> = OnceLock::new();

fn desktop() -> &'static Desktop {
    DESKTOP.get_or_init(load)
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).filter(|home| home.has_root())
}

/// `$XDG_DATA_HOME` (else `~/.local/share`), then `$XDG_DATA_DIRS` (else
/// `/usr/local/share` and `/usr/share`): the user's own first.
pub(super) fn data_dirs() -> Vec<PathBuf> {
    let env = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    let user = env("XDG_DATA_HOME").map(PathBuf::from).or_else(|| home().map(|home| home.join(".local/share")));
    let system = env("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    user.into_iter().chain(std::env::split_paths(&system)).filter(|dir| dir.has_root()).collect()
}

fn load() -> Desktop {
    let data = data_dirs();
    let read = |path: &Path| std::fs::read_to_string(path).ok();
    let mut globs = Globs::default();
    let (mut icons, mut generic) = (HashMap::new(), HashMap::new());
    for dir in &data {
        if let Some(text) = read(&dir.join("mime/globs2")) {
            globs.add(&text);
        }
        if let Some(text) = read(&dir.join("mime/icons")) {
            icon_theme::add_icon_map(&mut icons, &text);
        }
        if let Some(text) = read(&dir.join("mime/generic-icons")) {
            icon_theme::add_icon_map(&mut generic, &text);
        }
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.has_root())
        .or_else(|| home().map(|home| home.join(".config")))
        .unwrap_or_default();
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let theme = icon_theme::theme_name(&desktop, xsettings_icon_theme(), &config, &read);
    let bases: Vec<PathBuf> = home().map(|home| home.join(".icons")).into_iter().chain(data.iter().map(|dir| dir.join("icons"))).collect();
    let pixmaps = data.iter().map(|dir| dir.join("pixmaps")).collect();
    Desktop { globs, icons, generic, themes: Themes::load(&theme, &bases, pixmaps), drawn: Mutex::new(HashMap::new()) }
}

/// The icon theme the desktop's settings manager hands out over X11
/// (`Net/IconThemeName`); `None` without X11 or a settings manager.
fn xsettings_icon_theme() -> Option<String> {
    let (conn, screen) = x11rb::connect(None).ok()?;
    let atom = |name: &[u8]| conn.intern_atom(false, name).ok()?.reply().ok().map(|reply| reply.atom);
    let selection = atom(format!("_XSETTINGS_S{screen}").as_bytes())?;
    let owner = conn.get_selection_owner(selection).ok()?.reply().ok()?.owner;
    if owner == x11rb::NONE {
        return None;
    }
    let property = atom(b"_XSETTINGS_SETTINGS")?;
    let reply = conn.get_property(false, owner, property, AtomEnum::ANY, 0, 1 << 20).ok()?.reply().ok()?;
    icon_theme::xsetting(&reply.value, "Net/IconThemeName")
}

/// Pixels for a size: the views draw small icons at 16 points, so 32 keeps
/// them sharp on screens at twice the density.
fn pixels(size: IconSize) -> u32 {
    match size {
        IconSize::Small => 32,
        IconSize::Large => 64,
    }
}

impl Desktop {
    fn icon(&self, names: &[String], size: u32) -> Option<Icon> {
        let file = self.themes.find(names, size, 1)?;
        let mut drawn = self.drawn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        drawn.entry((file.clone(), size)).or_insert_with(|| icon_theme::render(&file, size)).clone()
    }

    fn for_extension(&self, ext: &str, size: u32) -> Option<Icon> {
        if ext.contains(['/', '\0']) {
            return None;
        }
        let mime = if ext.is_empty() { None } else { self.globs.of_extension(ext) };
        self.icon(&icon_theme::icon_names(mime.unwrap_or(icon_theme::UNKNOWN), &self.icons, &self.generic), size)
    }
}

pub(crate) fn icon_for_extension(ext: &str, size: IconSize) -> Option<Icon> {
    desktop().for_extension(ext, pixels(size))
}

pub(crate) fn folder_icon(size: IconSize, open: bool) -> Option<Icon> {
    let names: Vec<String> = if open { vec!["folder-open".into(), "folder".into()] } else { vec!["folder".into()] };
    desktop().icon(&names, pixels(size))
}

pub(crate) fn icon_for_path(path: &Path, size: IconSize) -> Option<Icon> {
    icon_at(path, pixels(size))
}

/// The type of the file at `path` by its name (shared-mime-info).
pub(super) fn mime_of(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let (_, ext) = name.rsplit_once('.')?;
    desktop().globs.of_extension(ext).map(str::to_owned)
}

/// The icon of the file or folder at `path` at `size` pixels: a drive's by
/// its kind, a folder's, a file's by its type.
pub(crate) fn icon_at(path: &Path, size: u32) -> Option<Icon> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.is_dir() {
        return desktop().icon(&icon_theme::folder_names(path, fs_magic(path), is_mount(path, &meta)), size);
    }
    let name = path.file_name()?.to_str()?;
    let ext = name.rsplit_once('.').map(|(_, ext)| ext).unwrap_or_default();
    desktop().for_extension(ext, size)
}

/// Another file system begins at `path` (or it is the root).
fn is_mount(path: &Path, meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    path.parent().and_then(|parent| std::fs::metadata(parent).ok()).is_none_or(|parent| parent.dev() != meta.dev())
}

/// The type of the file system `path` is on (`statfs`'s `f_type`).
fn fs_magic(path: &Path) -> Option<i64> {
    use std::os::unix::ffi::OsStrExt as _;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: a NUL-terminated path and room for one statfs, which the call
    // fills when it returns 0.
    if unsafe { libc::statfs(c_path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: filled, as the call succeeded.
    let stat = unsafe { stat.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    Some(stat.f_type as i64)
}
