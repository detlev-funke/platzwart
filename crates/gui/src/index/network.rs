//! The network in the index (see `platzwart_core::network`): finds the
//! computers and their shares on threads of their own and puts them into
//! the tree, reads the folders there one level at a time when they are
//! opened, and follows a typed UNC path step by step until its folder is in
//! the tree – or says why it cannot be reached.
//!
//! What asks the network and what reads a folder can be swapped (tests do
//! that: they never touch the network).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};

use platzwart_core::network::{self, UncPath};
use platzwart_core::{DirState, FsTree, NodeId, Scanner, scan};
pub use platzwart_shell::Login;

/// A question to the network, answered on a thread of its own.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Ask {
    /// The computers in the network.
    Computers,
    /// The shares of a computer.
    Shares(String),
    /// Whether `\\server\share` is there (one not listed: hidden, or typed).
    Share(String, String),
    /// Where the files of `\\server\share` can be read, once the user may
    /// (see `Network::mounting`) – on Linux once GVfs has mounted it.
    Mount(String, String),
    /// Log in to the share – or (`None`) to the computer, for its shares.
    LogIn(String, Option<String>, Login),
}

/// The answer to an [`Ask`].
#[derive(Debug)]
pub enum Found {
    Computers(Vec<String>),
    Shares(String, Result<Vec<String>, Failure>),
    Share(String, String, Result<(), Failure>),
    Mounted(String, String, Result<PathBuf, Failure>),
    /// Where the share's files lie, if it was one.
    LoggedIn(String, Option<String>, Result<Option<PathBuf>, Failure>),
}

/// Why the network said no: the system's words, and whether a login (or
/// another one) would let the user in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub message: String,
    pub login: bool,
}

impl Failure {
    /// One a login would get past.
    #[cfg(test)]
    pub fn login(message: &str) -> Self {
        Failure { message: message.into(), login: true }
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Failure { message: message.into(), login: false }
    }
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        Failure { login: platzwart_shell::wants_login(&error), message: error.to_string() }
    }
}

/// What a login would do for a place that could not be reached.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Wants {
    /// Nothing: it is not there, or does not answer.
    #[default]
    Nothing,
    /// It wants a user name and password.
    Login,
    /// The login given was not taken.
    OtherLogin,
}

/// A place in the network that could not be reached: why (the system's
/// words), or `None` if it is not there – and whether a login would help.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trouble {
    pub path: PathBuf,
    pub error: Option<String>,
    pub wants: Wants,
}

impl Trouble {
    /// Not there.
    pub fn missing(path: PathBuf) -> Self {
        Trouble { path, error: None, wants: Wants::Nothing }
    }

    /// `failure` there – after a login given (`logged_in`), or not.
    pub fn failed(path: PathBuf, failure: Failure, logged_in: bool) -> Self {
        let wants = match (failure.login, logged_in) {
            (false, _) => Wants::Nothing,
            (true, false) => Wants::Login,
            (true, true) => Wants::OtherLogin,
        };
        Trouble { path, error: Some(failure.message), wants }
    }
}

/// Asks the network (on a thread of its own), answers through the sender.
pub type Asker = Box<dyn Fn(Ask, Sender<Found>)>;
/// Reads a folder that waits to be opened (see `scan::list_on_demand`).
pub type Lister = Box<dyn Fn(&mut FsTree, NodeId) -> Option<Scanner>>;

/// How far the search for computers is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Search {
    NotYet,
    Running,
    Done,
}

pub struct Network {
    tx: Sender<Found>,
    rx: Receiver<Found>,
    ask: Asker,
    list: Lister,
    /// Questions asked and not answered yet (names in lower case).
    open: HashSet<Ask>,
    /// The computers were looked for (once; F5 looks again).
    searched: bool,
    /// Computers whose shares were listed (lower case).
    listed: HashSet<String>,
    /// Paths to go to, not in the tree yet.
    wanted: Vec<UncPath>,
    /// Shares are checked (the user may read them – else a login is
    /// wanted) and mounted before they are read, and read where they are
    /// mounted: on Linux where GVfs has them, on Windows at their UNC paths.
    mount: bool,
    /// Paths to go to once a login went through: computer, share (lower
    /// case) and the path.
    after_login: Vec<(String, Option<String>, UncPath)>,
    /// Places logged in to since asked last (see `take_logged_in`).
    logged_in: Vec<PathBuf>,
}

impl Default for Network {
    fn default() -> Self {
        Self::new()
    }
}

impl Network {
    /// Asks the real network – except in tests, where nothing is asked.
    pub fn new() -> Self {
        if cfg!(test) {
            Self::with(Box::new(|_, _| {}), Box::new(|_, _| None))
        } else {
            Self::with(Box::new(ask_in_background), Box::new(|tree, node| scan::list_on_demand(tree, &[node]))).mounting(true)
        }
    }

    pub fn with(ask: Asker, list: Lister) -> Self {
        let (tx, rx) = channel();
        Self {
            tx,
            rx,
            ask,
            list,
            open: HashSet::new(),
            searched: false,
            listed: HashSet::new(),
            wanted: Vec::new(),
            mount: false,
            after_login: Vec::new(),
            logged_in: Vec::new(),
        }
    }

    /// The places logged in to since asked last: `\\server` or
    /// `\\server\share`.
    pub fn take_logged_in(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.logged_in)
    }

    /// Whether shares are checked and mounted before they are read.
    pub fn mounting(mut self, mount: bool) -> Self {
        self.mount = mount;
        self
    }

    /// Whether the share `node` still has to be mounted before it can be
    /// read: computer and share then.
    fn to_mount(&self, tree: &FsTree, node: NodeId) -> Option<(String, String)> {
        if !self.mount || tree.network_depth(node) != Some(2) {
            return None;
        }
        let server = tree.name(tree.node(node).parent).to_string();
        let share = tree.name(node).to_string();
        tree.share_mount(&server, &share).is_none().then_some((server, share))
    }

    pub fn search(&self) -> Search {
        if self.open.contains(&Ask::Computers) {
            Search::Running
        } else if self.searched {
            Search::Done
        } else {
            Search::NotYet
        }
    }

    /// Whether a question is still out (or a path still looked for).
    pub fn busy(&self) -> bool {
        !self.open.is_empty() || !self.wanted.is_empty()
    }

    fn ask(&mut self, question: Ask) {
        let key = match &question {
            Ask::Computers => Ask::Computers,
            Ask::Shares(server) => Ask::Shares(server.to_lowercase()),
            Ask::Share(server, share) => Ask::Share(server.to_lowercase(), share.to_lowercase()),
            Ask::Mount(server, share) => Ask::Mount(server.to_lowercase(), share.to_lowercase()),
            Ask::LogIn(server, share, _) => login_key(server, share.as_deref()),
        };
        if self.open.insert(key) {
            (self.ask)(question, self.tx.clone());
        }
    }

    /// Logs in to the share `share` of `server` (or to the computer, for
    /// its shares) as `login` – and goes on to `then` once it went through
    /// (see [`Network::apply`]). What the login does not get past comes as
    /// a trouble (`Wants::OtherLogin`).
    pub fn log_in(&mut self, server: String, share: Option<String>, login: Login, then: Option<UncPath>) {
        if let Some(path) = then {
            self.after_login.push((server.to_lowercase(), share.as_deref().map(str::to_lowercase), path));
        }
        self.ask(Ask::LogIn(server, share, login));
    }

    /// `node` was opened or unfolded: the network looks for its computers
    /// (the first time), a computer for its shares, a folder waiting to be
    /// read is read – with the scanner returned.
    pub fn open(&mut self, tree: &mut FsTree, node: NodeId) -> Option<Scanner> {
        match tree.network_depth(node) {
            Some(0) => {
                if !self.searched {
                    self.searched = true;
                    self.ask(Ask::Computers);
                }
                None
            }
            Some(1) => {
                let server = tree.name(node).to_string();
                if !self.listed.contains(&server.to_lowercase()) {
                    self.ask(Ask::Shares(server));
                }
                None
            }
            // Linux: read once mounted (see `apply`).
            Some(2) if self.mount && tree.node(node).on_demand => match self.to_mount(tree, node) {
                Some((server, share)) => {
                    self.ask(Ask::Mount(server, share));
                    None
                }
                None => (self.list)(tree, node),
            },
            _ if tree.node(node).on_demand => (self.list)(tree, node),
            _ => None,
        }
    }

    /// F5 on `node`: the network looks for computers again, a computer for
    /// its shares. `false` for anything else (read again like any folder).
    pub fn refresh(&mut self, tree: &FsTree, node: NodeId) -> bool {
        match tree.network_depth(node) {
            Some(0) => {
                self.searched = true;
                self.ask(Ask::Computers);
                true
            }
            Some(1) => {
                self.ask(Ask::Shares(tree.name(node).to_string()));
                true
            }
            _ => false,
        }
    }

    /// Go to `path`: what is missing on the way is looked for, step by
    /// step (see [`Network::apply`]).
    pub fn reach(&mut self, tree: &mut FsTree, path: UncPath) -> (Vec<Scanner>, Vec<Trouble>) {
        if !self.wanted.contains(&path) {
            self.wanted.push(path);
        }
        self.advance(tree)
    }

    /// Puts what the network answered into `tree` and goes on towards the
    /// paths wanted. Returns the scanners started and what cannot be reached.
    pub fn apply(&mut self, tree: &mut FsTree) -> (Vec<Scanner>, Vec<Trouble>) {
        let (mut scanners, mut troubles) = (Vec::new(), Vec::new());
        while let Ok(found) = self.rx.try_recv() {
            match found {
                Found::Computers(names) => {
                    self.open.remove(&Ask::Computers);
                    if let Some(network) = tree.network() {
                        tree.add_on_demand(network, &names);
                        respell(tree, network, &names);
                    }
                }
                Found::Shares(server, result) => {
                    self.open.remove(&Ask::Shares(server.to_lowercase()));
                    match result {
                        Ok(shares) => {
                            self.listed.insert(server.to_lowercase());
                            if let Some(computer) = computer(tree, &server) {
                                tree.add_on_demand(computer, &shares);
                                respell(tree, computer, &shares);
                            }
                        }
                        Err(failure) => troubles.push(Trouble::failed(PathBuf::from(format!(r"\\{server}")), failure, false)),
                    }
                }
                Found::Share(server, share, result) => {
                    self.open.remove(&Ask::Share(server.to_lowercase(), share.to_lowercase()));
                    match result {
                        Ok(()) => {
                            if let Some(computer) = computer(tree, &server) {
                                tree.add_on_demand(computer, &[share]);
                            }
                        }
                        Err(failure) => troubles.push(Trouble::failed(PathBuf::from(format!(r"\\{server}\{share}")), failure, false)),
                    }
                }
                Found::Mounted(server, share, result) => {
                    self.open.remove(&Ask::Mount(server.to_lowercase(), share.to_lowercase()));
                    let unc = PathBuf::from(format!(r"\\{server}\{share}"));
                    match result {
                        Ok(mount) => {
                            tree.set_share_mount(&server, &share, mount);
                            // It was opened: now it is read.
                            if let Some(node) = tree.find_path(&unc)
                                && tree.node(node).on_demand
                            {
                                scanners.extend((self.list)(tree, node));
                            }
                        }
                        Err(failure) => troubles.push(Trouble::failed(unc, failure, false)),
                    }
                }
                Found::LoggedIn(server, share, result) => {
                    self.open.remove(&login_key(&server, share.as_deref()));
                    let place = match &share {
                        Some(share) => PathBuf::from(format!(r"\\{server}\{share}")),
                        None => PathBuf::from(format!(r"\\{server}")),
                    };
                    let key = (server.to_lowercase(), share.as_deref().map(str::to_lowercase));
                    let then: Vec<UncPath> = self
                        .after_login
                        .extract_if(.., |(s, sh, _)| (&*s, &*sh) == (&key.0, &key.1))
                        .map(|(_, _, path)| path)
                        .collect();
                    match result {
                        Ok(mount) => {
                            match &share {
                                // Its shares, now that it lists them.
                                None => {
                                    self.listed.remove(&key.0);
                                    self.ask(Ask::Shares(server.clone()));
                                }
                                Some(share) => {
                                    if let Some(computer) = computer(tree, &server) {
                                        tree.add_on_demand(computer, std::slice::from_ref(share));
                                    }
                                    if let Some(mount) = mount {
                                        tree.set_share_mount(&server, share, mount);
                                    }
                                    if let Some(node) = tree.find_path(&place)
                                        && tree.node(node).on_demand
                                    {
                                        scanners.extend((self.list)(tree, node));
                                    }
                                }
                            }
                            for path in then {
                                if !self.wanted.contains(&path) {
                                    self.wanted.push(path);
                                }
                            }
                            self.logged_in.push(place);
                        }
                        Err(failure) => troubles.push(Trouble::failed(place, failure, true)),
                    }
                }
            }
        }
        // What lies below a place that cannot be reached is not looked for.
        self.wanted.retain(|w| !troubles.iter().any(|t| below(w, &t.path)));
        let (more_scanners, more) = self.advance(tree);
        scanners.extend(more_scanners);
        troubles.extend(more);
        (scanners, troubles)
    }

    fn advance(&mut self, tree: &mut FsTree) -> (Vec<Scanner>, Vec<Trouble>) {
        let (mut scanners, mut troubles) = (Vec::new(), Vec::new());
        for path in std::mem::take(&mut self.wanted) {
            loop {
                match self.step(tree, &path) {
                    Step::Again => continue,
                    Step::Wait(scanner) => {
                        scanners.extend(scanner);
                        self.wanted.push(path);
                    }
                    Step::There => {}
                    Step::Missing => troubles.push(Trouble::missing(path.path())),
                }
                break;
            }
        }
        (scanners, troubles)
    }

    /// One step towards `path`: what is missing first is looked for.
    fn step(&mut self, tree: &mut FsTree, path: &UncPath) -> Step {
        let Some(mut id) = tree.network() else { return Step::Missing };
        for (depth, part) in path.parts().iter().enumerate() {
            let key = part.to_lowercase();
            if let Some(child) = tree.live_children(id).find(|&c| tree.name(c).to_lowercase() == key) {
                id = child;
                continue;
            }
            let node = tree.node(id);
            return match depth {
                // The computer: whether the share is there tells it, too (a
                // computer may not list its shares to everyone).
                0 => {
                    match path.share() {
                        Some(share) => self.ask(Ask::Share(part.clone(), share.to_string())),
                        None => self.ask(Ask::Shares(part.clone())),
                    }
                    Step::Wait(None)
                }
                // A share it does not list (hidden, or not listed yet).
                1 => {
                    self.ask(Ask::Share(tree.name(id).to_string(), part.clone()));
                    Step::Wait(None)
                }
                // A folder on a share still to be mounted (Linux): that first.
                2 if let Some((server, share)) = self.to_mount(tree, id) => {
                    self.ask(Ask::Mount(server, share));
                    Step::Wait(None)
                }
                // A folder: the one above it is read first.
                _ if node.on_demand => {
                    let scanner = (self.list)(tree, id);
                    let id = tree.moved(id).unwrap_or(id);
                    match scanner {
                        Some(scanner) => Step::Wait(Some(scanner)),
                        // Read at once: on to the next folder.
                        None if !tree.node(id).on_demand && tree.node(id).state != DirState::Pending => Step::Again,
                        // Cannot be read (gone meanwhile).
                        None if tree.node(id).on_demand => Step::Missing,
                        None => Step::Wait(None),
                    }
                }
                _ if node.state == DirState::Pending => Step::Wait(None),
                _ => Step::Missing,
            };
        }
        Step::There
    }
}

enum Step {
    /// Something on the way is looked for (maybe read by this scanner).
    Wait(Option<Scanner>),
    /// Something on the way was read at once: the next step can follow.
    Again,
    There,
    Missing,
}

/// What a login to the share (or computer) is kept as among the questions
/// out: names in lower case, without the login.
fn login_key(server: &str, share: Option<&str>) -> Ask {
    Ask::LogIn(server.to_lowercase(), share.map(str::to_lowercase), Login::default())
}

/// The computer `server` in the tree – put there if it is not yet.
fn computer(tree: &mut FsTree, server: &str) -> Option<NodeId> {
    let network = tree.network()?;
    tree.add_on_demand(network, &[server.to_string()]).first().copied()
}

/// Names as the network spells them: a typed `nas` becomes `NAS` once the
/// network lists it so.
fn respell(tree: &mut FsTree, parent: NodeId, names: &[String]) {
    let children: Vec<NodeId> = tree.live_children(parent).collect();
    for name in names {
        let key = name.to_lowercase();
        if let Some(&child) = children.iter().find(|&&c| tree.name(c).to_lowercase() == key && tree.name(c) != name) {
            tree.rename(child, name);
        }
    }
}

/// Whether `path` is `place` or lies below it (case does not count).
pub fn below(path: &UncPath, place: &std::path::Path) -> bool {
    let Some(place) = UncPath::parse(&place.to_string_lossy()) else { return false };
    place.parts().len() <= path.parts().len()
        && place.parts().iter().zip(path.parts()).all(|(a, b)| a.to_lowercase() == b.to_lowercase())
}

/// The real network, on a thread of its own per question.
fn ask_in_background(question: Ask, tx: Sender<Found>) {
    let _ = std::thread::Builder::new().name("platzwart-network".into()).spawn(move || {
        let found = match question {
            Ask::Computers => {
                Found::Computers(network::computer_names(platzwart_shell::network_entries().unwrap_or_default()))
            }
            Ask::Shares(server) => {
                let shares = platzwart_shell::network_shares(&server).map(network::tidy_names).map_err(Failure::from);
                Found::Shares(server, shares)
            }
            Ask::Share(server, share) => {
                // There if the user may read it (Linux: GVfs can mount it).
                let there = match platzwart_shell::mount_share(&server, &share).and_then(std::fs::metadata) {
                    Ok(meta) if meta.is_dir() => Ok(()),
                    Ok(_) => Err(Failure::from(std::io::Error::from(std::io::ErrorKind::NotADirectory))),
                    Err(e) => Err(Failure::from(e)),
                };
                Found::Share(server, share, there)
            }
            Ask::Mount(server, share) => {
                let mount = platzwart_shell::mount_share(&server, &share).map_err(Failure::from);
                Found::Mounted(server, share, mount)
            }
            Ask::LogIn(server, share, login) => {
                let result = platzwart_shell::log_in(&server, share.as_deref(), &login).map_err(Failure::from);
                Found::LoggedIn(server, share, result)
            }
        };
        let _ = tx.send(found);
    });
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;

    use platzwart_core::network::NETWORK;
    use platzwart_core::scan::{Entry, Listing};
    use platzwart_core::NodeKind;

    use super::*;

    /// A network of one computer, NAS, with the shares Daten and Fotos
    /// (and a hidden one, Admin$), answering at once; every question is
    /// noted. Folders are "read" from a fixed list.
    fn fake(asked: Rc<RefCell<Vec<Ask>>>) -> Network {
        // PC lists its shares (Users) once logged in to.
        let pc_open = std::cell::Cell::new(false);
        let ask: Asker = Box::new(move |question, tx| {
            asked.borrow_mut().push(question.clone());
            let nas = |s: &str| s.eq_ignore_ascii_case("NAS");
            let found = match question {
                Ask::Computers => Found::Computers(vec!["NAS".into(), "PC".into()]),
                Ask::Shares(s) if nas(&s) => Found::Shares(s, Ok(vec!["Daten".into(), "Fotos".into()])),
                Ask::Shares(s) if s.eq_ignore_ascii_case("PC") => {
                    let shares = if pc_open.get() { Ok(vec!["Users".into()]) } else { Err(Failure::login("Zugriff verweigert")) };
                    Found::Shares(s, shares)
                }
                Ask::Shares(s) => Found::Shares(s, Err("Der Netzwerkpfad wurde nicht gefunden.".into())),
                Ask::Share(s, share) if nas(&s) && ["daten", "fotos", "admin$"].contains(&share.to_lowercase().as_str()) => {
                    Found::Share(s, share, Ok(()))
                }
                Ask::Share(s, share) if nas(&s) && share.eq_ignore_ascii_case("privat") => {
                    Found::Share(s, share, Err(Failure::login("Anmeldung erforderlich")))
                }
                Ask::Share(s, share) => Found::Share(s, share, Err("Zugriff verweigert".into())),
                Ask::Mount(s, share) if nas(&s) && ["daten", "fotos"].contains(&share.to_lowercase().as_str()) => {
                    let mount = mount_of(&share);
                    Found::Mounted(s, share, Ok(mount))
                }
                // Privat: only for jan (password "geheim"), as for the
                // computer's list of shares on PC.
                Ask::Mount(s, share) if nas(&s) && share.eq_ignore_ascii_case("privat") => {
                    Found::Mounted(s, share, Err(Failure::login("Anmeldung erforderlich")))
                }
                Ask::Mount(s, share) => Found::Mounted(s, share, Err("Keine Berechtigung".into())),
                Ask::LogIn(s, share, login) => {
                    let taken = login.user == "jan" && login.password == "geheim";
                    let result = match &share {
                        _ if !taken => Err(Failure::login("Falsches Kennwort")),
                        Some(share) => Ok(Some(mount_of(share))),
                        None => Ok(None),
                    };
                    if taken && share.is_none() {
                        pc_open.set(true);
                    }
                    Found::LoggedIn(s, share, result)
                }
            };
            tx.send(found).unwrap();
        });
        let list: Lister = Box::new(|tree, node| {
            let token = tree.list_on_demand(node)?;
            let dir = |name: &str| Entry { name: name.into(), kind: NodeKind::Dir, size: 0, allocated: 0, compressed: false, modified: 0, created: 0, subdir: None };
            let entries = match tree.name(node).to_lowercase().as_str() {
                "daten" => vec![dir("Projekte"), dir("Archiv")],
                "projekte" => vec![dir("2024")],
                "privat" => vec![dir("Steuer")],
                "steuer" => vec![dir("2025")],
                _ => Vec::new(),
            };
            tree.apply(Listing { token, entries, errors: 0, relist: false });
            None
        });
        Network::with(ask, list)
    }

    fn tree() -> FsTree {
        FsTree::with_on_demand([], [(Path::new(NETWORK), "Network", true)])
    }

    /// Where the fake GVfs mounts a share of NAS.
    fn mount_of(share: &str) -> PathBuf {
        std::env::temp_dir().join("gvfs").join(format!("smb-share:server=nas,share={}", share.to_lowercase()))
    }

    /// Linux: a share opened is mounted first and read where it is mounted;
    /// its folders' paths lie there. One that cannot be mounted says why.
    #[test]
    fn a_share_is_mounted_before_it_is_read() {
        let asked = Rc::new(RefCell::new(Vec::new()));
        let mut network = fake(asked.clone()).mounting(true);
        let mut tree = tree();
        let net = tree.network().unwrap();
        network.open(&mut tree, net);
        network.apply(&mut tree);
        let nas = tree.find_path(Path::new(r"\\NAS")).unwrap();
        network.open(&mut tree, nas);
        network.apply(&mut tree);
        let daten = tree.find_path(Path::new(r"\\NAS\Daten")).unwrap();
        assert_eq!(network.open(&mut tree, daten).map(|_| ()), None);
        assert_eq!(asked.borrow().last(), Some(&Ask::Mount("NAS".into(), "Daten".into())));
        assert!(tree.live_children(daten).next().is_none(), "not read before it is mounted");
        network.open(&mut tree, daten);
        assert_eq!(asked.borrow().iter().filter(|a| matches!(a, Ask::Mount(..))).count(), 1, "asked once");
        let (_, troubles) = network.apply(&mut tree);
        assert!(troubles.is_empty(), "{troubles:?}");
        let daten = tree.find_path(Path::new(r"\\NAS\Daten")).unwrap();
        assert_eq!(tree.path(daten), mount_of("Daten"));
        let projekte = tree.find_path(&mount_of("Daten").join("Projekte")).expect("read where it is mounted");
        assert_eq!(tree.name(projekte), "Projekte");
        assert!(!network.busy());
        // Opened again (F5 reads it like a folder): no more mounting.
        network.open(&mut tree, daten);
        assert_eq!(asked.borrow().iter().filter(|a| matches!(a, Ask::Mount(..))).count(), 1);

        // A typed address goes through the mount, then into the folders.
        let mut network = fake(asked.clone()).mounting(true);
        let mut tree = self::tree();
        network.reach(&mut tree, UncPath::parse("smb://nas/daten/projekte/2024").unwrap());
        for _ in 0..4 {
            network.apply(&mut tree);
        }
        let found = tree.find_path(&mount_of("daten").join("Projekte").join("2024")).expect("in the tree");
        assert_eq!(tree.path(found), mount_of("daten").join("Projekte").join("2024"));
        assert!(!network.busy());

        // Fotos is there; a share that cannot be mounted is a trouble.
        let mut network = fake(asked.clone()).mounting(true);
        let mut tree = self::tree();
        let nas = tree.add_on_demand(tree.network().unwrap(), &["NAS".into()])[0];
        let geheim = tree.add_on_demand(nas, &["Geheim".into()])[0];
        network.open(&mut tree, geheim);
        let (_, troubles) = network.apply(&mut tree);
        assert_eq!(troubles, [Trouble { path: r"\\NAS\Geheim".into(), error: Some("Keine Berechtigung".into()), wants: Wants::Nothing }]);
        assert_eq!(tree.share_mount("NAS", "Geheim"), None);
        assert!(!network.busy());
    }

    /// A share that wants a login says so; the login given goes on to the
    /// path wanted. One not taken says so too – and leaves nothing open.
    #[test]
    fn a_login_opens_the_way() {
        let asked = Rc::new(RefCell::new(Vec::new()));
        let mut network = fake(asked.clone()).mounting(true);
        let mut tree = tree();
        // Two folders down: once logged in, they are read on the way.
        let wanted = unc(r"\\NAS\Privat\Steuer\2025");
        network.reach(&mut tree, wanted.clone());
        let (_, troubles) = network.apply(&mut tree);
        assert_eq!(troubles, [Trouble { path: r"\\NAS\Privat".into(), error: Some("Anmeldung erforderlich".into()), wants: Wants::Login }]);
        assert!(!network.busy());

        // A wrong password: asked again, nothing gone on to.
        network.log_in("NAS".into(), Some("Privat".into()), Login::typed("jan", "falsch", false), Some(wanted.clone()));
        assert!(network.busy());
        let (_, troubles) = network.apply(&mut tree);
        assert_eq!(troubles, [Trouble { path: r"\\NAS\Privat".into(), error: Some("Falsches Kennwort".into()), wants: Wants::OtherLogin }]);
        assert!(!network.busy(), "the path waits for the next login, not here");

        network.log_in("NAS".into(), Some("Privat".into()), Login::typed(r"WORKGROUP\jan", "geheim", true), Some(wanted.clone()));
        let (_, troubles) = network.apply(&mut tree);
        assert!(troubles.is_empty(), "{troubles:?}");
        assert!(matches!(asked.borrow().last(), Some(Ask::LogIn(s, Some(sh), login)) if s == "NAS" && sh == "Privat" && login.domain == "WORKGROUP" && login.remember));
        assert_eq!(network.take_logged_in(), [PathBuf::from(r"\\NAS\Privat")]);
        assert!(network.take_logged_in().is_empty());
        let found = tree.find_path(Path::new(r"\\NAS\Privat\Steuer\2025")).expect("gone on to it");
        assert_eq!(tree.path(found), mount_of("Privat").join("Steuer").join("2025"));
        assert!(!network.busy());

        // A computer that lists its shares only to someone logged in.
        let pc = tree.add_on_demand(tree.network().unwrap(), &["PC".into()])[0];
        network.open(&mut tree, pc);
        let (_, troubles) = network.apply(&mut tree);
        assert_eq!(troubles, [Trouble { path: r"\\PC".into(), error: Some("Zugriff verweigert".into()), wants: Wants::Login }]);
        network.log_in("PC".into(), None, Login::typed("jan", "geheim", false), None);
        network.apply(&mut tree);
        network.apply(&mut tree);
        assert!(tree.find_path(Path::new(r"\\PC\Users")).is_some(), "its shares, now");
        assert!(!network.busy());
    }

    /// The same login asked twice is asked once.
    #[test]
    fn one_login_at_a_time() {
        let asked = Rc::new(RefCell::new(Vec::new()));
        let mut network = Network::with(
            {
                let asked = asked.clone();
                Box::new(move |question, _| asked.borrow_mut().push(question))
            },
            Box::new(|_, _| None),
        );
        network.log_in("NAS".into(), Some("Privat".into()), Login::typed("jan", "a", false), None);
        network.log_in("nas".into(), Some("privat".into()), Login::typed("jan", "b", false), None);
        assert_eq!(asked.borrow().len(), 1);
        network.log_in("NAS".into(), None, Login::typed("jan", "a", false), None);
        assert_eq!(asked.borrow().len(), 2, "the computer is another");
    }

    /// Without mounting, shares are read where they are (and nothing is
    /// checked first).
    #[test]
    fn shares_read_where_they_are() {
        let asked = Rc::new(RefCell::new(Vec::new()));
        let mut network = fake(asked.clone());
        let mut tree = tree();
        network.reach(&mut tree, unc(r"\\nas\daten\projekte"));
        for _ in 0..3 {
            network.apply(&mut tree);
        }
        assert!(tree.find_path(Path::new(r"\\NAS\Daten\Projekte")).is_some());
        assert!(!asked.borrow().iter().any(|a| matches!(a, Ask::Mount(..))));
    }

    fn unc(text: &str) -> UncPath {
        UncPath::parse(text).unwrap()
    }

    /// A typed path is followed step by step: the share asked for by name,
    /// then each folder read in turn, until it is in the tree.
    #[test]
    fn a_typed_path_is_followed_into_the_tree() {
        let asked = Rc::new(RefCell::new(Vec::new()));
        let mut network = fake(asked.clone());
        let mut tree = tree();
        let (_, troubles) = network.reach(&mut tree, unc(r"\\nas\daten\projekte\2024"));
        assert!(troubles.is_empty());
        assert_eq!(*asked.borrow(), [Ask::Share("nas".into(), "daten".into())]);
        assert!(network.busy());
        // The answer: the computer and the share come; the folders are read.
        let (_, troubles) = network.apply(&mut tree);
        assert!(troubles.is_empty(), "{troubles:?}");
        let found = tree.find_path(Path::new(r"\\NAS\Daten\Projekte\2024")).expect("in the tree");
        assert!(tree.node(found).on_demand, "opened, it is read in turn");
        assert!(!network.busy());
        // The computer's other shares were not asked for: opening it does
        // (and the share typed in lower case is now spelled as listed).
        let nas = tree.find_path(Path::new(r"\\nas")).unwrap();
        network.open(&mut tree, nas);
        network.apply(&mut tree);
        let nas = tree.find_path(Path::new(r"\\nas")).unwrap();
        assert_eq!(tree.live_children(nas).map(|c| tree.name(c).to_string()).collect::<Vec<_>>(), ["Daten", "Fotos"]);
        // Once listed, they are not asked for again.
        let nas = tree.find_path(Path::new(r"\\nas")).unwrap();
        network.open(&mut tree, nas);
        assert_eq!(asked.borrow().iter().filter(|a| matches!(a, Ask::Shares(_))).count(), 1);
        // A hidden share, by name.
        network.reach(&mut tree, unc(r"\\NAS\Admin$"));
        network.apply(&mut tree);
        assert!(tree.find_path(Path::new(r"\\nas\admin$")).is_some());
    }

    /// What cannot be reached says so, with the system's words – or that it
    /// is not there; the search for it ends.
    #[test]
    fn what_cannot_be_reached_says_why() {
        let asked = Rc::new(RefCell::new(Vec::new()));
        let mut network = fake(asked.clone());
        let mut tree = tree();
        network.reach(&mut tree, unc(r"\\Gibtsnicht"));
        let (_, troubles) = network.apply(&mut tree);
        assert_eq!(troubles, [Trouble::failed(r"\\Gibtsnicht".into(), "Der Netzwerkpfad wurde nicht gefunden.".into(), false)]);
        assert!(tree.find_path(Path::new(r"\\Gibtsnicht")).is_none(), "no computer that is not there");
        network.reach(&mut tree, unc(r"\\NAS\Geheim\x"));
        let (_, troubles) = network.apply(&mut tree);
        assert_eq!(troubles, [Trouble { path: r"\\NAS\Geheim".into(), error: Some("Zugriff verweigert".into()), wants: Wants::Nothing }]);
        // The share is there, the folder not.
        network.reach(&mut tree, unc(r"\\NAS\Daten\Nix"));
        let (_, troubles) = network.apply(&mut tree);
        assert_eq!(troubles, [Trouble::missing(r"\\NAS\Daten\Nix".into())]);
        assert!(!network.busy());
    }

    /// The network looks for its computers once when opened, again on F5;
    /// a computer for its shares.
    #[test]
    fn computers_and_shares_when_opened() {
        let asked = Rc::new(RefCell::new(Vec::new()));
        let mut network = fake(asked.clone());
        let mut tree = tree();
        let net = tree.network().unwrap();
        assert_eq!(network.search(), Search::NotYet);
        network.open(&mut tree, net);
        assert_eq!(network.search(), Search::Running);
        network.open(&mut tree, net);
        assert_eq!(*asked.borrow(), [Ask::Computers], "asked once");
        network.apply(&mut tree);
        assert_eq!(network.search(), Search::Done);
        assert_eq!(tree.live_children(net).map(|c| tree.name(c).to_string()).collect::<Vec<_>>(), ["NAS", "PC"]);
        network.open(&mut tree, net);
        assert_eq!(asked.borrow().len(), 1, "not again when opened");
        assert!(network.refresh(&tree, net), "F5 looks again");
        assert_eq!(asked.borrow().len(), 2);
        network.apply(&mut tree);
        // A computer that does not answer: its shares cannot be listed.
        let pc = tree.find_path(Path::new(r"\\PC")).unwrap();
        network.open(&mut tree, pc);
        let (_, troubles) = network.apply(&mut tree);
        assert_eq!(troubles.len(), 1);
        assert_eq!(troubles[0].path, Path::new(r"\\PC"));
        // A share opened: its folders, one level.
        let nas = tree.find_path(Path::new(r"\\NAS")).unwrap();
        network.open(&mut tree, nas);
        network.apply(&mut tree);
        let daten = tree.find_path(Path::new(r"\\NAS\Daten")).unwrap();
        assert!(!network.refresh(&tree, daten), "a share is read again like a folder");
        network.open(&mut tree, daten);
        let projekte = tree.find_path(Path::new(r"\\NAS\Daten\Projekte")).unwrap();
        assert!(tree.node(projekte).on_demand);
        assert!(tree.live_children(projekte).next().is_none());
    }
}
