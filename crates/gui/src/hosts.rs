//! The remote hosts set up (SSH profiles): kept in `hosts.txt`; hosts of
//! `~/.ssh/config` can be taken over. Tests start without any and never save.

use std::sync::{LazyLock, Mutex};

use platzwart_remote::{Profile, profile};

static HOSTS: LazyLock<Mutex<Vec<Profile>>> = LazyLock::new(|| {
    let hosts = if cfg!(test) { Vec::new() } else { file().map(|f| profile::load(&f)).unwrap_or_default() };
    Mutex::new(hosts)
});

fn file() -> Option<std::path::PathBuf> {
    platzwart_core::browse::config_dir().map(|d| d.join("hosts.txt"))
}

pub fn all() -> Vec<Profile> {
    HOSTS.lock().map(|h| h.clone()).unwrap_or_default()
}

pub fn find(name: &str) -> Option<Profile> {
    all().into_iter().find(|p| p.name == name)
}

/// Replaces the hosts (the dialog's "Save"); of equal names the first counts.
pub fn set(hosts: Vec<Profile>) {
    let Ok(mut current) = HOSTS.lock() else { return };
    current.clear();
    for host in hosts {
        if !host.name.trim().is_empty() && !host.host.trim().is_empty() && !current.iter().any(|h| h.name == host.name) {
            current.push(host);
        }
    }
    if let Some(file) = file().filter(|_| !cfg!(test)) {
        let _ = profile::save(&file, &current);
    }
}

/// The hosts of `~/.ssh/config` (none in tests).
pub fn from_ssh_config() -> Vec<Profile> {
    if cfg!(test) {
        return Vec::new();
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(std::path::PathBuf::from).unwrap_or_default();
    std::fs::read_to_string(home.join(".ssh").join("config")).map(|text| profile::from_ssh_config(&text, &home)).unwrap_or_default()
}
