//! Drives and what to scan when the app opens, plus cheap folder listings.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::scan::{OnDemandRoot, ScanRoot};

/// A subfolder as returned by [`list_subdirs`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subdir {
    /// The folder's name, without the path.
    pub name: String,
    /// Hidden (dot-file, or hidden/system attribute on Windows).
    pub hidden: bool,
}

/// What kind of drive it is; decides whether the startup scan covers it.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Optical,
    Ram,
    Other,
}

/// A drive or volume as shown in "This PC".
#[derive(Clone, Debug)]
pub struct DriveInfo {
    /// Where it is mounted: `C:\`, `/Volumes/Data`.
    pub root: PathBuf,
    /// Explorer style: `(C:) Local Disk`, `(D:) Data`.
    pub label: String,
    /// Fixed, removable, network …
    pub kind: DriveKind,
    /// Capacity in bytes, if known.
    pub total: Option<u64>,
    /// Free space in bytes, if known.
    pub free: Option<u64>,
    /// For a `subst` drive: the folder it stands for.
    pub subst_of: Option<PathBuf>,
    /// Another drive letter showing the same volume (same serial number).
    pub same_volume_as: Option<PathBuf>,
}

impl DriveInfo {
    /// Whether the startup scan includes this drive: local, and not just
    /// another name for a volume that is scanned anyway.
    pub fn scanned(&self) -> bool {
        matches!(self.kind, DriveKind::Fixed | DriveKind::Removable | DriveKind::Ram)
            && self.subst_of.is_none()
            && self.same_volume_as.is_none()
    }
}

/// All drives (Windows) or `/` plus mounted volumes (macOS, Linux).
pub fn drives() -> Vec<DriveInfo> {
    platform::drives()
}

/// The folders read only when opened: network drives (whole, once opened)
/// and on Windows the network (one level at a time; see
/// [`crate::network`]). The startup scan leaves them out.
pub fn on_demand_roots(drives: &[DriveInfo]) -> Vec<OnDemandRoot> {
    let mut roots: Vec<OnDemandRoot> = drives
        .iter()
        .filter(|d| d.kind == DriveKind::Network)
        .map(|d| OnDemandRoot { path: d.root.clone(), label: d.label.clone(), shallow: false })
        .collect();
    if cfg!(windows) {
        roots.push(OnDemandRoot { path: PathBuf::from(crate::network::NETWORK), label: "Network".into(), shallow: true });
    }
    roots
}

/// The mount points of network volumes (SMB, AFP, NFS, WebDAV) in what
/// macOS's `mount` prints: `//user@nas/Daten on /Volumes/Daten (smbfs, …)`.
pub fn network_mounts(mount_output: &str) -> Vec<PathBuf> {
    mount_output
        .lines()
        .filter_map(|line| {
            let (_, rest) = line.split_once(" on ")?;
            let open = rest.rfind(" (")?;
            let (point, options) = (&rest[..open], &rest[open + 2..]);
            let kind = options.split([',', ')']).next()?.trim();
            matches!(kind, "smbfs" | "afpfs" | "nfs" | "webdav" | "cifs").then(|| PathBuf::from(point))
        })
        .collect()
}

/// The drives the startup scan covers, and the folders it must skip so
/// nothing is counted twice. Network and optical drives are left out, and
/// every volume is scanned under one name only.
pub fn scan_roots() -> (Vec<ScanRoot>, Vec<PathBuf>) {
    let roots = drives()
        .into_iter()
        .filter(DriveInfo::scanned)
        .map(|d| ScanRoot { path: d.root, label: d.label })
        .collect();
    (roots, platform::excluded())
}

/// Whether the scanned drive `root` can be watched with everything below
/// it, so what other programs do anywhere on it is followed. On Windows
/// only internal disks: watching holds the drive open, and a USB stick, a
/// USB or FireWire disk or a memory card held open cannot be ejected
/// safely. On macOS every drive (FSEvents holds nothing open); elsewhere
/// none (inotify would need a watch for every single folder).
pub fn watch_whole(root: &Path) -> bool {
    platform::watch_whole(root)
}

/// Whether the scanned drive `root`, not watched whole, is compared with
/// the disk now and then instead: its folders' times change when entries
/// come or go. On Linux and the like; on Windows a drive not watched whole
/// is left alone – a USB disk may go to sleep.
pub fn poll_whole(root: &Path) -> bool {
    !cfg!(windows) && !watch_whole(root)
}

/// The user's standard folders where they exist, following redirections
/// such as OneDrive. The labels are fixed English names (Desktop,
/// Documents, Downloads, Pictures, Music, Videos; Movies on macOS) for the
/// UI to translate.
pub fn known_folders() -> Vec<(String, PathBuf)> {
    platform::known_folders().into_iter().filter(|(_, path)| path.is_dir()).collect()
}

/// The settings folder given at startup, in place of the usual one.
static CONFIG_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// From now on the settings are kept in `dir` – for a Platzwart started by
/// another one, which goes on with that one's settings (with another
/// account's administrator rights, too). Only the first call counts.
pub fn use_config_dir(dir: PathBuf) {
    let _ = CONFIG_DIR.set(dir);
}

/// Where the app keeps its settings (`%APPDATA%\Platzwart`,
/// `~/Library/Application Support/Platzwart`, `~/.config/platzwart`), or
/// the folder given with [`use_config_dir`].
pub fn config_dir() -> Option<PathBuf> {
    if let Some(dir) = CONFIG_DIR.get() {
        return Some(dir.clone());
    }
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("Platzwart"))
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support/Platzwart"))
    } else {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/platzwart"))
    }
}

/// Subfolders of `path`, sorted case-insensitively. Symbolic links and
/// junctions are left out.
pub fn list_subdirs(path: &Path) -> io::Result<Vec<Subdir>> {
    let mut dirs = Vec::new();
    for entry in fs::read_dir(path)? {
        let Ok(entry) = entry else { continue };
        let Ok(file_type) = entry.file_type() else { continue };
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let hidden = name.starts_with('.') || platform::is_hidden(&entry);
        dirs.push(Subdir { name, hidden });
    }
    dirs.sort_by_cached_key(|d| d.name.to_lowercase());
    Ok(dirs)
}

#[cfg(windows)]
mod platform {
    use std::collections::HashMap;
    use std::fs::DirEntry;
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::fs::MetadataExt as _;
    use std::path::PathBuf;

    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW, QueryDosDeviceW,
    };

    use super::{DriveInfo, DriveKind};

    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;

    pub fn is_hidden(entry: &DirEntry) -> bool {
        // Free on Windows: the attributes come with the directory listing.
        entry
            .metadata()
            .map(|m| m.file_attributes() & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0)
            .unwrap_or(false)
    }

    pub fn excluded() -> Vec<PathBuf> {
        Vec::new()
    }

    pub fn known_folders() -> Vec<(String, PathBuf)> {
        use windows_sys::Win32::System::Com::CoTaskMemFree;
        use windows_sys::Win32::UI::Shell::{
            FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music,
            FOLDERID_Pictures, FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
        };
        let folders = [
            ("Desktop", FOLDERID_Desktop),
            ("Documents", FOLDERID_Documents),
            ("Downloads", FOLDERID_Downloads),
            ("Pictures", FOLDERID_Pictures),
            ("Music", FOLDERID_Music),
            ("Videos", FOLDERID_Videos),
        ];
        folders
            .into_iter()
            .filter_map(|(label, id)| {
                let mut raw: windows_sys::core::PWSTR = std::ptr::null_mut();
                // SAFETY: `id` is a valid GUID; on success the shell allocates
                // a NUL-terminated string that we free with CoTaskMemFree.
                let hr = unsafe { SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT as u32, std::ptr::null_mut(), &mut raw) };
                if raw.is_null() {
                    return None;
                }
                // SAFETY: `raw` is NUL-terminated (see above); we only read up to the NUL.
                let path = unsafe {
                    let len = (0..).take_while(|&i| *raw.add(i) != 0).count();
                    String::from_utf16_lossy(std::slice::from_raw_parts(raw, len))
                };
                // SAFETY: allocated by SHGetKnownFolderPath, freed exactly once.
                unsafe { CoTaskMemFree(raw as *const _) };
                (hr >= 0).then(|| (label.to_string(), PathBuf::from(path)))
            })
            .collect()
    }

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain([0]).collect()
    }

    fn from_wide(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    pub fn drives() -> Vec<DriveInfo> {
        // SAFETY: no arguments, returns a bit mask of drive letters.
        let mask = unsafe { GetLogicalDrives() };
        let mut serials: HashMap<(u32, Option<u64>, Option<u64>), PathBuf> = HashMap::new();
        let mut drives = Vec::new();
        for bit in (0..26u8).filter(|bit| mask & (1 << bit) != 0) {
            let letter = format!("{}:", (b'A' + bit) as char);
            let root = format!("{letter}\\");
            let root_w = wide(&root);
            // SAFETY: NUL-terminated UTF-16 path that outlives the call.
            let kind = match unsafe { GetDriveTypeW(root_w.as_ptr()) } {
                2 => DriveKind::Removable,
                3 => DriveKind::Fixed,
                4 => DriveKind::Network,
                5 => DriveKind::Optical,
                6 => DriveKind::Ram,
                _ => DriveKind::Other,
            };
            let subst_of = subst_target(&letter);
            // Asking a network share or an empty reader can block; only ask
            // local drives for name, serial and space.
            let local = matches!(kind, DriveKind::Fixed | DriveKind::Ram);
            let (name, serial) = if local { volume_info(&root_w) } else { (None, None) };
            let (total, free) = if local { space(&root_w) } else { (None, None) };

            // Same serial *and* same size and free space: another letter for a
            // volume already listed (a cloned disk shares the serial only).
            let same_volume_as = match serial {
                Some(serial) if subst_of.is_none() => match serials.get(&(serial, total, free)) {
                    Some(first) => Some(first.clone()),
                    None => {
                        serials.insert((serial, total, free), PathBuf::from(&root));
                        None
                    }
                },
                _ => None,
            };
            let default_name = match kind {
                DriveKind::Removable => "Removable Disk",
                DriveKind::Network => "Network Drive",
                DriveKind::Optical => "DVD Drive",
                _ => "Local Disk",
            };
            // A network drive is named after what it is connected to:
            // `Daten (\\NAS)`.
            let name = if kind == DriveKind::Network { remote_name(&letter).and_then(|r| crate::network::network_drive_name(&r)) } else { name };
            let name = name.filter(|n| !n.is_empty()).unwrap_or_else(|| default_name.into());
            drives.push(DriveInfo {
                root: PathBuf::from(&root),
                label: format!("({letter}) {name}"),
                kind,
                total,
                free,
                subst_of,
                same_volume_as,
            });
        }
        drives
    }

    /// What the network drive `letter` (`Z:`) is connected to: `\\NAS\Daten`.
    /// Asks only the local connection list, never the network.
    fn remote_name(letter: &str) -> Option<String> {
        use windows_sys::Win32::NetworkManagement::WNet::WNetGetConnectionW;
        const ERROR_CONNECTION_UNAVAIL: u32 = 1201;
        let name = wide(letter);
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: `name` is NUL-terminated; buffer and length match.
        let result = unsafe { WNetGetConnectionW(name.as_ptr(), buf.as_mut_ptr(), &mut len) };
        // Not connected right now, but remembered: the name is there all the same.
        (result == 0 || result == ERROR_CONNECTION_UNAVAIL).then(|| from_wide(&buf)).filter(|r| !r.is_empty())
    }

    /// `subst X: C:\Folder` shows up as `\??\C:\Folder`.
    fn subst_target(letter: &str) -> Option<PathBuf> {
        let name = wide(letter);
        let mut buf = [0u16; 1024];
        // SAFETY: buffer and length match; `name` is NUL-terminated.
        let len = unsafe { QueryDosDeviceW(name.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        if len == 0 {
            return None;
        }
        from_wide(&buf).strip_prefix(r"\??\").map(PathBuf::from)
    }

    fn volume_info(root: &[u16]) -> (Option<String>, Option<u32>) {
        let mut name = [0u16; 261];
        let mut serial = 0u32;
        // SAFETY: the name buffer and its length match; unused out-params may be null.
        let ok = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                name.as_mut_ptr(),
                name.len() as u32,
                &mut serial,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            )
        };
        if ok == 0 { (None, None) } else { (Some(from_wide(&name)), Some(serial)) }
    }

    /// A fixed drive (or a RAM disk) on a bus that is not for what can be
    /// unplugged: an external USB disk is "fixed" as well.
    pub fn watch_whole(root: &std::path::Path) -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            BusType1394, BusTypeMmc, BusTypeSd, BusTypeUsb, CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };
        use windows_sys::Win32::System::IO::DeviceIoControl;
        use windows_sys::Win32::System::Ioctl::{
            IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY,
            StorageDeviceProperty,
        };
        let root = root.to_string_lossy();
        let letter = match root.as_bytes() {
            [letter, b':', b'\\'] if letter.is_ascii_alphabetic() => char::from(*letter),
            _ => return false,
        };
        let root_w = wide(&root);
        // SAFETY: NUL-terminated UTF-16 path that outlives the call.
        if !matches!(unsafe { GetDriveTypeW(root_w.as_ptr()) }, 3 | 6) {
            return false;
        }
        let device = wide(&format!(r"\\.\{letter}:"));
        // No access asked: enough to ask the device what it is, for anyone.
        // SAFETY: NUL-terminated path; no security attributes, no template.
        let handle = unsafe {
            CreateFileW(device.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut())
        };
        if handle == INVALID_HANDLE_VALUE {
            return false;
        }
        let query = STORAGE_PROPERTY_QUERY { PropertyId: StorageDeviceProperty, QueryType: PropertyStandardQuery, AdditionalParameters: [0] };
        // Room for the descriptor with its names behind it, aligned for it.
        let mut out = [0u64; 128];
        let mut returned = 0u32;
        // SAFETY: valid handle; in and out buffers with their true sizes.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                (&raw const query).cast(),
                size_of_val(&query) as u32,
                out.as_mut_ptr().cast(),
                size_of_val(&out) as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: opened above, closed once.
        unsafe { CloseHandle(handle) };
        if ok == 0 || (returned as usize) < std::mem::offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType) + 4 {
            return false;
        }
        // SAFETY: the buffer is 8-byte aligned and holds at least the descriptor's start up to its bus type.
        let bus = unsafe { (*out.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>()).BusType };
        ![BusTypeUsb, BusType1394, BusTypeSd, BusTypeMmc].contains(&bus)
    }

    fn space(root: &[u16]) -> (Option<u64>, Option<u64>) {
        let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
        // SAFETY: valid out-pointers to u64; `root` is NUL-terminated.
        let ok = unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut available, &mut total, &mut free) };
        if ok == 0 { (None, None) } else { (Some(total), Some(free)) }
    }
}

#[cfg(not(windows))]
mod platform {
    use std::fs::DirEntry;
    use std::path::PathBuf;

    use super::{DriveInfo, DriveKind};

    pub fn is_hidden(_: &DirEntry) -> bool {
        false
    }

    pub fn watch_whole(_: &std::path::Path) -> bool {
        cfg!(target_os = "macos")
    }

    pub fn known_folders() -> Vec<(String, PathBuf)> {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return Vec::new() };
        ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Movies"]
            .into_iter()
            .map(|dir| (dir.to_string(), home.join(dir)))
            .collect()
    }

    // TODO: verify on a Mac. The boot volume's data lives on a second APFS
    // volume that is linked into `/` (firmlinks) and also mounted below
    // /System/Volumes; scanning `/` and skipping /System/Volumes counts it once.
    pub fn excluded() -> Vec<PathBuf> {
        let mut excluded: Vec<PathBuf> =
            ["/dev", "/proc", "/sys", "/run"].into_iter().map(PathBuf::from).collect();
        if cfg!(target_os = "macos") {
            excluded.push(PathBuf::from("/Volumes"));
            excluded.push(PathBuf::from("/System/Volumes"));
        }
        excluded
    }

    // TODO: total/free space via statvfs.
    pub fn drives() -> Vec<DriveInfo> {
        let drive = |root: PathBuf, label: String| DriveInfo {
            root,
            label,
            kind: DriveKind::Fixed,
            total: None,
            free: None,
            subst_of: None,
            same_volume_as: None,
        };
        let mut drives = vec![drive(PathBuf::from("/"), "/".into())];
        if cfg!(target_os = "macos") {
            // Network volumes (SMB …) are read only when opened.
            let network = std::process::Command::new("/sbin/mount")
                .output()
                .map(|out| super::network_mounts(&String::from_utf8_lossy(&out.stdout)))
                .unwrap_or_default();
            // The boot volume also appears in /Volumes as a symlink to `/`;
            // list_subdirs skips symlinks, so it is not listed twice.
            if let Ok(volumes) = super::list_subdirs("/Volumes".as_ref()) {
                drives.extend(volumes.into_iter().map(|v| {
                    let root = PathBuf::from("/Volumes").join(&v.name);
                    let kind = if network.contains(&root) { DriveKind::Network } else { DriveKind::Fixed };
                    DriveInfo { kind, ..drive(root, v.name) }
                }));
            }
        }
        drives
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_only_folders_sorted() {
        let root = std::env::temp_dir().join(format!("platzwart-browse-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["beta", "Alpha", ".hidden", "gamma/inner"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("file.txt"), b"x").unwrap();

        let dirs = list_subdirs(&root).unwrap();
        fs::remove_dir_all(&root).unwrap();

        let names: Vec<_> = dirs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, [".hidden", "Alpha", "beta", "gamma"]);
        assert!(dirs[0].hidden);
        assert!(!dirs[1].hidden);
    }

    #[test]
    fn network_volumes_among_the_mounts() {
        let output = "/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
                      //jan@NAS._smb._tcp.local/Daten on /Volumes/Daten (smbfs, nodev, nosuid, mounted by jan)\n\
                      /dev/disk4s1 on /Volumes/USB Stick (msdos, local, nodev, nosuid, noowners)\n\
                      afp_0TQ@nas.local/Fotos on /Volumes/Fotos (afpfs, nodev, nosuid, mounted by jan)\n\
                      nas:/export on /Volumes/export (nfs)\n\
                      map auto_home on /System/Volumes/Data/home (autofs, automounted, nobrowse)\n";
        assert_eq!(network_mounts(output), ["/Volumes/Daten", "/Volumes/Fotos", "/Volumes/export"].map(PathBuf::from));
        assert!(network_mounts("").is_empty());
    }

    #[test]
    fn network_drives_and_the_network_wait_to_be_opened() {
        let drive = |root: &str, kind| DriveInfo {
            root: root.into(),
            label: format!("({root})"),
            kind,
            total: None,
            free: None,
            subst_of: None,
            same_volume_as: None,
        };
        let drives = [drive("C:\\", DriveKind::Fixed), drive("Z:\\", DriveKind::Network), drive("E:\\", DriveKind::Optical)];
        let roots = on_demand_roots(&drives);
        let names: Vec<(&Path, bool)> = roots.iter().map(|r| (r.path.as_path(), r.shallow)).collect();
        if cfg!(windows) {
            assert_eq!(names, [(Path::new("Z:\\"), false), (Path::new(r"\\"), true)]);
        } else {
            assert_eq!(names, [(Path::new("Z:\\"), false)]);
        }
        assert!(!drives[1].scanned());
    }

    #[test]
    fn known_folders_exist() {
        let folders = known_folders();
        assert!(folders.iter().all(|(label, path)| !label.is_empty() && path.is_dir()));
        if cfg!(windows) {
            assert!(folders.iter().any(|(label, _)| label == "Documents"), "{folders:?}");
        }
    }

    #[test]
    fn drives_and_scan_roots() {
        let drives = drives();
        assert!(!drives.is_empty());
        let (roots, _) = scan_roots();
        assert!(!roots.is_empty());
        assert!(roots.iter().all(|r| r.path.is_absolute() && !r.label.is_empty()));
        if cfg!(windows) {
            let c = drives.iter().find(|d| d.root == Path::new("C:\\")).expect("C: exists");
            assert!(c.label.starts_with("(C:) "), "{}", c.label);
            assert!(c.total.unwrap() >= c.free.unwrap());
        }
    }

    /// The system drive is followed whole: watched (Windows, macOS) or
    /// compared now and then (Linux). A folder is not a drive; a USB disk
    /// on Windows is left alone.
    #[test]
    fn the_system_drive_is_followed_whole() {
        if cfg!(windows) {
            assert!(watch_whole(Path::new("C:\\")));
            assert!(!watch_whole(Path::new("C:\\Windows")));
            assert!(!poll_whole(Path::new("E:\\")), "a USB disk may sleep");
        } else {
            assert_eq!(watch_whole(Path::new("/")), cfg!(target_os = "macos"));
            assert_ne!(watch_whole(Path::new("/")), poll_whole(Path::new("/")), "one or the other");
        }
    }
}
