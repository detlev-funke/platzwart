//! The Services of macOS – and the Quick Actions among them – as their
//! bundles declare them (`NSServices` in their Info.plist): which take
//! files, of which types, by which name they are asked for and shown.
//! Compiled for its tests everywhere; the macOS backend reads the bundles
//! and asks for a service (`macos/services.rs`).

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

/// One entry of a bundle's `NSServices`, as declared.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Declared {
    /// `NSMenuItem` › `default`: the name it is asked for by
    /// (`NSPerformService`); a `/` before the entry of a submenu.
    pub menu: Option<String>,
    /// `NSMessage`.
    pub message: Option<String>,
    /// `NSSendFileTypes`: the types of files it takes (UTIs).
    pub file_types: Option<Vec<String>>,
    /// `NSSendTypes`: the pasteboard types it takes.
    pub send_types: Vec<String>,
}

/// A service that takes files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Service {
    /// What it is asked for by.
    pub name: String,
    /// What it is shown as.
    pub label: String,
    /// The types of files it takes; empty: any file or folder.
    pub file_types: Vec<String>,
    /// Made with Automator or Shortcuts (a workflow): a Quick Action.
    pub quick_action: bool,
    /// How the system's list of services switched on and off knows it
    /// (`pbs.plist`): "bundle - name - message".
    pub key: String,
}

/// Pasteboard types that are files.
const FILES: [&str; 2] = ["NSFilenamesPboardType", "public.file-url"];

/// The service `declared` in the bundle `bundle_id`, if it takes files;
/// `label` as the bundle translates its name, else the name's last part.
pub(crate) fn service(declared: &Declared, bundle_id: &str, label: Option<String>, quick_action: bool) -> Option<Service> {
    let name = declared.menu.as_deref().map(str::trim).filter(|name| !name.is_empty())?;
    let file_types = match &declared.file_types {
        Some(types) => types.iter().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect(),
        None if declared.send_types.iter().any(|t| FILES.contains(&t.as_str())) => Vec::new(),
        None => return None,
    };
    let label = label.map(|label| label.trim().to_string()).filter(|label| !label.is_empty() && label != name).unwrap_or_else(|| last_part(name));
    let message = declared.message.as_deref().unwrap_or_default();
    Some(Service { name: name.to_string(), label, file_types, quick_action, key: format!("{bundle_id} - {name} - {message}") })
}

/// "Finder/Show Info" → "Show Info".
fn last_part(name: &str) -> String {
    name.rsplit('/').next().unwrap_or(name).trim().to_string()
}

/// Whether `service` takes all of these files: each given by the types
/// it conforms to (its own and all above it).
pub(crate) fn takes(service: &Service, files: &[Vec<String>]) -> bool {
    !files.is_empty()
        && files.iter().all(|types| {
            service.file_types.is_empty() || service.file_types.iter().any(|wanted| types.iter().any(|ty| ty.eq_ignore_ascii_case(wanted)))
        })
}

/// The services for the menu: the Quick Actions and the others, each by
/// label, one each name.
pub(crate) fn arranged(services: impl IntoIterator<Item = Service>) -> (Vec<Service>, Vec<Service>) {
    let mut all: Vec<Service> = services.into_iter().collect();
    all.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()).then_with(|| a.name.cmp(&b.name)));
    let mut seen = std::collections::HashSet::new();
    all.retain(|service| seen.insert(service.name.clone()));
    all.into_iter().partition(|service| service.quick_action)
}

/// The Finder's "Show Info" among `services` (Get Info of the files on the
/// pasteboard).
pub(crate) fn finder_info(services: &[Service]) -> Option<&Service> {
    let finder = |service: &&Service| service.key.starts_with("com.apple.finder - ");
    services
        .iter()
        .filter(finder)
        .find(|service| service.name.ends_with("Show Info"))
        .or_else(|| services.iter().filter(finder).find(|service| service.name.contains("Info")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared(menu: &str, file_types: Option<&[&str]>, send_types: &[&str]) -> Declared {
        Declared {
            menu: Some(menu.into()),
            message: Some("run".into()),
            file_types: file_types.map(|types| types.iter().map(|t| t.to_string()).collect()),
            send_types: send_types.iter().map(|t| t.to_string()).collect(),
        }
    }

    /// Files by their types or by a file pasteboard type; text only is
    /// not one; a label of its own, else the name's last part.
    #[test]
    fn services_that_take_files() {
        let folders = service(&declared("Terminal/New Terminal at Folder", Some(&["public.folder"]), &[]), "com.apple.Terminal", None, false).unwrap();
        assert_eq!(folders.label, "New Terminal at Folder");
        assert_eq!(folders.file_types, ["public.folder"]);
        assert_eq!(folders.key, "com.apple.Terminal - Terminal/New Terminal at Folder - run");
        let any = service(&declared("Finder/Show Info", None, &["NSFilenamesPboardType"]), "com.apple.finder", Some("Show Info in Finder".into()), false).unwrap();
        assert!(any.file_types.is_empty());
        assert_eq!(any.label, "Show Info in Finder");
        assert!(service(&declared("Look Up in Dictionary", None, &["NSStringPboardType"]), "com.apple.Dictionary", None, false).is_none());
        assert!(service(&Declared::default(), "x", None, false).is_none());
        let same = service(&declared("Bilder verkleinern", Some(&["public.image"]), &[]), "com.apple.Automator.Bilder", Some("Bilder verkleinern".into()), true).unwrap();
        assert_eq!(same.label, "Bilder verkleinern");
        assert!(same.quick_action);
    }

    /// Every file must be of a type it takes; with none named, any file.
    #[test]
    fn which_files_it_takes() {
        let images = service(&declared("Resize", Some(&["public.image"]), &[]), "a", None, true).unwrap();
        let photo = vec!["public.jpeg".to_string(), "public.image".to_string(), "public.data".to_string(), "public.item".to_string()];
        let text = vec!["public.plain-text".to_string(), "public.text".to_string(), "public.item".to_string()];
        assert!(takes(&images, std::slice::from_ref(&photo)));
        assert!(!takes(&images, &[photo.clone(), text.clone()]));
        assert!(!takes(&images, &[]));
        let any = service(&declared("Open", None, &["public.file-url"]), "b", None, false).unwrap();
        assert!(takes(&any, &[photo, text]));
    }

    /// Quick Actions apart, each list by label; a name only once.
    #[test]
    fn arranged_for_the_menu() {
        let make = |name: &str, quick: bool| service(&declared(name, None, &["public.file-url"]), "b", None, quick).unwrap();
        let (quick, others) = arranged([make("zippen", true), make("Mail/Send File", false), make("Bilder", true), make("Mail/Send File", false)]);
        assert_eq!(quick.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), ["Bilder", "zippen"]);
        assert_eq!(others.len(), 1);
    }

    /// The Finder's own "Show Info", not another app's.
    #[test]
    fn the_finders_info() {
        let make = |bundle: &str, name: &str| service(&declared(name, None, &["public.file-url"]), bundle, None, false).unwrap();
        let services = [make("com.example.tool", "Tool/Show Info"), make("com.apple.finder", "Finder/Reveal"), make("com.apple.finder", "Finder/Show Info")];
        assert_eq!(finder_info(&services).map(|s| s.name.as_str()), Some("Finder/Show Info"));
        assert!(finder_info(&services[..2]).is_none());
    }
}
