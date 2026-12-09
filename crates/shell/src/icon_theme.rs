//! File icons as the freedesktop.org desktops show them: the MIME type of
//! a name from shared-mime-info's patterns (`mime/globs2`), its icon names
//! (`mime/icons`, `mime/generic-icons`, `text-x-generic` …), looked up in
//! the user's icon theme, its parents and `hicolor` as the Icon Theme
//! Specification says, drawn from PNG or SVG.
//!
//! Compiled for its tests everywhere; only the Linux backend uses it.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use image::ImageFormat;

use crate::Icon;

/// The type of a file nothing is known about.
pub(crate) const UNKNOWN: &str = "application/octet-stream";

// ---------------------------------------------------------------------------
// MIME types and their icon names
// ---------------------------------------------------------------------------

/// shared-mime-info's patterns for file names, those for an ending
/// (`*.pdf`) – lines `weight:type:pattern[:flags]` of `mime/globs2`.
#[derive(Default)]
pub(crate) struct Globs {
    /// By the ending in lower case.
    endings: HashMap<String, (u32, String)>,
    /// Patterns flagged `cs` (case matters: `*.C` is C++), as they are.
    exact: HashMap<String, (u32, String)>,
}

impl Globs {
    /// Takes a `globs2` file in; on equal weight, what came first stays
    /// (the user's own files are read first).
    pub(crate) fn add(&mut self, text: &str) {
        for line in text.lines().filter(|line| !line.starts_with('#')) {
            let mut parts = line.splitn(4, ':');
            let (Some(weight), Some(mime), Some(pattern)) = (parts.next(), parts.next(), parts.next()) else { continue };
            let (Ok(weight), Some(ending)) = (weight.parse::<u32>(), pattern.strip_prefix("*.")) else { continue };
            if ending.is_empty() || ending.contains(['*', '?', '[']) {
                continue;
            }
            let exact = parts.next().is_some_and(|flags| flags.split(',').any(|flag| flag == "cs"));
            let (map, key) = if exact { (&mut self.exact, ending.to_string()) } else { (&mut self.endings, ending.to_lowercase()) };
            if map.get(&key).is_none_or(|(known, _)| weight > *known) {
                map.insert(key, (weight, mime.to_string()));
            }
        }
    }

    /// The type of files ending in `.ext` (with or without the dot).
    pub(crate) fn of_extension(&self, ext: &str) -> Option<&str> {
        let ext = ext.trim_start_matches('.');
        self.exact.get(ext).or_else(|| self.endings.get(&ext.to_lowercase())).map(|(_, mime)| mime.as_str())
    }
}

/// Takes lines `type:icon` in (`mime/icons`, `mime/generic-icons`); what
/// came first stays.
pub(crate) fn add_icon_map(map: &mut HashMap<String, String>, text: &str) {
    for (mime, icon) in text.lines().filter_map(|line| line.split_once(':')) {
        map.entry(mime.to_string()).or_insert_with(|| icon.to_string());
    }
}

/// The icon names for `mime`, the most fitting first: the one named for
/// it, the type itself (`application-pdf`), its generic icon, the generic
/// one of its kind (`image-x-generic`), a plain page.
pub(crate) fn icon_names(mime: &str, icons: &HashMap<String, String>, generic: &HashMap<String, String>) -> Vec<String> {
    let mut names = Vec::new();
    let mut push = |name: String| {
        if !names.contains(&name) {
            names.push(name);
        }
    };
    if let Some(icon) = icons.get(mime) {
        push(icon.clone());
    }
    push(mime.replace('/', "-"));
    if let Some(icon) = generic.get(mime) {
        push(icon.clone());
    }
    if let Some((kind, _)) = mime.split_once('/') {
        push(format!("{kind}-x-generic"));
    }
    push("text-x-generic".to_string());
    names
}

// ---------------------------------------------------------------------------
// Which theme
// ---------------------------------------------------------------------------

/// The values of an INI file (desktop-entry syntax) by section and key;
/// translated keys (`Name[de]`) are left out.
fn ini(text: &str) -> HashMap<String, HashMap<String, String>> {
    let mut sections: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut current = String::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
            current = name.to_string();
        } else if let Some((key, value)) = line.split_once('=')
            && !key.contains('[')
        {
            sections.entry(current.clone()).or_default().insert(key.trim().to_string(), value.trim().to_string());
        }
    }
    sections
}

/// The value of the string setting `name` in an XSETTINGS property
/// (`_XSETTINGS_SETTINGS` of the settings manager: GNOME, Xfce, Cinnamon,
/// MATE, and KDE for GTK programs).
pub(crate) fn xsetting(data: &[u8], name: &str) -> Option<String> {
    let big = match data.first()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let u16_at = |at: usize| data.get(at..at + 2).map(|b| if big { u16::from_be_bytes([b[0], b[1]]) } else { u16::from_le_bytes([b[0], b[1]]) });
    let u32_at = |at: usize| {
        data.get(at..at + 4).map(|b| {
            let b = [b[0], b[1], b[2], b[3]];
            if big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) }
        })
    };
    let pad = |n: usize| n.div_ceil(4) * 4;
    let count = u32_at(8)?;
    let mut at = 12;
    for _ in 0..count {
        let kind = *data.get(at)?;
        let name_len = usize::from(u16_at(at + 2)?);
        let this = data.get(at + 4..at + 4 + name_len)?;
        // Type, name, last change.
        at += 4 + pad(name_len) + 4;
        match kind {
            0 => at += 4,
            1 => {
                let len = u32_at(at)? as usize;
                let value = data.get(at + 4..at + 4 + len)?;
                if this == name.as_bytes() {
                    return String::from_utf8(value.to_vec()).ok();
                }
                at += 4 + pad(len);
            }
            2 => at += 8,
            _ => return None,
        }
    }
    None
}

/// The icon theme the user chose. KDE keeps it in `kdeglobals`; the other
/// desktops hand it to programs as the XSETTINGS value `xsettings` (if
/// there is a settings manager) and write it for GTK in its
/// `settings.ini`. `read` reads a file of `config` (`~/.config`).
pub(crate) fn theme_name(desktop: &str, xsettings: Option<String>, config: &Path, read: &dyn Fn(&Path) -> Option<String>) -> String {
    let value = |file: &str, section: &str, key: &str| {
        let text = read(&config.join(file))?;
        ini(&text).get(section)?.get(key).filter(|name| !name.is_empty()).cloned()
    };
    let kde = || value("kdeglobals", "Icons", "Theme");
    let gtk = || value("gtk-4.0/settings.ini", "Settings", "gtk-icon-theme-name").or_else(|| value("gtk-3.0/settings.ini", "Settings", "gtk-icon-theme-name"));
    if desktop.split(':').any(|name| name.eq_ignore_ascii_case("KDE")) {
        return kde().unwrap_or_else(|| "breeze".to_string());
    }
    xsettings.filter(|name| !name.is_empty()).or_else(gtk).or_else(kde).unwrap_or_else(|| "Adwaita".to_string())
}

// ---------------------------------------------------------------------------
// The theme's folders
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Fixed,
    Scalable,
    Threshold,
}

/// A folder of an icon theme (`48x48/mimetypes`, `scalable/places` …) and
/// the sizes its icons are for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ThemeDir {
    path: String,
    size: u32,
    scale: u32,
    kind: Kind,
    min: u32,
    max: u32,
    threshold: u32,
}

impl ThemeDir {
    /// Holds icons for `size` at `scale` as they are.
    fn matches(&self, size: u32, scale: u32) -> bool {
        self.scale == scale
            && match self.kind {
                Kind::Fixed => self.size == size,
                Kind::Scalable => (self.min..=self.max).contains(&size),
                Kind::Threshold => (self.size.saturating_sub(self.threshold)..=self.size + self.threshold).contains(&size),
            }
    }

    /// How far its icons are from `size` at `scale`, in pixels.
    fn distance(&self, size: u32, scale: u32) -> u32 {
        let wanted = size * scale;
        let (low, high) = match self.kind {
            Kind::Fixed => (self.size, self.size),
            Kind::Scalable => (self.min, self.max),
            Kind::Threshold => (self.size.saturating_sub(self.threshold), self.size + self.threshold),
        };
        let (low, high) = (low * self.scale, high * self.scale);
        if wanted < low {
            low - wanted
        } else {
            wanted.saturating_sub(high)
        }
    }
}

/// What an `index.theme` says: the themes it builds on and its folders.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Index {
    inherits: Vec<String>,
    dirs: Vec<ThemeDir>,
}

pub(crate) fn parse_index(text: &str) -> Index {
    let sections = ini(text);
    let list = |key: &str| -> Vec<String> {
        let value = sections.get("Icon Theme").and_then(|main| main.get(key));
        value.map(|value| value.split(',').map(str::trim).filter(|name| !name.is_empty()).map(String::from).collect()).unwrap_or_default()
    };
    let mut names = list("Directories");
    for name in list("ScaledDirectories") {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let dirs = names
        .into_iter()
        .filter_map(|path| {
            let section = sections.get(&path)?;
            let number = |key: &str| section.get(key).and_then(|value| value.parse::<u32>().ok());
            let size = number("Size")?;
            let kind = match section.get("Type").map(String::as_str) {
                Some("Fixed") => Kind::Fixed,
                Some("Scalable") => Kind::Scalable,
                _ => Kind::Threshold,
            };
            Some(ThemeDir {
                size,
                scale: number("Scale").unwrap_or(1).max(1),
                kind,
                min: number("MinSize").unwrap_or(size),
                max: number("MaxSize").unwrap_or(size),
                threshold: number("Threshold").unwrap_or(2),
                path,
            })
        })
        .collect();
    Index { inherits: list("Inherits"), dirs }
}

/// A theme: where it lies (it may be in several of the base folders) and
/// its folders.
struct Theme {
    roots: Vec<PathBuf>,
    dirs: Vec<ThemeDir>,
}

/// The extensions of icon files, the preferred first.
const EXTENSIONS: [&str; 2] = ["png", "svg"];

/// The user's icon theme, the themes it builds on and `hicolor`, ready to
/// look icons up in.
pub(crate) struct Themes {
    chain: Vec<Theme>,
    /// Folders of loose icons, the last resort (`/usr/share/pixmaps`).
    pixmaps: Vec<PathBuf>,
    /// The file names in each folder looked into, read once.
    listed: Mutex<HashMap<PathBuf, HashSet<String>>>,
}

impl Themes {
    /// `name` and what it builds on – parents in their order, each with
    /// its own – then `hicolor`, as found in the folders `bases`
    /// (`~/.icons`, `~/.local/share/icons`, `/usr/share/icons` …).
    pub(crate) fn load(name: &str, bases: &[PathBuf], pixmaps: Vec<PathBuf>) -> Themes {
        fn visit(name: &str, bases: &[PathBuf], chain: &mut Vec<Theme>, seen: &mut HashSet<String>) {
            if !seen.insert(name.to_string()) {
                return;
            }
            let roots: Vec<PathBuf> = bases.iter().map(|base| base.join(name)).filter(|root| root.is_dir()).collect();
            let Some(index) = roots.iter().find_map(|root| std::fs::read_to_string(root.join("index.theme")).ok()) else { return };
            let index = parse_index(&index);
            chain.push(Theme { roots, dirs: index.dirs });
            for parent in index.inherits.iter().filter(|parent| *parent != "hicolor") {
                visit(parent, bases, chain, seen);
            }
        }
        let (mut chain, mut seen) = (Vec::new(), HashSet::from(["hicolor".to_string()]));
        visit(name, bases, &mut chain, &mut seen);
        seen.remove("hicolor");
        visit("hicolor", bases, &mut chain, &mut seen);
        Themes { chain, pixmaps, listed: Mutex::new(HashMap::new()) }
    }

    /// Whether `dir` holds a file `name` (folders are read once).
    fn has(&self, dir: &Path, name: &str) -> bool {
        let mut listed = self.listed.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let names = listed.entry(dir.to_path_buf()).or_insert_with(|| {
            let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
            entries.filter_map(|entry| entry.file_name().into_string().ok()).collect()
        });
        names.contains(name)
    }

    /// The file of the first of `names` the theme has, in the size closest
    /// to `size` pixels at `scale`: the theme's own before its parents',
    /// a fitting folder before the others. Then loose icons.
    pub(crate) fn find(&self, names: &[String], size: u32, scale: u32) -> Option<PathBuf> {
        for theme in &self.chain {
            for name in names {
                if let Some(file) = self.lookup(theme, name, size, scale) {
                    return Some(file);
                }
            }
        }
        names.iter().find_map(|name| {
            self.pixmaps.iter().find_map(|dir| {
                EXTENSIONS.iter().map(|ext| format!("{name}.{ext}")).find(|file| self.has(dir, file)).map(|file| dir.join(file))
            })
        })
    }

    fn lookup(&self, theme: &Theme, name: &str, size: u32, scale: u32) -> Option<PathBuf> {
        let files: Vec<String> = EXTENSIONS.iter().map(|ext| format!("{name}.{ext}")).collect();
        let in_dir = |dir: &ThemeDir| {
            theme.roots.iter().find_map(|root| {
                let folder = root.join(&dir.path);
                files.iter().find(|file| self.has(&folder, file)).map(|file| folder.join(file))
            })
        };
        if let Some(file) = theme.dirs.iter().filter(|dir| dir.matches(size, scale)).find_map(in_dir) {
            return Some(file);
        }
        let mut best: Option<(u32, PathBuf)> = None;
        for dir in &theme.dirs {
            let distance = dir.distance(size, scale);
            if best.as_ref().is_some_and(|(closest, _)| distance >= *closest) {
                continue;
            }
            if let Some(file) = in_dir(dir) {
                best = Some((distance, file));
            }
        }
        best.map(|(_, file)| file)
    }
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

/// The icon in `file` (PNG or SVG) at about `size` pixels: an SVG drawn at
/// that size, a PNG made smaller if larger.
pub(crate) fn render(file: &Path, size: u32) -> Option<Icon> {
    let data = std::fs::read(file).ok()?;
    match file.extension()?.to_str()? {
        "svg" => render_svg(&data, size),
        "png" => Some(crate::thumbnails::fit(image::load_from_memory_with_format(&data, ImageFormat::Png).ok()?, size)),
        _ => None,
    }
}

fn render_svg(data: &[u8], size: u32) -> Option<Icon> {
    use resvg::{tiny_skia, usvg};
    let tree = usvg::Tree::from_data(data, &usvg::Options::default()).ok()?;
    let (width, height) = (tree.size().width(), tree.size().height());
    let scale = size as f32 / width.max(height);
    let (w, h) = (((width * scale).round() as u32).max(1), ((height * scale).round() as u32).max(1));
    let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let rgba = pixmap
        .pixels()
        .iter()
        .flat_map(|pixel| {
            let color = pixel.demultiply();
            [color.red(), color.green(), color.blue(), color.alpha()]
        })
        .collect();
    Some(Icon { width: w, height: h, rgba })
}

// ---------------------------------------------------------------------------
// Drives
// ---------------------------------------------------------------------------

/// File system types (`statfs`'s `f_type`) of network shares.
const NETWORK_MAGIC: [i64; 5] = [0x6969, 0x517B, 0xFF53_4D42, 0xFE53_4D42, 0x0102_1997];
/// … and of CDs and DVDs (ISO 9660, UDF).
const OPTICAL_MAGIC: [i64; 2] = [0x9660, 0x1501_3346];

/// The icon names for the folder `path`: the root, a mount point (`mount`)
/// by its file system type `magic` and where it is mounted, else a folder.
pub(crate) fn folder_names(path: &Path, magic: Option<i64>, mount: bool) -> Vec<String> {
    let names: &[&str] = if magic.is_some_and(|magic| NETWORK_MAGIC.contains(&magic)) {
        &["folder-remote", "network-server", "folder"]
    } else if magic.is_some_and(|magic| OPTICAL_MAGIC.contains(&magic)) {
        &["media-optical", "drive-optical", "folder"]
    } else if path.has_root() && path.parent().is_none() {
        &["drive-harddisk", "folder"]
    } else if !mount {
        &["folder"]
    } else if path.starts_with("/media") || path.starts_with("/run/media") {
        &["drive-removable-media", "drive-harddisk", "folder"]
    } else {
        &["drive-harddisk", "folder"]
    };
    names.iter().map(|name| name.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GLOBS: &str = "# comment\n\
        50:application/pdf:*.pdf\n\
        50:text/x-csrc:*.c\n\
        50:text/x-c++src:*.C:cs\n\
        50:image/jpeg:*.jpg\n\
        40:text/x-other:*.jpg\n\
        55:application/x-compressed-tar:*.tar.gz\n\
        50:text/x-readme:README*\n\
        10:text/x-makefile:makefile\n";

    #[test]
    fn types_by_ending() {
        let mut globs = Globs::default();
        globs.add(GLOBS);
        // A later file does not override what came first at equal weight.
        globs.add("50:text/x-other:*.pdf\n60:image/x-better:*.jpg\n");
        assert_eq!(globs.of_extension("pdf"), Some("application/pdf"));
        assert_eq!(globs.of_extension(".PDF"), Some("application/pdf"));
        assert_eq!(globs.of_extension("c"), Some("text/x-csrc"));
        assert_eq!(globs.of_extension("C"), Some("text/x-c++src"));
        // The heavier pattern wins.
        assert_eq!(globs.of_extension("jpg"), Some("image/x-better"));
        assert_eq!(globs.of_extension("tar.gz"), Some("application/x-compressed-tar"));
        assert_eq!(globs.of_extension("xyz"), None);
        assert_eq!(globs.of_extension("README"), None);
    }

    #[test]
    fn icon_names_most_fitting_first() {
        let (mut icons, mut generic) = (HashMap::new(), HashMap::new());
        add_icon_map(&mut icons, "application/x-special:special-icon\n");
        add_icon_map(&mut generic, "application/pdf:x-office-document\napplication/x-special:package-x-generic\n");
        assert_eq!(icon_names("application/pdf", &icons, &generic), ["application-pdf", "x-office-document", "application-x-generic", "text-x-generic"]);
        assert_eq!(
            icon_names("application/x-special", &icons, &generic),
            ["special-icon", "application-x-special", "package-x-generic", "application-x-generic", "text-x-generic"]
        );
        assert_eq!(icon_names("text/plain", &icons, &generic), ["text-plain", "text-x-generic"]);
    }

    /// The bytes of an XSETTINGS property with these values.
    fn xsettings_bytes(big: bool, settings: &[(&str, Result<i32, &str>)]) -> Vec<u8> {
        let u16b = |v: u16| if big { v.to_be_bytes() } else { v.to_le_bytes() };
        let u32b = |v: u32| if big { v.to_be_bytes() } else { v.to_le_bytes() };
        let padded = |bytes: &[u8]| {
            let mut out = bytes.to_vec();
            out.resize(bytes.len().div_ceil(4) * 4, 0);
            out
        };
        let mut out = vec![u8::from(big), 0, 0, 0];
        out.extend(u32b(7));
        out.extend(u32b(settings.len() as u32));
        for (name, value) in settings {
            out.push(if value.is_ok() { 0 } else { 1 });
            out.push(0);
            out.extend(u16b(name.len() as u16));
            out.extend(padded(name.as_bytes()));
            out.extend(u32b(3));
            match value {
                Ok(number) => out.extend(u32b(*number as u32)),
                Err(text) => {
                    out.extend(u32b(text.len() as u32));
                    out.extend(padded(text.as_bytes()));
                }
            }
        }
        out
    }

    #[test]
    fn xsettings_values() {
        for big in [false, true] {
            let data = xsettings_bytes(big, &[("Net/DoubleClickTime", Ok(400)), ("Gtk/FontName", Err("Cantarell 11")), ("Net/IconThemeName", Err("Papirus"))]);
            assert_eq!(xsetting(&data, "Net/IconThemeName").as_deref(), Some("Papirus"), "big endian: {big}");
            assert_eq!(xsetting(&data, "Gtk/FontName").as_deref(), Some("Cantarell 11"));
            assert_eq!(xsetting(&data, "Net/ThemeName"), None);
            // Cut short: nothing, no panic.
            assert_eq!(xsetting(&data[..data.len() - 6], "Net/IconThemeName"), None);
        }
        assert_eq!(xsetting(&[], "x"), None);
    }

    #[test]
    fn which_theme() {
        let files: HashMap<PathBuf, &str> = HashMap::from([
            (PathBuf::from("/c/kdeglobals"), "[General]\nName=x\n[Icons]\nTheme=breeze-dark\n"),
            (PathBuf::from("/c/gtk-3.0/settings.ini"), "[Settings]\ngtk-icon-theme-name = Yaru\ngtk-theme-name=Yaru\n"),
        ]);
        let read = |path: &Path| files.get(path).map(|text| text.to_string());
        let none = |_: &Path| None;
        let config = Path::new("/c");
        assert_eq!(theme_name("KDE", Some("Adwaita".into()), config, &read), "breeze-dark");
        assert_eq!(theme_name("KDE", None, config, &none), "breeze");
        assert_eq!(theme_name("ubuntu:GNOME", Some("Papirus".into()), config, &read), "Papirus");
        assert_eq!(theme_name("GNOME", None, config, &read), "Yaru");
        assert_eq!(theme_name("XFCE", Some(String::new()), config, &none), "Adwaita");
    }

    #[test]
    fn folder_sizes() {
        let index = parse_index(
            "[Icon Theme]\nName=T\nName[de]=T\nInherits=Parent, hicolor\nDirectories=16x16/mimetypes,scalable/mimetypes,48x48/places,missing\n\
             ScaledDirectories=16x16@2/mimetypes\n\n\
             [16x16/mimetypes]\nSize=16\nType=Fixed\n\
             [16x16@2/mimetypes]\nSize=16\nScale=2\nType=Fixed\n\
             [scalable/mimetypes]\nSize=64\nMinSize=8\nMaxSize=512\nType=Scalable\n\
             [48x48/places]\nSize=48\n",
        );
        assert_eq!(index.inherits, ["Parent", "hicolor"]);
        let paths: Vec<&str> = index.dirs.iter().map(|dir| dir.path.as_str()).collect();
        assert_eq!(paths, ["16x16/mimetypes", "scalable/mimetypes", "48x48/places", "16x16@2/mimetypes"]);
        let [fixed, scalable, threshold, scaled] = &index.dirs[..] else { panic!() };
        assert!(fixed.matches(16, 1) && !fixed.matches(17, 1) && !fixed.matches(16, 2));
        assert!(scaled.matches(16, 2) && !scaled.matches(32, 1));
        assert!(scalable.matches(8, 1) && scalable.matches(512, 1) && !scalable.matches(600, 1));
        assert!(threshold.matches(46, 1) && threshold.matches(50, 1) && !threshold.matches(51, 1));
        assert_eq!(fixed.distance(32, 1), 16);
        assert_eq!(scaled.distance(32, 1), 0);
        assert_eq!(scalable.distance(600, 1), 88);
        assert_eq!(threshold.distance(16, 1), 30);
    }

    #[test]
    fn drives_and_folders() {
        let names = |path: &str, magic: Option<i64>, mount: bool| folder_names(Path::new(path), magic, mount)[0].clone();
        assert_eq!(names("/", None, true), "drive-harddisk");
        assert_eq!(names("/media/jan/STICK", Some(0x4d44), true), "drive-removable-media");
        assert_eq!(names("/run/media/jan/STICK", None, true), "drive-removable-media");
        assert_eq!(names("/mnt/data", Some(0xEF53), true), "drive-harddisk");
        assert_eq!(names("/mnt/nas", Some(0x6969), true), "folder-remote");
        assert_eq!(names("/media/cdrom", Some(0x9660), true), "media-optical");
        assert_eq!(names("/home/jan", Some(0xEF53), false), "folder");
    }

    /// A theme "Mine" building on "Base", with hicolor below both, in two
    /// base folders; PNG and SVG files.
    #[test]
    fn looking_icons_up() {
        let dir = std::env::temp_dir().join(format!("platzwart-icon-theme-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (user, system, pixmaps) = (dir.join("user"), dir.join("system"), dir.join("pixmaps"));
        let write = |path: PathBuf, data: &[u8]| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, data).unwrap();
        };
        let png = |size: u32| {
            let mut out = Vec::new();
            image::DynamicImage::new_rgba8(size, size).write_to(&mut std::io::Cursor::new(&mut out), ImageFormat::Png).unwrap();
            out
        };
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8"><rect width="16" height="8" fill="#ff0000"/></svg>"##;
        let dirs = "Directories=16x16/mimetypes,32x32/mimetypes,scalable/mimetypes\n\
            [16x16/mimetypes]\nSize=16\nType=Fixed\n[32x32/mimetypes]\nSize=32\nType=Fixed\n\
            [scalable/mimetypes]\nSize=16\nMinSize=8\nMaxSize=256\nType=Scalable\n";
        write(user.join("Mine/index.theme"), format!("[Icon Theme]\nInherits=Base\n{dirs}").as_bytes());
        write(user.join("Mine/16x16/mimetypes/text-plain.png"), &png(16));
        // Mine's icons may lie in the system folder too.
        write(system.join("Mine/32x32/mimetypes/text-plain.png"), &png(32));
        write(system.join("Base/index.theme"), format!("[Icon Theme]\nInherits=hicolor\n{dirs}").as_bytes());
        write(system.join("Base/scalable/mimetypes/application-pdf.svg"), svg);
        write(system.join("Base/16x16/mimetypes/image-x-generic.png"), &png(16));
        write(system.join("hicolor/index.theme"), format!("[Icon Theme]\n{dirs}").as_bytes());
        write(system.join("hicolor/16x16/mimetypes/application-pdf.png"), &png(16));
        write(system.join("hicolor/16x16/mimetypes/video-x-generic.png"), &png(16));
        write(pixmaps.join("odd.png"), &png(4));

        let themes = Themes::load("Mine", &[user.clone(), system.clone()], vec![pixmaps.clone()]);
        let find = |names: &[&str], size| themes.find(&names.iter().map(|n| n.to_string()).collect::<Vec<_>>(), size, 1);
        let rel = |file: Option<PathBuf>| file.map(|f| f.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/"));
        // The fitting size, wherever it lies.
        assert_eq!(rel(find(&["text-plain"], 16)).as_deref(), Some("user/Mine/16x16/mimetypes/text-plain.png"));
        assert_eq!(rel(find(&["text-plain"], 32)).as_deref(), Some("system/Mine/32x32/mimetypes/text-plain.png"));
        // No fitting size: the closest.
        assert_eq!(rel(find(&["text-plain"], 30)).as_deref(), Some("system/Mine/32x32/mimetypes/text-plain.png"));
        // From the parent before hicolor, though hicolor has the size.
        assert_eq!(rel(find(&["application-pdf"], 16)).as_deref(), Some("system/Base/scalable/mimetypes/application-pdf.svg"));
        // The first name the themes have; a generic one in a parent comes
        // before hicolor's specific one.
        assert_eq!(rel(find(&["image-png", "image-x-generic"], 16)).as_deref(), Some("system/Base/16x16/mimetypes/image-x-generic.png"));
        assert_eq!(rel(find(&["video-mp4", "video-x-generic"], 16)).as_deref(), Some("system/hicolor/16x16/mimetypes/video-x-generic.png"));
        // Loose icons last; nothing at all.
        assert_eq!(rel(find(&["odd"], 16)).as_deref(), Some("pixmaps/odd.png"));
        assert_eq!(find(&["nothing"], 16), None);

        // Drawn: the SVG at the size asked for, the PNG made smaller.
        let svg_icon = render(&find(&["application-pdf"], 64).unwrap(), 64).unwrap();
        assert_eq!((svg_icon.width, svg_icon.height), (64, 32));
        assert_eq!(&svg_icon.rgba[..4], [255, 0, 0, 255]);
        let png_icon = render(&system.join("Mine/32x32/mimetypes/text-plain.png"), 16).unwrap();
        assert_eq!((png_icon.width, png_icon.height), (16, 16));
        assert!(render(&dir.join("missing.svg"), 16).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
