//! Moving to the Recycle Bin through the shell (`IFileOperation`, no
//! dialog), with a sink that pauses and stops it between the items the
//! shell reports and tells how far it is.

use std::cell::RefCell;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, IBindCtx};
use windows::Win32::UI::Shell::{
    COPYENGINE_E_ACCESS_DENIED_SRC, COPYENGINE_E_PATH_NOT_FOUND_SRC, COPYENGINE_E_RECYCLE_BIN_NOT_FOUND, COPYENGINE_E_RECYCLE_FORCE_NUKE,
    COPYENGINE_E_RECYCLE_PATH_TOO_LONG, COPYENGINE_E_RECYCLE_SIZE_TOO_BIG, COPYENGINE_E_SHARING_VIOLATION_SRC, COPYENGINE_E_USER_CANCELLED,
    FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NO_UI, FOF_WANTNUKEWARNING, FileOperation, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::core::{HRESULT, PCWSTR};
use windows_core::{ComObject, Ref, implement};

use super::context_menu::to_io;
use super::{com, path};
use crate::Control;

pub(crate) fn recycle(paths: &[PathBuf], control: &Arc<Control>) -> io::Result<()> {
    // Without a Recycle Bin for an item, the shell would delete it for
    // good: with this flag (and no dialog) it is refused instead.
    delete(paths, FOF_NO_UI | FOF_ALLOWUNDO | FOF_WANTNUKEWARNING, control)
}

/// Deletes `paths` in one shell operation with `flags`; stops are asked
/// before each item. What is not there any more is left out.
fn delete(paths: &[PathBuf], flags: FILEOPERATION_FLAGS, control: &Arc<Control>) -> io::Result<()> {
    let there: Vec<&PathBuf> = paths.iter().filter(|path| std::fs::symlink_metadata(path).is_ok()).collect();
    if there.is_empty() || control.is_cancelled() {
        return Ok(());
    }
    com::ensure_initialized();
    // SAFETY: plain COM calls on this thread, which `ensure_initialized`
    // put into an apartment; every pointer handed over outlives its call.
    let operation: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) }.map_err(to_io)?;
    // SAFETY: a valid operation; flags only.
    unsafe { operation.SetOperationFlags(flags) }.map_err(to_io)?;
    for path in there {
        let wide: Vec<u16> = path::shell_path(path)?.into_iter().chain([0]).collect();
        // SAFETY: `wide` is a NUL-terminated path, alive during the call.
        let item: IShellItem =
            unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>) }.map_err(|err| item_error(path, err.code()))?;
        // SAFETY: a valid item; no sink of its own.
        unsafe { operation.DeleteItem(&item, None) }.map_err(to_io)?;
    }
    let sink = ComObject::new(Sink { control: control.clone(), failures: RefCell::new(Vec::new()) });
    let sink_interface: IFileOperationProgressSink = sink.to_interface();
    // SAFETY: as above; the sink is detached again before it is read.
    let cookie = unsafe { operation.Advise(&sink_interface) }.map_err(to_io)?;
    // SAFETY: the operation with its items and the sink attached above.
    let performed = unsafe { operation.PerformOperations() };
    // SAFETY: a valid operation, done.
    let aborted = unsafe { operation.GetAnyOperationsAborted() }.map(|aborted| aborted.as_bool());
    // SAFETY: the cookie `Advise` gave for this operation.
    let _ = unsafe { operation.Unadvise(cookie) };
    // Stopped: what went is gone, the rest stays – no error.
    if control.is_cancelled() {
        return Ok(());
    }
    if let Some((path, code)) = sink.failures.borrow().first() {
        return Err(item_error(path, *code));
    }
    performed.map_err(to_io)?;
    if aborted.map_err(to_io)? {
        return Err(io::Error::other("not everything was deleted"));
    }
    Ok(())
}

/// `path: why` for an item the shell did not delete.
fn item_error(path: &std::path::Path, code: HRESULT) -> io::Error {
    // The copy engine's own codes have no text of the system's.
    let reason = match code {
        COPYENGINE_E_RECYCLE_FORCE_NUKE | COPYENGINE_E_RECYCLE_BIN_NOT_FOUND => "there is no Recycle Bin for it".to_string(),
        COPYENGINE_E_RECYCLE_SIZE_TOO_BIG => "too large for the Recycle Bin".to_string(),
        COPYENGINE_E_RECYCLE_PATH_TOO_LONG => "the path is too long for the Recycle Bin".to_string(),
        COPYENGINE_E_ACCESS_DENIED_SRC => "access denied".to_string(),
        COPYENGINE_E_SHARING_VIOLATION_SRC => "in use by another program".to_string(),
        COPYENGINE_E_PATH_NOT_FOUND_SRC => "not found".to_string(),
        code => match windows::core::Error::from(code).message() {
            message if message.is_empty() => format!("error {:#010x}", code.0 as u32),
            message => message,
        },
    };
    io::Error::other(format!("{}: {reason}", path.display()))
}

/// Asks the [`Control`] before each item and records what failed.
#[implement(IFileOperationProgressSink)]
struct Sink {
    control: Arc<Control>,
    failures: RefCell<Vec<(PathBuf, HRESULT)>>,
}

impl Sink {
    /// Before an item: waits while paused; stopped, the operation ends.
    fn stop(&self) -> windows::core::Result<()> {
        if self.control.stop_here() { Err(COPYENGINE_E_USER_CANCELLED.into()) } else { Ok(()) }
    }

    fn record(&self, item: Ref<'_, IShellItem>, result: HRESULT) {
        // Success codes include the copy engine's "children not processed".
        if result.is_ok() || self.control.is_cancelled() {
            return;
        }
        let path = item
            .as_ref()
            // SAFETY: a valid item; the name returned is ours to free.
            .and_then(|item| unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.ok())
            .map(|name| {
                // SAFETY: a NUL-terminated string the shell allocated, read once
                // and then freed here.
                let path = PathBuf::from(unsafe { name.to_string() }.unwrap_or_default());
                // SAFETY: allocated with CoTaskMemAlloc by the shell, not used after.
                unsafe { CoTaskMemFree(Some(name.0 as *const _)) };
                path
            })
            .unwrap_or_default();
        self.failures.borrow_mut().push((path, result));
    }
}

#[allow(non_snake_case)] // the method names are COM's
impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _result: HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _flags: u32, _item: Ref<'_, IShellItem>, _new_name: &PCWSTR) -> windows::core::Result<()> {
        self.stop()
    }
    fn PostRenameItem(&self, _flags: u32, item: Ref<'_, IShellItem>, _new_name: &PCWSTR, result: HRESULT, _new_item: Ref<'_, IShellItem>) -> windows::core::Result<()> {
        self.record(item, result);
        Ok(())
    }
    fn PreMoveItem(&self, _flags: u32, _item: Ref<'_, IShellItem>, _destination: Ref<'_, IShellItem>, _new_name: &PCWSTR) -> windows::core::Result<()> {
        self.stop()
    }
    fn PostMoveItem(
        &self,
        _flags: u32,
        item: Ref<'_, IShellItem>,
        _destination: Ref<'_, IShellItem>,
        _new_name: &PCWSTR,
        result: HRESULT,
        _new_item: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        self.record(item, result);
        Ok(())
    }
    fn PreCopyItem(&self, _flags: u32, _item: Ref<'_, IShellItem>, _destination: Ref<'_, IShellItem>, _new_name: &PCWSTR) -> windows::core::Result<()> {
        self.stop()
    }
    fn PostCopyItem(
        &self,
        _flags: u32,
        item: Ref<'_, IShellItem>,
        _destination: Ref<'_, IShellItem>,
        _new_name: &PCWSTR,
        result: HRESULT,
        _new_item: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        self.record(item, result);
        Ok(())
    }
    fn PreDeleteItem(&self, _flags: u32, _item: Ref<'_, IShellItem>) -> windows::core::Result<()> {
        self.stop()
    }
    fn PostDeleteItem(&self, _flags: u32, item: Ref<'_, IShellItem>, result: HRESULT, _new_item: Ref<'_, IShellItem>) -> windows::core::Result<()> {
        self.record(item, result);
        Ok(())
    }
    fn PreNewItem(&self, _flags: u32, _destination: Ref<'_, IShellItem>, _new_name: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _flags: u32,
        _destination: Ref<'_, IShellItem>,
        _new_name: &PCWSTR,
        _template_name: &PCWSTR,
        _attributes: u32,
        _result: HRESULT,
        _new_item: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, total: u32, so_far: u32) -> windows::core::Result<()> {
        self.control.set_progress(u64::from(so_far), u64::from(total));
        if self.control.is_cancelled() { Err(COPYENGINE_E_USER_CANCELLED.into()) } else { Ok(()) }
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    //! The same operation and sink as moving to the Recycle Bin, but
    //! without `FOF_ALLOWUNDO`: deleted for good, the real Recycle Bin is
    //! never touched.

    use super::{FOF_NO_UI, delete};
    use crate::Control;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn files(name: &str, n: usize) -> (PathBuf, Vec<PathBuf>) {
        let dir = std::env::temp_dir().join(format!("platzwart-recycle-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let paths: Vec<PathBuf> = (0..n).map(|i| dir.join(format!("{i:02}.txt"))).collect();
        for path in &paths {
            std::fs::write(path, "x").unwrap();
        }
        (dir, paths)
    }

    fn left(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    /// Deletes on a thread; returns once it waits, paused after `stops`.
    fn start_paused_after(paths: Vec<PathBuf>, stops: u64) -> (Arc<Control>, std::thread::JoinHandle<std::io::Result<()>>) {
        let control = Arc::new(Control::new());
        control.pause_after(stops);
        let worker = std::thread::spawn({
            let control = control.clone();
            move || delete(&paths, FOF_NO_UI, &control)
        });
        let until = Instant::now() + Duration::from_secs(20);
        while !control.is_paused() && !worker.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(control.is_paused(), "paused by itself");
        (control, worker)
    }

    /// Paused after three items, the shell waits; stopped then, the rest
    /// stays and that is no error.
    #[test]
    fn pauses_and_stops_between_items() {
        let (dir, paths) = files("stop", 20);
        let (control, worker) = start_paused_after(paths, 3);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(left(&dir), 17, "three went, then it waits");
        assert!(!worker.is_finished());
        control.cancel();
        worker.join().unwrap().unwrap();
        assert_eq!(left(&dir), 17, "stopped: the rest stays");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Resumed, it goes on to the end; how far it is, the sink told.
    #[test]
    fn resumed_it_goes_on() {
        let (dir, paths) = files("resume", 12);
        let (control, worker) = start_paused_after(paths, 2);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(left(&dir), 10);
        control.resume();
        worker.join().unwrap().unwrap();
        assert_eq!(left(&dir), 0, "all gone");
        let (done, total) = control.progress();
        assert!(total > 0 && done == total, "progress {done} / {total}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Cancelled before it starts, nothing goes; what is not there any more
    /// is no error.
    #[test]
    fn nothing_when_cancelled_first() {
        let (dir, mut paths) = files("first", 3);
        let control = Arc::new(Control::new());
        control.cancel();
        delete(&paths, FOF_NO_UI, &control).unwrap();
        assert_eq!(left(&dir), 3);
        paths.push(dir.join("gibt es nicht.txt"));
        delete(&paths, FOF_NO_UI, &Arc::new(Control::new())).unwrap();
        assert_eq!(left(&dir), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
