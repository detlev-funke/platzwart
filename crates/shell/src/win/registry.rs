//! The current user's registry (`HKEY_CURRENT_USER`): string values only,
//! all an app needs to put itself into Explorer's menus and verbs.

use std::io;

use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};

use super::path::{invalid_input, wide_nul};

fn wide(s: &str) -> io::Result<Vec<u16>> {
    wide_nul(s.as_ref()).ok_or_else(|| invalid_input("contains a NUL character"))
}

/// A value name, or null for the key's default value.
fn name(value: Option<&str>) -> io::Result<Option<Vec<u16>>> {
    value.map(wide).transpose()
}

fn pointer(name: &Option<Vec<u16>>) -> *const u16 {
    name.as_ref().map_or(std::ptr::null(), |n| n.as_ptr())
}

fn status(status: u32) -> io::Result<()> {
    if status == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(status as i32)) }
}

pub(crate) fn get(key: &str, value: Option<&str>) -> Option<String> {
    let key = wide(key).ok()?;
    let name = name(value).ok()?;
    let mut buffer = vec![0u16; 2048];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: the buffer holds `size` bytes; the other pointers are valid,
    // NUL-terminated UTF-16 or null.
    let result = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), pointer(&name), RRF_RT_REG_SZ, std::ptr::null_mut(), buffer.as_mut_ptr().cast(), &mut size)
    };
    (result == 0).then(|| {
        let len = (size as usize / 2).saturating_sub(1);
        String::from_utf16_lossy(&buffer[..len])
    })
}

pub(crate) fn set(key: &str, value: Option<&str>, data: &str) -> io::Result<()> {
    let (key, data) = (wide(key)?, wide(data)?);
    let name = name(value)?;
    // SAFETY: all pointers are valid, NUL-terminated UTF-16 (or null for
    // the default value) for the call.
    status(unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), pointer(&name), REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32)
    })
}

pub(crate) fn delete_value(key: &str, value: Option<&str>) -> io::Result<()> {
    let key = wide(key)?;
    let name = name(value)?;
    // SAFETY: valid NUL-terminated UTF-16; a null value name is the default value.
    status(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), pointer(&name)) })
}

pub(crate) fn delete_tree(key: &str) -> io::Result<()> {
    let key = wide(key)?;
    // SAFETY: valid NUL-terminated UTF-16.
    status(unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) })
}

pub(crate) fn associations_changed() {
    // SAFETY: SHCNE_ASSOCCHANGED takes no items.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, std::ptr::null(), std::ptr::null()) };
}
