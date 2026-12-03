//! What a program calls itself: the description in its version resource.

use std::ffi::OsStr;
use std::path::Path;

use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};

use super::path::wide_nul;

pub(crate) fn program_name(path: &Path) -> Option<String> {
    let file = wide_nul(path.as_os_str())?;
    let mut handle = 0;
    // SAFETY: `file` is NUL-terminated UTF-16 and outlives the call.
    let size = unsafe { GetFileVersionInfoSizeW(file.as_ptr(), &mut handle) };
    if size == 0 {
        return None;
    }
    // Words, so the UTF-16 texts inside are aligned.
    let mut data = vec![0u32; (size as usize).div_ceil(4)];
    // SAFETY: `data` has room for the `size` bytes the call may write.
    if unsafe { GetFileVersionInfoW(file.as_ptr(), 0, size, data.as_mut_ptr().cast()) } == 0 {
        return None;
    }
    // The first language and code page the resource has texts in (its
    // length counts bytes).
    let (language, page) = match query(&data, r"\VarFileInfo\Translation") {
        Some((words, bytes)) if bytes >= 4 => (words[0], words[1]),
        _ => (0x0409, 0x04b0),
    };
    // A text's length counts UTF-16 words, the terminator included.
    let (text, len) = query(&data, &format!(r"\StringFileInfo\{language:04x}{page:04x}\FileDescription"))?;
    let text = String::from_utf16_lossy(&text[..len.min(text.len())]);
    let text = text.trim_end_matches('\0').trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The value at `path` in the version resource `data`: the words from
/// there to the end of `data`, and the length the resource gives.
fn query<'a>(data: &'a [u32], path: &str) -> Option<(&'a [u16], usize)> {
    let path = wide_nul(OsStr::new(path))?;
    let mut value = std::ptr::null_mut();
    let mut len = 0u32;
    // SAFETY: `data` is a version resource read by GetFileVersionInfoW;
    // what `value` points to lies within it.
    unsafe {
        if VerQueryValueW(data.as_ptr().cast(), path.as_ptr(), &mut value, &mut len) == 0 || value.is_null() {
            return None;
        }
        let start = value.cast::<u8>().offset_from(data.as_ptr().cast::<u8>());
        let end = data.len() * 4;
        if start < 0 || start as usize >= end || start % 2 != 0 {
            return None;
        }
        let words = std::slice::from_raw_parts(value.cast::<u16>(), (end - start as usize) / 2);
        Some((words, len as usize))
    }
}
