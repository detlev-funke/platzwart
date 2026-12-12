//! Which processes have a file open, and how much a process writes – what
//! the system tells an ordinary user, without administrator rights.
//!
//! - Windows: the Restart Manager names the processes using a file;
//!   `GetProcessIoCounters` counts what a process wrote (to files, the
//!   network and devices).
//! - Linux: `/proc/<pid>/fd` links to what a process has open;
//!   `/proc/<pid>/io` counts what it wrote (`wchar`: all its writes).
//! - macOS: `libproc` lists a process's open files; `proc_pid_rusage`
//!   counts what it wrote to disk.
//!
//! Hyper-V writes its virtual disks from the system, not from a process of
//! the user: [`virtual_disk_rates`] reads what each disk writes from its
//! performance counters (Windows), readable without administrator rights.
//!
//! Processes of other users (services) are often hidden from an ordinary
//! user. Asking takes a while (every process is looked at, or the Restart
//! Manager asked): for a background thread.

use std::path::PathBuf;

/// A process that has a file open.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Process {
    /// Its id.
    pub pid: u32,
    /// The name of its program (`notepad.exe`, `firefox`).
    pub name: String,
}

/// For each of `paths`, the processes that have it open – as far as the
/// system tells (see the module's text). Blocks: for a background thread.
pub fn holders(paths: &[PathBuf]) -> Vec<Vec<Process>> {
    sys::holders(paths)
}

/// What process `pid` has written so far, in bytes (see the module's text
/// for what counts); `None` where the system does not tell.
pub fn bytes_written(pid: u32) -> Option<u64> {
    sys::bytes_written(pid)
}

/// Whether `path` is a virtual disk of Hyper-V (`.vhdx`, `.vhd` and their
/// checkpoints `.avhdx`, `.avhd`).
pub fn is_virtual_disk(path: &std::path::Path) -> bool {
    let virtual_disk = |ext: &str| ["vhdx", "vhd", "avhdx", "avhd"].iter().any(|e| ext.eq_ignore_ascii_case(e));
    path.extension().and_then(|ext| ext.to_str()).is_some_and(virtual_disk)
}

/// Per virtual disk Hyper-V has open, what it writes per second – measured
/// between this call and the one before (the first one tells nothing yet),
/// named as the counters name it (`D:-VMs-Win11.vhdx`, see
/// [`virtual_disk_rate`]). Empty without Hyper-V, or without a disk in use.
/// Blocks a moment: for a background thread.
pub fn virtual_disk_rates() -> Vec<(String, f64)> {
    sys::virtual_disk_rates()
}

/// The rate of the virtual disk at `path` among `rates` (see
/// [`virtual_disk_rates`]): the counters name a disk by its path with `-`
/// for `\` and `/`, compared without case.
pub fn virtual_disk_rate(rates: &[(String, f64)], path: &std::path::Path) -> Option<f64> {
    let dashed = |text: &str| text.replace(['\\', '/'], "-").to_lowercase();
    let wanted = dashed(&path.to_string_lossy());
    rates.iter().find(|(name, _)| dashed(name) == wanted).map(|&(_, rate)| rate)
}

/// Each process once, in the order found.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
fn push_once(list: &mut Vec<Process>, process: Process) {
    if !list.contains(&process) {
        list.push(process);
    }
}

#[cfg(windows)]
mod sys {
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::{Path, PathBuf};

    use std::sync::Mutex;

    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_MORE_DATA, ERROR_SUCCESS, HANDLE};
    use windows_sys::Win32::System::Performance::{
        PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY,
        PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
    };
    use windows_sys::Win32::System::RestartManager::{
        CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources, RmStartSession,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessIoCounters, IO_COUNTERS, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };

    use super::Process;

    pub fn holders(paths: &[PathBuf]) -> Vec<Vec<Process>> {
        // One session each: a session tells the processes of all its files
        // together.
        paths.iter().map(|path| holders_of(path)).collect()
    }

    fn holders_of(path: &Path) -> Vec<Process> {
        let mut session = 0u32;
        let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
        // SAFETY: `session` and `key` (room for the key and its NUL) are
        // valid for writes.
        if unsafe { RmStartSession(&mut session, 0, key.as_mut_ptr()) } != ERROR_SUCCESS {
            return Vec::new();
        }
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let files = [wide.as_ptr()];
        let mut found = Vec::new();
        // SAFETY: one file name, NUL-terminated, alive for the call; no
        // applications or services.
        let registered = unsafe { RmRegisterResources(session, 1, files.as_ptr(), 0, std::ptr::null(), 0, std::ptr::null()) };
        if registered == ERROR_SUCCESS {
            let mut infos: Vec<RM_PROCESS_INFO> = Vec::new();
            // More may start using it between two calls, and a busy system
            // may not answer at once: asked a few times.
            for _ in 0..4 {
                let (mut needed, mut count, mut reasons) = (0u32, infos.len() as u32, 0u32);
                let buffer = if infos.is_empty() { std::ptr::null_mut() } else { infos.as_mut_ptr() };
                // SAFETY: `buffer` holds `count` entries (or is null for
                // none); the counts are valid for writes.
                let result = unsafe { RmGetList(session, &mut needed, &mut count, buffer, &mut reasons) };
                if result == ERROR_MORE_DATA {
                    // SAFETY: RM_PROCESS_INFO is plain data; all zeros is a
                    // valid (empty) entry.
                    infos = vec![unsafe { std::mem::zeroed() }; needed as usize + 2];
                    continue;
                }
                if result != ERROR_SUCCESS {
                    continue;
                }
                infos.truncate(count as usize);
                for info in &infos {
                    let pid = info.Process.dwProcessId;
                    let name = program_name(pid).unwrap_or_else(|| text(&info.strAppName));
                    super::push_once(&mut found, Process { pid, name });
                }
                break;
            }
        }
        // SAFETY: the session started above.
        unsafe { RmEndSession(session) };
        found
    }

    /// The text in a buffer up to its NUL.
    fn text(wide: &[u16]) -> String {
        let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
        String::from_utf16_lossy(&wide[..end])
    }

    /// The process opened to be asked about; closed when dropped.
    struct Opened(HANDLE);

    impl Opened {
        fn new(pid: u32) -> Option<Self> {
            // SAFETY: plain call; a null handle means it failed.
            let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            (!handle.is_null()).then_some(Self(handle))
        }
    }

    impl Drop for Opened {
        fn drop(&mut self) {
            // SAFETY: opened by `new`, closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// The file name of the process's program (`notepad.exe`).
    fn program_name(pid: u32) -> Option<String> {
        let process = Opened::new(pid)?;
        let mut buffer = [0u16; 1024];
        let mut size = buffer.len() as u32;
        // SAFETY: the buffer holds `size` characters; `size` is valid for
        // writes.
        let ok = unsafe { QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, buffer.as_mut_ptr(), &mut size) } != 0;
        let path = PathBuf::from(String::from_utf16_lossy(&buffer[..(size as usize).min(buffer.len())]));
        ok.then(|| path.file_name().map(|name| name.to_string_lossy().into_owned())).flatten()
    }

    pub fn bytes_written(pid: u32) -> Option<u64> {
        let process = Opened::new(pid)?;
        // SAFETY: IO_COUNTERS is plain data.
        let mut counters: IO_COUNTERS = unsafe { std::mem::zeroed() };
        // SAFETY: a valid process handle; `counters` is valid for writes.
        let ok = unsafe { GetProcessIoCounters(process.0, &mut counters) } != 0;
        ok.then_some(counters.WriteTransferCount)
    }

    /// The counter of what Hyper-V's virtual disks write, kept open: a rate
    /// is told between two collections.
    struct DiskCounter {
        query: PDH_HQUERY,
        counter: PDH_HCOUNTER,
    }

    // SAFETY: PDH's handles may be used from any thread; the mutex in
    // `virtual_disk_rates` lets one at a time.
    unsafe impl Send for DiskCounter {}

    impl DiskCounter {
        fn open() -> Option<Self> {
            let mut query: PDH_HQUERY = std::ptr::null_mut();
            // SAFETY: no data source (live data); `query` is valid for writes.
            if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) } != ERROR_SUCCESS {
                return None;
            }
            let path: Vec<u16> = r"\Hyper-V Virtual Storage Device(*)\Write Bytes/sec".encode_utf16().chain(std::iter::once(0)).collect();
            let mut counter: PDH_HCOUNTER = std::ptr::null_mut();
            // SAFETY: an open query; the path is NUL-terminated and alive
            // for the call; `counter` is valid for writes.
            if unsafe { PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) } != ERROR_SUCCESS {
                // SAFETY: opened above, closed once.
                unsafe { PdhCloseQuery(query) };
                return None;
            }
            Some(Self { query, counter })
        }

        fn rates(&self) -> Vec<(String, f64)> {
            // SAFETY: an open query.
            if unsafe { PdhCollectQueryData(self.query) } != ERROR_SUCCESS {
                return Vec::new();
            }
            let (mut size, mut count) = (0u32, 0u32);
            // SAFETY: asks for the size only (no buffer).
            let status = unsafe { PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, std::ptr::null_mut()) };
            if status != PDH_MORE_DATA || size == 0 {
                return Vec::new();
            }
            // Aligned for the items (they hold pointers and doubles).
            let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
            let items = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            // SAFETY: `buffer` holds `size` bytes, aligned for the items.
            if unsafe { PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, items) } != ERROR_SUCCESS {
                return Vec::new();
            }
            // SAFETY: PDH wrote `count` items to the buffer, with their
            // names (NUL-terminated) behind them in it.
            let items = unsafe { std::slice::from_raw_parts(items, count as usize) };
            items
                .iter()
                .filter(|item| matches!(item.FmtValue.CStatus, PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA) && !item.szName.is_null())
                .map(|item| {
                    // SAFETY: a NUL-terminated name in the buffer.
                    let name = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(item.szName, wide_len(item.szName)) });
                    // SAFETY: a double, as asked for.
                    (name, unsafe { item.FmtValue.Anonymous.doubleValue })
                })
                .collect()
        }
    }

    /// The length of the NUL-terminated wide string at `text`.
    ///
    /// # Safety
    /// `text` points to a NUL-terminated string.
    unsafe fn wide_len(text: *const u16) -> usize {
        let mut len = 0;
        // SAFETY: up to the NUL, inside the string.
        while unsafe { *text.add(len) } != 0 {
            len += 1;
        }
        len
    }

    impl Drop for DiskCounter {
        fn drop(&mut self) {
            // SAFETY: opened by `open`, closed once.
            unsafe { PdhCloseQuery(self.query) };
        }
    }

    pub fn virtual_disk_rates() -> Vec<(String, f64)> {
        // Opened once (`Some(None)`: there is none to read) and kept: the
        // next call measures from this one.
        static COUNTER: Mutex<Option<Option<DiskCounter>>> = Mutex::new(None);
        let mut counter = COUNTER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        counter.get_or_insert_with(DiskCounter::open).as_ref().map(DiskCounter::rates).unwrap_or_default()
    }
}

#[cfg(target_os = "linux")]
mod sys {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    use super::Process;

    pub fn holders(paths: &[PathBuf]) -> Vec<Vec<Process>> {
        let wanted: HashMap<&Path, usize> = paths.iter().enumerate().map(|(ix, path)| (path.as_path(), ix)).collect();
        let mut found = vec![Vec::new(); paths.len()];
        let Ok(processes) = std::fs::read_dir("/proc") else { return found };
        for process in processes.flatten() {
            let Some(pid) = process.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else { continue };
            // Not ours (or gone): not readable.
            let Ok(fds) = std::fs::read_dir(process.path().join("fd")) else { continue };
            for fd in fds.flatten() {
                let Ok(target) = std::fs::read_link(fd.path()) else { continue };
                if let Some(&ix) = wanted.get(target.as_path()) {
                    let name = std::fs::read_to_string(process.path().join("comm")).map(|n| n.trim_end().to_string()).unwrap_or_default();
                    super::push_once(&mut found[ix], Process { pid, name });
                }
            }
        }
        found
    }

    pub fn bytes_written(pid: u32) -> Option<u64> {
        let io = std::fs::read_to_string(format!("/proc/{pid}/io")).ok()?;
        io.lines().find_map(|line| line.strip_prefix("wchar:")).and_then(|n| n.trim().parse().ok())
    }

    pub fn virtual_disk_rates() -> Vec<(String, f64)> {
        Vec::new()
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use std::collections::HashMap;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::{Path, PathBuf};

    use libc::{c_int, c_void};

    use super::Process;

    /// `PROC_PIDFDVNODEPATHINFO` of `<sys/proc_info.h>`: a file's path.
    const PROC_PIDFDVNODEPATHINFO: c_int = 2;

    /// `struct proc_fileinfo` of `<sys/proc_info.h>`.
    #[repr(C)]
    struct ProcFileInfo {
        fi_openflags: u32,
        fi_status: u32,
        fi_offset: i64,
        fi_type: i32,
        fi_guardflags: u32,
    }

    /// `struct vnode_fdinfowithpath` of `<sys/proc_info.h>`.
    #[repr(C)]
    struct VnodeFdInfoWithPath {
        pfi: ProcFileInfo,
        pvip: libc::vnode_info_path,
    }

    /// All processes' ids.
    fn all_pids() -> Vec<c_int> {
        // SAFETY: a null buffer asks for the count.
        let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        if count <= 0 {
            return Vec::new();
        }
        let mut pids: Vec<c_int> = vec![0; count as usize + 64];
        let bytes = (pids.len() * size_of::<c_int>()) as c_int;
        // SAFETY: the buffer holds `bytes` bytes.
        let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast::<c_void>(), bytes) };
        pids.truncate(count.max(0) as usize);
        pids
    }

    /// The files process `pid` has open (its descriptors of files).
    fn open_files(pid: c_int) -> Vec<c_int> {
        // SAFETY: a null buffer asks for the size.
        let bytes = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
        if bytes <= 0 {
            return Vec::new();
        }
        let mut fds = vec![libc::proc_fdinfo { proc_fd: 0, proc_fdtype: 0 }; bytes as usize / size_of::<libc::proc_fdinfo>() + 16];
        let size = (fds.len() * size_of::<libc::proc_fdinfo>()) as c_int;
        // SAFETY: the buffer holds `size` bytes.
        let bytes = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast::<c_void>(), size) };
        fds.truncate(bytes.max(0) as usize / size_of::<libc::proc_fdinfo>());
        fds.into_iter().filter(|fd| fd.proc_fdtype == libc::PROX_FDTYPE_VNODE as u32).map(|fd| fd.proc_fd).collect()
    }

    /// The path of process `pid`'s file descriptor `fd`.
    fn path_of(pid: c_int, fd: c_int) -> Option<PathBuf> {
        // SAFETY: plain data; all zeros is valid.
        let mut info: VnodeFdInfoWithPath = unsafe { std::mem::zeroed() };
        let size = size_of::<VnodeFdInfoWithPath>() as c_int;
        // SAFETY: `info` holds `size` bytes.
        let got = unsafe { libc::proc_pidfdinfo(pid, fd, PROC_PIDFDVNODEPATHINFO, (&raw mut info).cast::<c_void>(), size) };
        if got <= 0 {
            return None;
        }
        let path = info.pvip.vip_path.as_flattened();
        // SAFETY: c_char and u8 have the same size and alignment.
        let bytes = unsafe { std::slice::from_raw_parts(path.as_ptr().cast::<u8>(), path.len()) };
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        Some(PathBuf::from(OsStr::from_bytes(&bytes[..end])))
    }

    fn name_of(pid: c_int) -> String {
        let mut buffer = [0u8; 256];
        // SAFETY: the buffer holds its length.
        let len = unsafe { libc::proc_name(pid, buffer.as_mut_ptr().cast::<c_void>(), buffer.len() as u32) };
        String::from_utf8_lossy(&buffer[..len.clamp(0, 256) as usize]).into_owned()
    }

    pub fn holders(paths: &[PathBuf]) -> Vec<Vec<Process>> {
        let wanted: HashMap<&Path, usize> = paths.iter().enumerate().map(|(ix, path)| (path.as_path(), ix)).collect();
        let mut found = vec![Vec::new(); paths.len()];
        for pid in all_pids() {
            for fd in open_files(pid) {
                if let Some(&ix) = path_of(pid, fd).as_deref().and_then(|path| wanted.get(path)) {
                    super::push_once(&mut found[ix], Process { pid: pid as u32, name: name_of(pid) });
                }
            }
        }
        found
    }

    pub fn bytes_written(pid: u32) -> Option<u64> {
        // SAFETY: plain data; all zeros is valid.
        let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a `rusage_info_v2`, as `RUSAGE_INFO_V2` asks.
        let result = unsafe { libc::proc_pid_rusage(pid as c_int, libc::RUSAGE_INFO_V2, (&raw mut info).cast::<libc::rusage_info_t>()) };
        (result == 0).then_some(info.ri_diskio_byteswritten)
    }

    pub fn virtual_disk_rates() -> Vec<(String, f64)> {
        Vec::new()
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod sys {
    use std::path::PathBuf;

    use super::Process;

    pub fn holders(paths: &[PathBuf]) -> Vec<Vec<Process>> {
        vec![Vec::new(); paths.len()]
    }

    pub fn bytes_written(_: u32) -> Option<u64> {
        None
    }

    pub fn virtual_disk_rates() -> Vec<(String, f64)> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{bytes_written, holders, is_virtual_disk, virtual_disk_rate, virtual_disk_rates};
    use std::io::Write as _;
    use std::path::Path;

    /// A virtual disk is found by its path among the counters' names, with
    /// `-` for `\`, without case; a disk of the same name elsewhere is not
    /// it. Asked twice on a machine without a virtual machine running: no
    /// error.
    #[test]
    fn virtual_disks_by_their_counters() {
        let rates = [("C:-VMs-Win11-Virtual Hard Disks-Win11.vhdx".to_string(), 2048.0), ("D:-VMs-Win11.vhdx".to_string(), 7.0)];
        assert_eq!(virtual_disk_rate(&rates, Path::new(r"c:\vms\win11\Virtual Hard Disks\WIN11.vhdx")), Some(2048.0));
        assert_eq!(virtual_disk_rate(&rates, Path::new("C:/VMs/Win11/Virtual Hard Disks/Win11.vhdx")), Some(2048.0));
        assert_eq!(virtual_disk_rate(&rates, Path::new(r"E:\VMs\Win11.vhdx")), None, "the same name elsewhere");
        assert!(is_virtual_disk(Path::new("a/b.VHDX")) && is_virtual_disk(Path::new("b.avhdx")) && is_virtual_disk(Path::new("c.vhd")));
        assert!(!is_virtual_disk(Path::new("a/vhdx")) && !is_virtual_disk(Path::new("a.vhdx.txt")));
        let _ = virtual_disk_rates();
        let _ = virtual_disk_rates();
    }

    /// A file this process holds open is found held by this process; one
    /// it does not hold, by nobody. What it writes counts in its bytes
    /// written.
    #[test]
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    fn this_process_holds_its_file_and_writes() {
        let dir = std::env::temp_dir().join(format!("platzwart-holders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Canonical: as the system names it (macOS: /private/var/…).
        let dir = dir.canonicalize().unwrap();
        let (held, loose) = (dir.join("offen.txt"), dir.join("zu.txt"));
        std::fs::write(&loose, "x").unwrap();
        let mut file = std::fs::File::create(&held).unwrap();
        let me = std::process::id();
        let found = holders(&[held.clone(), loose.clone()]);
        assert_eq!(found.len(), 2);
        assert!(found[0].iter().any(|p| p.pid == me && !p.name.is_empty()), "held by this process: {found:?}");
        assert!(!found[1].iter().any(|p| p.pid == me), "not held: {found:?}");

        let before = bytes_written(me).expect("its own counts are readable");
        file.write_all(&vec![7u8; 1 << 20]).unwrap();
        file.sync_all().unwrap();
        let after = bytes_written(me).unwrap();
        assert!(after >= before + (1 << 20) || cfg!(target_os = "macos") && after > before, "{before} → {after}");
        drop(file);
        assert!(!holders(std::slice::from_ref(&held))[0].iter().any(|p| p.pid == me), "closed: no longer held");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
