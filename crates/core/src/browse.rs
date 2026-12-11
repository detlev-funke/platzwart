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

/// Whether all of `sources` are on the drive `dest` is on – what decides
/// whether a drop moves (same drive) or copies (another). On Windows by
/// the drive the path names (`C:`, `\\server\share`), as Explorer does. On
/// Linux and macOS every path starts at `/`, so the file system each is on
/// decides, as for Finder and GNOME Files: a stick in /media or /Volumes, a
/// network share, a /home of its own are drives of their own. There one
/// `stat` each, perhaps on the network: call it off the UI thread. What
/// cannot be asked counts as another drive – a copy loses nothing.
pub fn same_drive(sources: &[PathBuf], dest: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let Ok(there) = fs::metadata(dest) else { return false };
        // A link itself is where its folder is: that is what a move renames.
        sources.iter().all(|p| fs::symlink_metadata(p).is_ok_and(|m| m.dev() == there.dev()))
    }
    #[cfg(not(unix))]
    {
        sources.iter().all(|p| p.components().next() == dest.components().next())
    }
}

/// The computers network drives are connected to (`nas` for `Z:` on
/// `\\NAS\Daten`), in lower case – also of those remembered but not
/// connected right now. Asks only the local connection list, never the
/// network. Empty off Windows.
pub fn network_drive_servers() -> Vec<String> {
    platform::network_drive_servers()
}

/// Whether `path` lies on another computer: a UNC path or a network drive
/// on Windows, a network file system on Linux (GVfs's folder too), a
/// network volume on macOS. Reading all of a large file there is slow.
pub fn on_network(path: &Path) -> bool {
    is_unc(path) || platform::on_network(path)
}

/// Whether `path` names a share of a computer (`\\server\share\…`, also
/// as `\\?\UNC\…`) – not a drive's own long form (`\\?\C:\…`) or a device
/// (`\\.\…`).
pub fn is_unc(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let text = text.replace('/', "\\");
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return rest.get(..4).is_some_and(|unc| unc.eq_ignore_ascii_case(r"UNC\"));
    }
    cfg!(windows) && text.starts_with(r"\\") && !text.starts_with(r"\\.\")
}

/// Whether `path` lies on a network file system of `mounts` (the mount
/// with the longest mount point above it).
pub fn on_network_mount(mounts: &[Mount], path: &Path) -> bool {
    mounts
        .iter()
        .filter(|m| path.starts_with(&m.point))
        .max_by_key(|m| m.point.as_os_str().len())
        .is_some_and(|m| NETWORK_FS.contains(&m.fs_type.as_str()))
}

/// The folders read only when opened: network drives (whole, once opened)
/// and on Windows and Linux the network (one level at a time; see
/// [`crate::network`]). The startup scan leaves them out.
pub fn on_demand_roots(drives: &[DriveInfo]) -> Vec<OnDemandRoot> {
    let mut roots: Vec<OnDemandRoot> = drives
        .iter()
        .filter(|d| d.kind == DriveKind::Network)
        .map(|d| OnDemandRoot { path: d.root.clone(), label: d.label.clone(), shallow: false })
        .collect();
    if cfg!(any(windows, target_os = "linux", target_os = "macos")) {
        roots.push(OnDemandRoot { path: PathBuf::from(crate::network::NETWORK), label: "Network".into(), shallow: true });
    }
    roots
}

/// Where GVfs (GNOME's virtual file systems) shows what it mounted – shares
/// of the network, SFTP, phones – as folders: `$XDG_RUNTIME_DIR/gvfs`. Not
/// on Windows and macOS. What lies there is reached over the network.
pub fn gvfs_dir() -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|dir| dir.is_absolute()).map(|dir| dir.join("gvfs"))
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

/// A file system mounted on Linux, as `/proc/self/mountinfo` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    /// Where it is mounted.
    pub point: PathBuf,
    /// Its type: `ext4`, `vfat`, `nfs4`, `proc` …
    pub fs_type: String,
}

/// The mounts of a Linux `/proc/self/mountinfo` (`36 35 98:0 / /mnt/a rw
/// shared:1 - ext4 /dev/sda1 rw`), the mount point unescaped (`\040` is a
/// space). Lines that do not parse are left out.
pub fn mountinfo(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(' ').collect();
            let point = fields.get(4)?;
            let dash = fields.iter().skip(6).position(|f| *f == "-")? + 6;
            let fs_type = fields.get(dash + 1)?;
            Some(Mount { point: PathBuf::from(unescape_octal(point)), fs_type: fs_type.to_string() })
        })
        .collect()
}

/// `\040` and the like (how mountinfo writes space, tab, line break and
/// backslash) back to the character.
fn unescape_octal(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut ix = 0;
    while ix < bytes.len() {
        let digits = bytes.get(ix + 1..ix + 4).filter(|d| d.iter().all(|b| (b'0'..=b'7').contains(b)));
        match (bytes[ix], digits) {
            (b'\\', Some(d)) => {
                out.push((d[0] - b'0') * 64 + (d[1] - b'0') * 8 + (d[2] - b'0'));
                ix += 4;
            }
            (byte, _) => {
                out.push(byte);
                ix += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// File systems without anything of the user's in them (the kernel's,
/// snaps, containers' layers …): never scanned, never listed.
const PSEUDO_FS: &[&str] = &[
    "autofs", "binfmt_misc", "bpf", "cgroup", "cgroup2", "configfs", "debugfs", "devpts", "devtmpfs", "efivarfs",
    "fuse.gvfsd-fuse", "fuse.lxcfs", "fuse.portal", "fuse.snapfuse", "fusectl", "hugetlbfs", "mqueue", "nsfs", "overlay",
    "proc", "pstore", "ramfs", "rpc_pipefs", "securityfs", "selinuxfs", "squashfs", "sysfs", "tracefs",
];
/// File systems on another computer (or the host of a virtual machine).
const NETWORK_FS: &[&str] = &[
    "9p", "afs", "ceph", "cifs", "davfs", "drvfs", "fuse.davfs2", "fuse.glusterfs", "fuse.rclone", "fuse.sshfs", "glusterfs",
    "nfs", "nfs4", "smb3", "smbfs", "sshfs", "virtiofs",
];
const OPTICAL_FS: &[&str] = &["iso9660", "udf"];

/// What Linux's mounts mean for "This PC" and the startup scan of `/`:
/// the drives to list besides `/` – disks and sticks under `/media`,
/// `/run/media` (removable) and `/mnt` (fixed), network and optical
/// mounts anywhere – and the mount points the scan of `/` leaves out: those
/// drives (read on their own, or when opened) and file systems with
/// nothing of the user's. Other mounts (`/home`, `/boot` …) are part of
/// `/`.
pub fn linux_volumes(mounts: &[Mount]) -> (Vec<(PathBuf, DriveKind)>, Vec<PathBuf>) {
    let (mut drives, mut excluded): (Vec<(PathBuf, DriveKind)>, Vec<PathBuf>) = (Vec::new(), Vec::new());
    // A mount point mounted over again: the last one counts.
    let mut seen = std::collections::HashSet::new();
    for mount in mounts.iter().rev() {
        let point = &mount.point;
        if point == Path::new("/") || !point.has_root() || !seen.insert(point.clone()) {
            continue;
        }
        let fs = mount.fs_type.as_str();
        let under = |dir: &str| point.starts_with(dir);
        // Below what the scan of `/` leaves out anyway, only drives count.
        let hidden = ["/dev", "/proc", "/sys"].iter().any(|d| under(d)) || under("/run") && !under("/run/media");
        let kind = if PSEUDO_FS.contains(&fs) {
            None
        } else if NETWORK_FS.contains(&fs) {
            Some(DriveKind::Network)
        } else if OPTICAL_FS.contains(&fs) {
            Some(DriveKind::Optical)
        } else if under("/media") || under("/run/media") {
            Some(DriveKind::Removable)
        } else if under("/mnt") {
            Some(DriveKind::Fixed)
        } else {
            // Part of `/`.
            continue;
        };
        if !hidden {
            excluded.push(point.clone());
        }
        if let Some(kind) = kind
            && !hidden
        {
            drives.push((point.clone(), kind));
        }
    }
    drives.sort_by(|a, b| a.0.cmp(&b.0));
    excluded.sort();
    (drives, excluded)
}

/// The user's folders as `~/.config/user-dirs.dirs` names them on Linux
/// (`XDG_DOCUMENTS_DIR="$HOME/Dokumente"`), with the English labels
/// [`known_folders`] gives; one set to home itself is switched off. Those
/// it does not name have their English names in `home`.
pub fn xdg_user_dirs(text: &str, home: &Path) -> Vec<(String, PathBuf)> {
    const KEYS: [(&str, &str); 6] = [
        ("XDG_DESKTOP_DIR", "Desktop"),
        ("XDG_DOCUMENTS_DIR", "Documents"),
        ("XDG_DOWNLOAD_DIR", "Downloads"),
        ("XDG_PICTURES_DIR", "Pictures"),
        ("XDG_MUSIC_DIR", "Music"),
        ("XDG_VIDEOS_DIR", "Videos"),
    ];
    let named = |key: &str| {
        text.lines().rev().filter_map(|line| line.trim().split_once('=')).find(|(k, _)| k.trim() == key).map(|(_, value)| {
            let value = value.trim();
            let value = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value);
            let mut unescaped = String::with_capacity(value.len());
            let mut chars = value.chars();
            while let Some(c) = chars.next() {
                unescaped.push(if c == '\\' { chars.next().unwrap_or('\\') } else { c });
            }
            unescaped
        })
    };
    KEYS.iter()
        .filter_map(|(key, label)| {
            let path = match named(key) {
                None => home.join(label),
                Some(value) => match value.strip_prefix("$HOME") {
                    Some(rest) if rest.trim_matches('/').is_empty() => return None,
                    Some(rest) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
                    Some(_) => return None,
                    None if value.starts_with('/') => PathBuf::from(value),
                    None => return None,
                },
            };
            Some((label.to_string(), path))
        })
        .collect()
}

/// The drives the startup scan covers, and the folders it must skip so
/// nothing is counted twice. Network and optical drives are left out, and
/// every volume is scanned under one name only.
pub fn scan_roots() -> (Vec<ScanRoot>, Vec<PathBuf>) {
    scan_roots_of(&drives())
}

/// [`scan_roots`] of `drives` asked for already.
pub fn scan_roots_of(drives: &[DriveInfo]) -> (Vec<ScanRoot>, Vec<PathBuf>) {
    let roots = drives.iter().filter(|d| d.scanned()).map(|d| ScanRoot { path: d.root.clone(), label: d.label.clone() }).collect();
    (roots, platform::excluded())
}

/// Whether the scanned drive `root` can be watched with everything below
/// it, so what other programs do anywhere on it is followed. On Windows
/// only internal disks: watching holds the drive open, and a USB stick, a
/// USB or FireWire disk or a memory card held open cannot be ejected
/// safely. On macOS every drive (FSEvents holds nothing open); elsewhere
/// none (inotify would need a watch for every single folder). A folder
/// opened on a drive not watched whole is compared with the disk instead,
/// with everything below it.
pub fn watch_whole(root: &Path) -> bool {
    platform::watch_whole(root)
}

/// The user's standard folders where they exist, following redirections
/// such as OneDrive (on Linux the names `user-dirs.dirs` gives them, like
/// `~/Dokumente`). The labels are fixed English names (Desktop, Documents,
/// Downloads, Pictures, Music, Videos; Movies on macOS) for the UI to
/// translate.
pub fn known_folders() -> Vec<(String, PathBuf)> {
    platform::known_folders().into_iter().filter(|(_, path)| path.is_dir()).collect()
}

/// Where the app keeps its settings (`%APPDATA%\Platzwart`,
/// `~/Library/Application Support/Platzwart`, `~/.config/platzwart`) – the
/// account's own, also with administrator rights.
pub fn config_dir() -> Option<PathBuf> {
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

    /// A drive letter of a network drive (UNC paths: see `is_unc`).
    pub fn on_network(path: &std::path::Path) -> bool {
        let text = path.to_string_lossy();
        let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
        let root = match text.as_bytes() {
            [letter, b':', ..] if letter.is_ascii_alphabetic() => format!("{}:\\", char::from(*letter)),
            _ => return false,
        };
        let root_w = wide(&root);
        // SAFETY: NUL-terminated UTF-16 path that outlives the call.
        unsafe { GetDriveTypeW(root_w.as_ptr()) == 4 }
    }

    pub fn network_drive_servers() -> Vec<String> {
        crate::network::servers_of(('A'..='Z').filter_map(|letter| remote_name(&format!("{letter}:"))))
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

    /// A network file system (Linux), a network volume (macOS).
    pub fn on_network(path: &std::path::Path) -> bool {
        #[cfg(target_os = "linux")]
        {
            super::gvfs_dir().is_some_and(|gvfs| path.starts_with(gvfs)) || super::on_network_mount(&mounts(), path)
        }
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("/sbin/mount")
                .output()
                .map(|out| super::network_mounts(&String::from_utf8_lossy(&out.stdout)).iter().any(|point| path.starts_with(point)))
                .unwrap_or(false)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = path;
            false
        }
    }

    pub fn is_hidden(_: &DirEntry) -> bool {
        false
    }

    pub fn watch_whole(_: &std::path::Path) -> bool {
        cfg!(target_os = "macos")
    }

    #[cfg(not(target_os = "linux"))]
    pub fn known_folders() -> Vec<(String, PathBuf)> {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return Vec::new() };
        ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Movies"]
            .into_iter()
            .map(|dir| (dir.to_string(), home.join(dir)))
            .collect()
    }

    /// The names the desktop gave them (`~/Dokumente` …).
    #[cfg(target_os = "linux")]
    pub fn known_folders() -> Vec<(String, PathBuf)> {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return Vec::new() };
        let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(".config"));
        let named = std::fs::read_to_string(config.join("user-dirs.dirs")).unwrap_or_default();
        super::xdg_user_dirs(&named, &home)
    }

    /// What is mounted.
    #[cfg(target_os = "linux")]
    fn mounts() -> Vec<super::Mount> {
        let text = std::fs::read("/proc/self/mountinfo").unwrap_or_default();
        super::mountinfo(&String::from_utf8_lossy(&text))
    }

    /// Capacity, and what is free for the user, in bytes (on a Mac the APFS
    /// container's, which its volumes share – as Finder tells it).
    #[cfg(unix)]
    // The field types differ between targets (u32 on macOS and some 32-bit
    // Linux ones).
    #[allow(clippy::useless_conversion)]
    fn space(path: &std::path::Path) -> (Option<u64>, Option<u64>) {
        use std::os::unix::ffi::OsStrExt as _;
        let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return (None, None) };
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
        // SAFETY: a NUL-terminated path and room for the answer, both alive
        // for the call.
        if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
            return (None, None);
        }
        // SAFETY: statvfs succeeded and filled it in.
        let stat = unsafe { stat.assume_init() };
        let unit = u64::from(stat.f_frsize);
        (Some(u64::from(stat.f_blocks) * unit), Some(u64::from(stat.f_bavail) * unit))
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
        // Linux: drives scanned on their own (or opened when wanted), and
        // what holds nothing of the user's (snaps, containers' layers).
        #[cfg(target_os = "linux")]
        excluded.extend(super::linux_volumes(&mounts()).1);
        excluded
    }

    pub fn network_drive_servers() -> Vec<String> {
        Vec::new()
    }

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
        let (total, free) = space(std::path::Path::new("/"));
        let mut drives = vec![DriveInfo { total, free, ..drive(PathBuf::from("/"), "/".into()) }];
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
                    // A network volume is not asked: one not answering
                    // would hold the start.
                    let (total, free) = if kind == DriveKind::Network { (None, None) } else { space(&root) };
                    DriveInfo { kind, total, free, ..drive(root, v.name) }
                }));
            }
        }
        // Linux: sticks, disks, network and optical mounts under their
        // folder's name. A network mount is not asked for its space either.
        #[cfg(target_os = "linux")]
        {
            drives.extend(super::linux_volumes(&mounts()).0.into_iter().map(|(root, kind)| {
                let label = root.file_name().map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned());
                let (total, free) = if kind == DriveKind::Network { (None, None) } else { space(&root) };
                DriveInfo { kind, total, free, ..drive(root, label) }
            }));
        }
        drives
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On another computer: shares (also in their long form; on Windows),
    /// Linux mounts of a network file system – the innermost mount counts.
    #[test]
    fn on_another_computer() {
        assert_eq!(is_unc(Path::new(r"\\nas\daten\bild.png")), cfg!(windows));
        assert!(is_unc(Path::new(r"\\?\UNC\nas\daten\bild.png")));
        assert!(!is_unc(Path::new(r"\\?\C:\daten\bild.png")));
        assert!(!is_unc(Path::new(r"\\.\PhysicalDrive0")));
        assert!(!is_unc(Path::new(r"C:\daten")) && !is_unc(Path::new("/home/a")));
        let mounts = mountinfo(
            "22 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
             40 22 0:50 / /mnt/nas rw - cifs //nas/daten rw\n\
             41 40 8:17 / /mnt/nas/lokal rw - ext4 /dev/sdb1 rw\n\
             42 22 0:51 / /srv/nfs rw - nfs4 nas:/export rw",
        );
        let on = |path: &str| on_network_mount(&mounts, Path::new(path));
        assert!(on("/mnt/nas/bild.png") && on("/srv/nfs/a/b"));
        assert!(!on("/home/a/bild.png") && !on("/mnt/nas/lokal/bild.png") && !on("/mnt/nasa"));
        assert!(!on_network(&std::env::temp_dir()), "the temp folder is local");
    }

    /// Linux and macOS: `/` comes first, with its size and what is free
    /// (read only; on Windows the drives have their own test).
    #[cfg(unix)]
    #[test]
    fn the_root_with_its_space() {
        let drives = drives();
        let root = &drives[0];
        assert_eq!(root.root, Path::new("/"));
        let (total, free) = (root.total.expect("its size"), root.free.expect("what is free"));
        assert!(total > 0 && free <= total, "{free} of {total}");
    }

    /// A file and a folder beside it are on one drive; another drive is
    /// not (Windows: a share; Linux and macOS: /dev, a file system of its
    /// own on both), and there what is not there counts as another drive.
    #[test]
    fn same_drive_or_another() {
        let dir = std::env::temp_dir().join(format!("platzwart-same-drive-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("ziel")).unwrap();
        fs::write(dir.join("a.txt"), "a").unwrap();
        let a = [dir.join("a.txt")];
        assert!(same_drive(&a, &dir.join("ziel")));
        let elsewhere = if cfg!(windows) { PathBuf::from(r"\\server\share\ziel") } else { PathBuf::from("/dev") };
        assert!(!same_drive(&a, &elsewhere));
        if cfg!(unix) {
            assert!(!same_drive(&[dir.join("a.txt"), dir.join("weg.txt")], &dir.join("ziel")));
            assert!(!same_drive(&a, &dir.join("weg")));
        }
        fs::remove_dir_all(&dir).unwrap();
    }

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

    /// Linux's mount table: the mount point unescaped, the type after the
    /// dash, with optional fields before it or none; broken lines left out.
    #[test]
    fn linux_mount_table() {
        let text = "22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw\n\
                    95 22 8:17 / /media/jan/USB\\040Stick rw,nosuid shared:50 master:3 - vfat /dev/sdb1 rw,uid=1000\n\
                    40 22 0:5 / /mnt/a\\134b rw - nfs4 nas:/x rw\n\
                    kaputt\n\
                    41 22 0:5 / /ohne/strich rw ext4\n";
        let m = |point: &str, fs: &str| Mount { point: PathBuf::from(point), fs_type: fs.to_string() };
        assert_eq!(mountinfo(text), [m("/", "ext4"), m("/media/jan/USB Stick", "vfat"), m("/mnt/a\\b", "nfs4")]);
    }

    /// What Linux's mounts mean: sticks, disks, network and optical mounts
    /// are drives of their own, which the scan of `/` leaves out – with
    /// snaps and containers' layers; `/home`, `/boot`, `/tmp` are part of
    /// `/`, the kernel's own below /proc, /sys, /run are not even named.
    #[test]
    fn linux_drives_and_what_the_scan_of_root_skips() {
        use DriveKind::*;
        let m = |point: &str, fs: &str| Mount { point: PathBuf::from(point), fs_type: fs.to_string() };
        let mounts = [
            m("/", "ext4"),
            m("/home", "btrfs"),
            m("/boot/efi", "vfat"),
            m("/tmp", "tmpfs"),
            m("/proc", "proc"),
            m("/sys/fs/cgroup", "cgroup2"),
            m("/run/user/1000", "tmpfs"),
            m("/run/user/1000/gvfs", "fuse.gvfsd-fuse"),
            m("/media/jan/USB Stick", "vfat"),
            m("/run/media/jan/Daten", "ext4"),
            m("/mnt/backup", "nfs4"),
            m("/mnt/nas", "nfs4"),
            m("/home/jan/server", "fuse.sshfs"),
            m("/media/jan/CDROM", "iso9660"),
            m("/snap/core22/1380", "squashfs"),
            m("/var/lib/docker/overlay2/abc/merged", "overlay"),
            // Mounted over: the later one counts.
            m("/mnt/backup", "xfs"),
        ];
        let (drives, excluded) = linux_volumes(&mounts);
        let paths = |list: &[&str]| list.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(
            drives,
            paths(&["/home/jan/server", "/media/jan/CDROM", "/media/jan/USB Stick", "/mnt/backup", "/mnt/nas", "/run/media/jan/Daten"])
                .into_iter()
                .zip([Network, Optical, Removable, Fixed, Network, Removable])
                .collect::<Vec<_>>()
        );
        let mut skipped = paths(&["/snap/core22/1380", "/var/lib/docker/overlay2/abc/merged"]);
        skipped.extend(drives.iter().map(|(path, _)| path.clone()));
        skipped.sort();
        assert_eq!(excluded, skipped);
        // Network and optical drives wait to be opened; the others are scanned.
        let info = |(root, kind): &(PathBuf, DriveKind)| DriveInfo {
            root: root.clone(),
            label: String::new(),
            kind: *kind,
            total: None,
            free: None,
            subst_of: None,
            same_volume_as: None,
        };
        let scanned: Vec<bool> = drives.iter().map(|d| info(d).scanned()).collect();
        assert_eq!(scanned, [false, false, true, true, false, true]);
    }

    /// The user's folders by the names the desktop gave them (German
    /// here); one set to home is switched off, one not named keeps its
    /// English name.
    #[test]
    fn xdg_user_dirs_by_their_names() {
        let home = Path::new("/home/jan");
        let text = "# This file is written by xdg-user-dirs-update\n\
                    XDG_DESKTOP_DIR=\"$HOME/Schreibtisch\"\n\
                    XDG_DOWNLOAD_DIR=\"$HOME/Downloads\"\n\
                    XDG_DOCUMENTS_DIR=\"/daten/Dokumente\"\n\
                    XDG_MUSIC_DIR=\"$HOME/\"\n\
                    XDG_PICTURES_DIR=\"$HOME/Bilder mit \\\"Anführung\\\"\"\n\
                    XDG_TEMPLATES_DIR=\"$HOME/Vorlagen\"\n";
        let dirs = xdg_user_dirs(text, home);
        let expected = [
            ("Desktop", home.join("Schreibtisch")),
            ("Documents", PathBuf::from("/daten/Dokumente")),
            ("Downloads", home.join("Downloads")),
            ("Pictures", home.join("Bilder mit \"Anführung\"")),
            ("Videos", home.join("Videos")),
        ]
        .map(|(label, path)| (label.to_string(), path));
        assert_eq!(dirs, expected);
        // No file at all: the English names.
        let labels: Vec<String> = xdg_user_dirs("", home).into_iter().map(|(label, _)| label).collect();
        assert_eq!(labels, ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Videos"]);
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
        if cfg!(any(windows, target_os = "linux", target_os = "macos")) {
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

    /// The system drive is watched whole on Windows and macOS (not on
    /// Linux); a folder is not a drive.
    #[test]
    fn the_system_drive_is_watched_whole() {
        if cfg!(windows) {
            assert!(watch_whole(Path::new("C:\\")));
            assert!(!watch_whole(Path::new("C:\\Windows")));
        } else {
            assert_eq!(watch_whole(Path::new("/")), cfg!(target_os = "macos"));
        }
    }
}
