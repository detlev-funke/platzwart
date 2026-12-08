//! LocalSend in the app: devices nearby, sending to them, offers from them.
//! Started on request only (it listens on the network – Windows may ask
//! about the firewall then). Received files go to the Downloads folder.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui_kit::*;
use platzwart_core::{format, settings};
use platzwart_localsend::{Config, Device, Event, Identity, Node, Offer};

pub enum NearbyEvent {
    /// A device offers files: the app asks the user ([`Nearby::answer`]).
    Offer(Offer),
    /// Something to tell in the status bar – of the window that sent, or
    /// (`None`) of the one in front.
    Message { text: String, to: Option<AnyWindowHandle> },
    /// Files arrived in this folder.
    Received(PathBuf),
}

impl EventEmitter<NearbyEvent> for Nearby {}

/// LocalSend of this process, shared by all its windows.
struct Shared(Entity<Nearby>);

impl Global for Shared {}

pub struct Nearby {
    node: Option<Arc<Node>>,
    devices: Vec<Device>,
    /// Bytes sent of the transfer running, if one runs.
    sending: Option<Arc<AtomicU64>>,
    pub failed: Option<String>,
    _events: Option<Task<()>>,
    /// The answers given to offers (tests: there is no node).
    #[cfg(test)]
    pub answers: std::cell::RefCell<Vec<(u64, bool)>>,
}

impl Nearby {
    /// LocalSend for all windows: one port, one list of devices, started
    /// once (on request, in any window).
    pub fn shared(cx: &mut App) -> Entity<Nearby> {
        if let Some(shared) = cx.try_global::<Shared>() {
            return shared.0.clone();
        }
        let nearby = cx.new(|_| Nearby::new());
        cx.set_global(Shared(nearby.clone()));
        nearby
    }

    fn new() -> Self {
        Self {
            node: None,
            devices: Vec::new(),
            sending: None,
            failed: None,
            _events: None,
            #[cfg(test)]
            answers: Default::default(),
        }
    }

    pub fn is_running(&self) -> bool {
        self.node.is_some()
    }

    pub fn devices(&self) -> &[Device] {
        &self.devices
    }

    pub fn name(&self) -> Option<String> {
        self.node.as_ref().map(|n| n.info().alias.clone())
    }

    /// Starts listening and looking for devices (once).
    pub fn start(&mut self, cx: &mut Context<Self>) {
        if self.node.is_some() {
            self.search();
            return;
        }
        let config = match config() {
            Ok(config) => config,
            Err(err) => {
                self.failed = Some(err.to_string());
                return cx.notify();
            }
        };
        // The usual port; if another LocalSend holds it, any other.
        let node = Node::start(config.clone()).or_else(|_| Node::start(Config { port: 0, ..config }));
        match node {
            Ok(node) => {
                let node = Arc::new(node);
                let events = node.events();
                self._events = Some(cx.spawn(async move |this, cx| {
                    while let Ok(event) = events.recv().await {
                        if this.update(cx, |this, cx| this.on_event(event, cx)).is_err() {
                            break;
                        }
                    }
                }));
                self.node = Some(node);
                self.failed = None;
            }
            Err(err) => self.failed = Some(err.to_string()),
        }
        cx.notify();
    }

    /// Announces again (devices answer).
    pub fn search(&self) {
        if let Some(node) = &self.node {
            node.announce();
        }
    }

    fn on_event(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Device(device) => {
                self.devices.retain(|d| d.info.fingerprint != device.info.fingerprint);
                self.devices.push(device);
                self.devices.sort_by_cached_key(|d| d.info.alias.to_lowercase());
            }
            Event::Offer(offer) => cx.emit(NearbyEvent::Offer(offer)),
            Event::Received { path, .. } => {
                if let Some(folder) = path.parent() {
                    cx.emit(NearbyEvent::Received(folder.to_path_buf()));
                }
            }
            Event::Finished { files } => {
                let text = trn!(files, "{n} file received (LocalSend)", "{n} files received (LocalSend)");
                cx.emit(NearbyEvent::Message { text, to: None });
            }
        }
        cx.notify();
    }

    pub fn answer(&self, offer: u64, accept: bool) {
        #[cfg(test)]
        self.answers.borrow_mut().push((offer, accept));
        if let Some(node) = &self.node {
            node.answer(offer, accept);
        }
    }

    /// Sends `files` to the device with this fingerprint (it is asked first);
    /// how it goes is told in the window `from`.
    pub fn send(&mut self, fingerprint: &str, files: Vec<PathBuf>, from: AnyWindowHandle, cx: &mut Context<Self>) {
        let (Some(node), Some(device)) = (self.node.clone(), self.devices.iter().find(|d| d.info.fingerprint == fingerprint).cloned()) else { return };
        if files.is_empty() {
            return;
        }
        let sent = Arc::new(AtomicU64::new(0));
        self.sending = Some(sent.clone());
        let alias = device.info.alias.clone();
        cx.emit(NearbyEvent::Message { text: tr!("Sending to {device} – waiting for its answer …", device = alias), to: Some(from) });
        let job = cx.background_executor().spawn(async move { node.send(&device, &files, &|n| sent.store(n, Ordering::Relaxed)) });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |this, cx| {
                let bytes = this.sending.take().map_or(0, |s| s.load(Ordering::Relaxed));
                let message = match result {
                    Ok(files) => trn!(files, "{n} file sent to {device} ({size})", "{n} files sent to {device} ({size})", device = alias, size = format::bytes(bytes)),
                    Err(platzwart_localsend::Error::Declined) => tr!("{device} declined.", device = alias),
                    Err(err) => tr!("Not sent to {device}: {error}", device = alias, error = err),
                };
                cx.emit(NearbyEvent::Message { text: message, to: Some(from) });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

/// The certificate (kept, so the fingerprint stays), this computer's name,
/// the Downloads folder.
fn config() -> std::io::Result<Config> {
    let (Some(cert), Some(key)) = (settings::path("localsend-zertifikat.pem"), settings::path("localsend-schluessel.pem")) else {
        return Err(std::io::Error::other("no settings folder"));
    };
    let identity = match (std::fs::read_to_string(&cert), std::fs::read_to_string(&key)) {
        (Ok(cert_pem), Ok(key_pem)) => Identity { cert_pem, key_pem },
        _ => {
            let identity = Identity::generate()?;
            if let Some(dir) = cert.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&cert, &identity.cert_pem)?;
            std::fs::write(&key, &identity.key_pem)?;
            identity
        }
    };
    let alias = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_else(|_| "Platzwart".into());
    Ok(Config {
        alias,
        identity,
        bind: std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
        port: platzwart_localsend::PORT,
        multicast: true,
        download_dir: downloads(),
    })
}

/// The user's Downloads folder.
pub fn downloads() -> PathBuf {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default();
    home.join("Downloads")
}
