//! Mounting a share as the Finder's "Connect to Server" does, without the
//! Finder: NetFS (`NetFSMountURLSync`). Without a login the system finds
//! the password in the keychain or asks with its own dialog; with one it
//! is given (the password apart from the address) and no dialog shows.
//! Needs no permission to control another app.

use std::ffi::c_void;
use std::io;
use std::path::PathBuf;

use objc2::rc::{Retained, autoreleasepool};
use objc2_foundation::{NSArray, NSMutableDictionary, NSString, NSURL};

use crate::{Login, smbfs};

#[link(name = "NetFS", kind = "framework")]
unsafe extern "C" {
    /// CFURLRef, CFURLRef, CFStringRef, CFStringRef, CFMutableDictionaryRef,
    /// CFMutableDictionaryRef, CFArrayRef * (owned by the caller).
    fn NetFSMountURLSync(
        url: *const c_void,
        mountpath: *const c_void,
        user: *const c_void,
        passwd: *const c_void,
        open_options: *const c_void,
        mount_options: *const c_void,
        mountpoints: *mut *const c_void,
    ) -> i32;
}

/// `kNAUIOptionKey` and its values (`CFSTR` macros in NetFS.h).
const UI_OPTION: &str = "UIOption";
const ALLOW_UI: &str = "AllowUI";
const NO_UI: &str = "NoUI";

/// Mounts `share` of `host` (in `/Volumes`) – as `login`, or as the system
/// does – and tells where. Blocks while the system's dialog is open: call
/// it on a background thread.
pub(super) fn mount(host: &str, share: &str, login: Option<&Login>) -> io::Result<Vec<PathBuf>> {
    let address = smbfs::share_address(host, share, login);
    autoreleasepool(|_| {
        let url = NSURL::URLWithString(&NSString::from_str(&address))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("{address} is no address")))?;
        let ui = NSString::from_str(if login.is_some() { NO_UI } else { ALLOW_UI });
        let open_options = NSMutableDictionary::<NSString, NSString>::from_slices(&[&*NSString::from_str(UI_OPTION)], &[&*ui]);
        let user = login.map(|login| NSString::from_str(&login.user));
        let password = login.map(|login| NSString::from_str(&login.password));
        let raw = |text: &Option<Retained<NSString>>| text.as_ref().map_or(std::ptr::null(), |text| Retained::as_ptr(text).cast::<c_void>());
        let mut mountpoints: *const c_void = std::ptr::null();
        // SAFETY: Foundation's objects are their CoreFoundation types
        // (toll-free bridged), alive during the call; no mount path or
        // mount options (null: the defaults); the array answered is ours.
        let status = unsafe {
            NetFSMountURLSync(
                Retained::as_ptr(&url).cast(),
                std::ptr::null(),
                raw(&user),
                raw(&password),
                Retained::as_ptr(&open_options).cast(),
                std::ptr::null(),
                &mut mountpoints,
            )
        };
        // SAFETY: a CFArrayRef of CFStringRefs, owned (+1), or null.
        let mountpoints = unsafe { Retained::<NSArray<NSString>>::from_raw(mountpoints.cast_mut().cast()) };
        if let Some(error) = smbfs::mount_error(status) {
            return Err(error);
        }
        Ok(mountpoints.map(|points| points.iter().map(|point| PathBuf::from(point.to_string())).collect()).unwrap_or_default())
    })
}
