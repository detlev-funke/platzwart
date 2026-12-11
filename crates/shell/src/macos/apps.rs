//! "Open With" as the Finder offers it: the apps LaunchServices knows to
//! open the files (NSWorkspace), the default one first, as a submenu of the
//! context menu ([`crate::ShellMenu`]), with the Quick Actions and Services
//! that take the files (`services.rs`); the system's chooser for another
//! app ([`crate::open_with_dialog`]).

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSFileManager, NSString, NSURL};

use crate::MenuEntry;
use crate::services::Service;

/// Apps listed at most (a text file has dozens).
const MOST: usize = 40;
/// The first id of the services (the apps' are below).
const SERVICE_IDS: u32 = 1000;

/// The context menu of files on macOS: [`crate::OPEN_WITH`] with the apps
/// that open all of them, [`crate::QUICK_ACTIONS`] and [`crate::SERVICES`]
/// with those that take all of them.
pub(crate) struct ShellMenu {
    paths: Vec<PathBuf>,
    apps: Vec<PathBuf>,
    services: Vec<Service>,
    entries: Vec<MenuEntry>,
}

impl ShellMenu {
    pub(crate) fn new(paths: &[PathBuf], _window: isize) -> io::Result<Self> {
        let paths: Vec<PathBuf> = paths.iter().map(std::path::absolute).collect::<io::Result<_>>()?;
        let (default, others) = apps_for(&paths);
        let apps: Vec<PathBuf> = default.iter().cloned().chain(others).collect();
        let item = |ix: usize, app: &Path| MenuEntry::Item {
            id: ix as u32,
            label: display_name(app),
            icon: super::icons::icon_at(app, 32),
            enabled: true,
        };
        let mut inner: Vec<MenuEntry> = Vec::with_capacity(apps.len() + 1);
        for (ix, app) in apps.iter().enumerate() {
            // The default one apart from the others, as the Finder has it.
            if ix == 1 && default.is_some() {
                inner.push(MenuEntry::Separator);
            }
            inner.push(item(ix, app));
        }
        let mut entries = Vec::new();
        if !inner.is_empty() {
            entries.push(MenuEntry::Submenu { label: crate::OPEN_WITH.to_string(), icon: None, entries: inner });
        }
        let (quick_actions, others) = super::services::for_files(&paths);
        let mut services = Vec::new();
        for (label, list) in [(crate::QUICK_ACTIONS, quick_actions), (crate::SERVICES, others)] {
            let inner: Vec<MenuEntry> = list
                .iter()
                .enumerate()
                .map(|(ix, service)| MenuEntry::Item {
                    id: SERVICE_IDS + (services.len() + ix) as u32,
                    label: service.label.clone(),
                    icon: None,
                    enabled: true,
                })
                .collect();
            if !inner.is_empty() {
                entries.push(MenuEntry::Submenu { label: label.to_string(), icon: None, entries: inner });
            }
            services.extend(list);
        }
        Ok(Self { paths, apps, services, entries })
    }

    pub(crate) fn entries(&self) -> &[MenuEntry] {
        &self.entries
    }

    pub(crate) fn invoke(&self, id: u32, _window: isize) -> io::Result<()> {
        if let Some(ix) = id.checked_sub(SERVICE_IDS) {
            let service = self.services.get(ix as usize).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no such entry"))?;
            return super::services::perform(service, &self.paths);
        }
        let app = self.apps.get(id as usize).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no such entry"))?;
        open_in(app, &self.paths)
    }
}

/// The chooser of the system for an app, then the file opened in it;
/// nothing when cancelled.
pub(crate) fn open_with_dialog(path: &Path) -> io::Result<()> {
    let path = std::path::absolute(path)?;
    match crate::finder::choose_app()? {
        Some(app) => open_in(&app, &[path]),
        None => Ok(()),
    }
}

/// The chooser is always there.
pub(crate) fn has_open_with() -> bool {
    true
}

/// Opens `paths` in `app`, as the Finder does (`open -a`).
fn open_in(app: &Path, paths: &[PathBuf]) -> io::Result<()> {
    let out = Command::new("/usr/bin/open").arg("-a").arg(app).args(paths).stdin(Stdio::null()).output()?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(io::Error::other(if why.is_empty() { format!("{} did not open", app.display()) } else { why }))
}

/// The default app of the first path, if it opens all of them, and the
/// other apps that open all of them, by name.
fn apps_for(paths: &[PathBuf]) -> (Option<PathBuf>, Vec<PathBuf>) {
    autoreleasepool(|_| {
        let workspace = NSWorkspace::sharedWorkspace();
        let urls: Vec<_> = paths.iter().filter_map(NSURL::from_file_path).collect();
        if urls.is_empty() || urls.len() != paths.len() {
            return (None, Vec::new());
        }
        // All of them before macOS 12: only the default one.
        let all = |url: &NSURL| -> Vec<PathBuf> {
            if objc2::available!(macos = 12.0) {
                workspace.URLsForApplicationsToOpenURL(url).iter().filter_map(|app| app.to_file_path()).collect()
            } else {
                workspace.URLForApplicationToOpenURL(url).and_then(|app| app.to_file_path()).into_iter().collect()
            }
        };
        let mut apps = all(&urls[0]);
        for url in &urls[1..] {
            let these = all(url);
            apps.retain(|app| these.contains(app));
        }
        let mut seen = std::collections::HashSet::new();
        apps.retain(|app| seen.insert(app.clone()));
        let default = workspace.URLForApplicationToOpenURL(&urls[0]).and_then(|app| app.to_file_path()).filter(|app| apps.contains(app));
        apps.retain(|app| Some(app) != default.as_ref());
        let mut named: Vec<(String, PathBuf)> = apps.into_iter().map(|app| (display_name(&app).to_lowercase(), app)).collect();
        named.sort();
        named.truncate(MOST.saturating_sub(usize::from(default.is_some())));
        (default, named.into_iter().map(|(_, app)| app).collect())
    })
}

/// An app's name as the Finder shows it ("Vorschau" for Preview.app in
/// German, without ".app").
fn display_name(app: &Path) -> String {
    let fallback = || app.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let Some(path) = app.to_str() else { return fallback() };
    let name = autoreleasepool(|_| NSFileManager::defaultManager().displayNameAtPath(&NSString::from_str(path)).to_string());
    let name = name.strip_suffix(".app").map(str::to_string).unwrap_or(name);
    if name.trim().is_empty() { fallback() } else { name }
}
