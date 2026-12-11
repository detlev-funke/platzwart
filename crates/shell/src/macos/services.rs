//! The Services and Quick Actions that take files, as the Finder's context
//! menu offers them: read from the `NSServices` of the apps, services and
//! workflows in the usual folders (kept a minute), without those switched
//! off for the context menu in System Settings (`pbs`); asked for with
//! `NSPerformService`, the files on a pasteboard of their own.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::msg_send;
use objc2_app_kit::{NSPasteboard, NSPasteboardWriting};
use objc2_foundation::{NSArray, NSBundle, NSDictionary, NSNumber, NSString, NSURL, NSURLContentTypeKey, NSUserDefaults};
use objc2_uniform_type_identifiers::UTType;

use crate::services::{self, Declared, Service};

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    fn NSPerformService(item_name: &NSString, pboard: Option<&NSPasteboard>) -> Bool;
}

/// Where bundles with services lie (in the home folder too, the last two).
const FOLDERS: [&str; 9] = [
    "/System/Library/CoreServices",
    "/System/Library/Services",
    "/System/Applications",
    "/System/Applications/Utilities",
    "/Applications",
    "/Applications/Utilities",
    "/Library/Services",
    "Applications",
    "Library/Services",
];
/// Bundles that may declare services.
const BUNDLES: [&str; 3] = ["app", "service", "workflow"];
/// How long the services read are used before they are read again.
const FRESH: Duration = Duration::from_secs(60);

static READ: Mutex<Option<(Instant, Arc<Vec<Service>>)>> = Mutex::new(None);

/// All services that take files (read anew after a minute).
pub(super) fn all() -> Arc<Vec<Service>> {
    if let Ok(read) = READ.lock()
        && let Some((at, services)) = read.as_ref()
        && at.elapsed() < FRESH
    {
        return services.clone();
    }
    let services = Arc::new(read_all());
    if let Ok(mut read) = READ.lock() {
        *read = Some((Instant::now(), services.clone()));
    }
    services
}

/// The Quick Actions and the other services that take all of `paths`.
pub(super) fn for_files(paths: &[PathBuf]) -> (Vec<Service>, Vec<Service>) {
    let types: Vec<Vec<String>> = paths.iter().map(|path| types_of(path)).collect();
    services::arranged(all().iter().filter(|service| services::takes(service, &types)).cloned())
}

/// Asks for `service` with `paths` (blocks until it took them).
pub(super) fn perform(service: &Service, paths: &[PathBuf]) -> io::Result<()> {
    let urls: Vec<_> = paths
        .iter()
        .filter_map(NSURL::from_file_path)
        .map(ProtocolObject::<dyn NSPasteboardWriting>::from_retained)
        .collect();
    if urls.len() != paths.len() || urls.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "no files for the service"));
    }
    autoreleasepool(|_| {
        let board = NSPasteboard::pasteboardWithUniqueName();
        board.clearContents();
        let written = board.writeObjects(&NSArray::from_retained_slice(&urls));
        // SAFETY: AppKit's function, the name and a pasteboard alive during
        // the call.
        let done = written && unsafe { NSPerformService(&NSString::from_str(&service.name), Some(&board)) }.as_bool();
        // SAFETY: NSPasteboard's method; the pasteboard is not used again.
        let () = unsafe { msg_send![&*board, releaseGlobally] };
        if done { Ok(()) } else { Err(io::Error::other(format!("{} did not take the files", service.label))) }
    })
}

/// The Finder's "Get Info" window of `path` by its service – which needs no
/// permission to control the Finder.
pub(super) fn show_info(path: &Path) -> io::Result<()> {
    let services = all();
    let service = services::finder_info(&services).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the Finder offers no Show Info service"))?;
    perform(service, &[path.to_path_buf()])
}

/// The types `path` conforms to: its own and all above it
/// (`public.jpeg`, `public.image`, `public.data`, `public.item`, …).
fn types_of(path: &Path) -> Vec<String> {
    autoreleasepool(|_| {
        let Some(url) = NSURL::from_file_path(path) else { return Vec::new() };
        let mut value: Option<Retained<AnyObject>> = None;
        // SAFETY: NSURL's method with its key, answering a UTType.
        if unsafe { url.getResourceValue_forKey_error(&mut value, NSURLContentTypeKey) }.is_err() {
            return Vec::new();
        }
        let Some(ty) = value.as_deref().and_then(|value| value.downcast_ref::<UTType>()) else { return Vec::new() };
        let mut types = vec![ty.identifier().to_string()];
        types.extend(ty.supertypes().iter().map(|above| above.identifier().to_string()));
        types
    })
}

/// Reads every bundle's services, without those switched off.
fn read_all() -> Vec<Service> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut bundles = Vec::new();
    for folder in FOLDERS {
        let folder = if folder.starts_with('/') {
            PathBuf::from(folder)
        } else if let Some(home) = &home {
            home.join(folder)
        } else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(&folder) else { continue };
        bundles.extend(entries.flatten().map(|entry| entry.path()).filter(|path| {
            path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| BUNDLES.iter().any(|kind| kind.eq_ignore_ascii_case(ext)))
        }));
    }
    let off = switched_off();
    bundles.iter().flat_map(|bundle| read_bundle(bundle)).filter(|service| !off.contains(&service.key)).collect()
}

/// The services `bundle` declares that take files.
fn read_bundle(path: &Path) -> Vec<Service> {
    autoreleasepool(|_| {
        let Some(text) = path.to_str() else { return Vec::new() };
        let Some(bundle) = NSBundle::bundleWithPath(&NSString::from_str(text)) else { return Vec::new() };
        let Some(info) = bundle.infoDictionary() else { return Vec::new() };
        let Some(list) = info.objectForKey(&NSString::from_str("NSServices")) else { return Vec::new() };
        let Some(list) = list.downcast_ref::<NSArray>() else { return Vec::new() };
        let id = bundle
            .bundleIdentifier()
            .map(|id| id.to_string())
            .unwrap_or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
        let quick_action = path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("workflow"));
        list.iter()
            .filter_map(|entry| {
                let entry = entry.downcast_ref::<NSDictionary>()?;
                let declared = Declared {
                    menu: entry_in(entry, "NSMenuItem").and_then(|menu| menu.downcast_ref::<NSDictionary>().and_then(|menu| text_in(menu, "default"))),
                    message: text_in(entry, "NSMessage"),
                    file_types: entry_in(entry, "NSSendFileTypes").map(|types| texts(&types)),
                    send_types: entry_in(entry, "NSSendTypes").map(|types| texts(&types)).unwrap_or_default(),
                };
                let label = declared.menu.as_deref().map(|name| {
                    let name = NSString::from_str(name);
                    bundle.localizedStringForKey_value_table(&name, Some(&name), Some(&NSString::from_str("ServicesMenu"))).to_string()
                });
                services::service(&declared, &id, label, quick_action)
            })
            .collect()
    })
}

/// `dictionary[key]`.
fn entry_in(dictionary: &NSDictionary, key: &str) -> Option<Retained<AnyObject>> {
    dictionary.objectForKey(&NSString::from_str(key))
}

/// `dictionary[key]`, if it is text.
fn text_in(dictionary: &NSDictionary, key: &str) -> Option<String> {
    entry_in(dictionary, key).and_then(|value| value.downcast_ref::<NSString>().map(|text| text.to_string()))
}

/// The texts of an array (or one text).
fn texts(value: &AnyObject) -> Vec<String> {
    if let Some(text) = value.downcast_ref::<NSString>() {
        return vec![text.to_string()];
    }
    value
        .downcast_ref::<NSArray>()
        .map(|list| list.iter().filter_map(|item| item.downcast_ref::<NSString>().map(|text| text.to_string())).collect())
        .unwrap_or_default()
}

/// The services switched off for the context menu in System Settings
/// (Keyboard › Shortcuts › Services), by their key.
fn switched_off() -> Vec<String> {
    autoreleasepool(|_| {
        let Some(domain) = NSUserDefaults::standardUserDefaults().persistentDomainForName(&NSString::from_str("pbs")) else { return Vec::new() };
        let Some(status) = domain.objectForKey(&NSString::from_str("NSServicesStatus")) else { return Vec::new() };
        let Some(status) = status.downcast_ref::<NSDictionary>() else { return Vec::new() };
        let mut off = Vec::new();
        for key in status.allKeys().iter() {
            let (Some(name), Some(value)) = (key.downcast_ref::<NSString>(), status.objectForKey(&key)) else { continue };
            let Some(value) = value.downcast_ref::<NSDictionary>() else { continue };
            let shown = entry_in(value, "enabled_context_menu").and_then(|flag| flag.downcast_ref::<NSNumber>().map(NSNumber::boolValue));
            if shown == Some(false) {
                off.push(name.to_string());
            }
        }
        off
    })
}
