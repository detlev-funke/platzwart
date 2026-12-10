//! A remote host in a panel next to the Files panels: its folders over SFTP
//! (or SCP), downloads into the local folder shown, uploads by dropping
//! files on it, renaming, deleting, new folders, folder sizes (`du`), and a
//! search that runs `find` on the host itself – nothing is copied for it.
//!
//! Connecting asks what it needs: whether to trust an unknown host (its
//! key's fingerprint), a password, a key's passphrase.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::format;
use platzwart_remote::{Credentials, Entry, Error, Profile, Session, join, known_hosts_file, parent};

use crate::dialog_choices::{Choice, Choices, Kind, WithChoices as _};
use crate::model::{DragEntries, DragPreview};
use crate::type_ahead::TypeAhead;
use crate::value_filter::{self, Chosen, Popup};

mod keys;
mod marquee;

/// The local folder downloads go to (the one the app shows).
pub type FolderSource = Rc<dyn Fn(&App) -> Option<PathBuf>>;
/// Told about a local folder that got files (to read it again).
pub type OnLocalChange = Rc<dyn Fn(PathBuf, &mut App)>;

const SEARCH_LIMIT: usize = 5000;

enum State {
    Connecting,
    Failed(String),
    Ready,
}

pub struct RemotePanel {
    pub profile: Profile,
    focus: FocusHandle,
    state: State,
    session: Option<Arc<Session>>,
    path: String,
    entries: Vec<Entry>,
    /// Search hits shown instead of the folder.
    hits: Option<Vec<Entry>>,
    selected: HashSet<String>,
    /// Where Shift+click and Shift+arrows select from (a path).
    anchor: Option<String>,
    /// The entry the arrow keys go from (a path); with Ctrl it moves alone.
    cursor: Option<String>,
    /// Letters typed in the list: a name to jump to.
    typing: TypeAhead,
    /// What the list is sorted by (folders first either way).
    sort: Sort,
    /// The values each filtered column is narrowed to (see `value_filter`);
    /// they stay from folder to folder, as in the Files panel.
    filters: HashMap<SortBy, HashSet<String>>,
    /// The folder or the search hits the filters let through (`None`: not
    /// filtered); `shown` gives it.
    filtered: Option<Vec<Entry>>,
    /// The value filter open, if any.
    value_popup: Option<Popup<SortBy>>,
    /// The folders left, the latest last (Back goes there).
    back: Vec<String>,
    /// The folders gone back from (Forward goes there).
    forward: Vec<String>,
    address: Entity<InputState>,
    search: Entity<InputState>,
    status: Option<String>,
    /// A transfer or command running, with its progress text.
    busy: Option<String>,
    progress: Arc<AtomicU64>,
    local_folder: Option<FolderSource>,
    on_local_change: Option<OnLocalChange>,
    menu_entry: Rc<std::cell::Cell<Option<usize>>>,
    /// A name being edited in place (see `start_edit`).
    editing: Option<Editing>,
    /// A range marked by dragging from below the rows (see `marquee`).
    marquee: Option<marquee::Marquee>,
    /// Set by a row's mouse-down, so the list tells a press below the rows.
    press_on_row: bool,
    /// Where host keys are checked and recorded (`~/.ssh/known_hosts`).
    known_hosts: PathBuf,
    scroll: UniformListScrollHandle,
    _task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl RemotePanel {
    pub fn new(profile: Profile, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Folder on the host")));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Search on the host (* and ? allowed)")));
        let subscriptions = vec![
            cx.subscribe_in(&address, window, |this, input, event: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    let path = input.read(cx).value().trim().to_string();
                    if !path.is_empty() {
                        this.open_dir(path, cx);
                    }
                }
            }),
            cx.subscribe_in(&search, window, |this, input, event: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    let text = input.read(cx).value().trim().to_string();
                    if text.is_empty() {
                        this.hits = None;
                        this.refilter();
                        cx.notify();
                    } else {
                        this.run_search(text, cx);
                    }
                }
            }),
        ];
        Self {
            profile,
            focus: cx.focus_handle(),
            state: State::Connecting,
            session: None,
            path: String::new(),
            entries: Vec::new(),
            hits: None,
            selected: HashSet::new(),
            anchor: None,
            cursor: None,
            typing: TypeAhead::default(),
            sort: Sort::default(),
            filters: HashMap::new(),
            filtered: None,
            value_popup: None,
            back: Vec::new(),
            forward: Vec::new(),
            address,
            search,
            status: None,
            busy: None,
            progress: Arc::new(AtomicU64::new(0)),
            local_folder: None,
            on_local_change: None,
            menu_entry: Rc::new(std::cell::Cell::new(None)),
            editing: None,
            marquee: None,
            press_on_row: false,
            known_hosts: known_hosts_file(),
            scroll: UniformListScrollHandle::new(),
            _task: None,
            _subscriptions: subscriptions,
        }
    }

    /// Connects (once the panel is set up).
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.connect(Credentials::default(), window, cx);
    }

    pub fn set_local(&mut self, folder: FolderSource, changed: OnLocalChange) {
        self.local_folder = Some(folder);
        self.on_local_change = Some(changed);
    }

    // --- connecting ------------------------------------------------------------

    fn connect(&mut self, credentials: Credentials, window: &mut Window, cx: &mut Context<Self>) {
        self.state = State::Connecting;
        let profile = self.profile.clone();
        // Tests never ask the user's SSH agent.
        let credentials = Credentials { skip_agent: credentials.skip_agent || cfg!(test), ..credentials };
        let tried = credentials.clone();
        let known = self.known_hosts.clone();
        let work = cx.background_executor().spawn(async move { Session::connect(&profile, &credentials, &known) });
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(session) => {
                        this.session = Some(Arc::new(session));
                        this.state = State::Ready;
                        this.open_start(cx);
                    }
                    Err(Error::UnknownHost(fingerprint)) => this.ask_trust(fingerprint, tried, window, cx),
                    Err(Error::AuthFailed) => this.ask_secret(None, tried, window, cx),
                    Err(Error::NeedsPassphrase(file)) => this.ask_secret(Some(file), tried, window, cx),
                    Err(err) => this.state = State::Failed(err.to_string()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn ask_trust(&mut self, fingerprint: String, credentials: Credentials, window: &mut Window, cx: &mut Context<Self>) {
        self.state = State::Failed(tr!("The host's key was not confirmed.").into());
        let weak = cx.entity().downgrade();
        let address = self.profile.address();
        let trust = move |_: &mut Window, cx: &mut App| {
            let credentials = Credentials { trust_new_host: true, ..credentials.clone() };
            weak.update(cx, |this, cx| this.connect_later(credentials, cx)).ok();
        };
        let choices = Choices::new(vec![Choice::cancel(tr!("Cancel")), Choice::new(tr!("Trust and connect"), Kind::Plain, trust)], 1, cx);
        let buttons = choices.clone();
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog
                .title(tr!("Unknown host"))
                .w(px(520.))
                .child(
                    v_flex()
                        .gap_2()
                        .text_sm()
                        .child(tr!("{address} is not known yet. Its key's fingerprint:", address = address))
                        .child(div().font_family(cx.theme().mono_font_family.clone()).text_xs().child(fingerprint.clone()))
                        .child(div().text_xs().text_color(cx.theme().muted_foreground).child(tr!(
                            "If it matches the host's (ask its administrator), it is remembered in ~/.ssh/known_hosts – also for ssh."
                        ))),
                )
                .choices(&buttons, window, cx)
        });
        choices.focus_main(window, cx);
    }

    /// Password (`key: None`) or the passphrase of `key`.
    fn ask_secret(&mut self, key: Option<PathBuf>, credentials: Credentials, window: &mut Window, cx: &mut Context<Self>) {
        self.state = State::Failed(if credentials.password.is_some() { tr!("Wrong password.") } else { tr!("Not logged in.") }.into());
        let weak = cx.entity().downgrade();
        let (title, note) = match &key {
            Some(file) => (tr!("Passphrase of {key}", key = file.display()), tr!("The key file is protected with a passphrase.").to_string()),
            None => (
                tr!("Password for {address}", address = self.profile.address()),
                tr!("Neither an SSH agent nor a key file let you in. The password is not stored.").to_string(),
            ),
        };
        crate::crypto::ask_password(
            title,
            note,
            window,
            cx,
            Rc::new(move |secret, _, cx| {
                let credentials = match &key {
                    Some(_) => Credentials { passphrase: Some(secret), ..credentials.clone() },
                    None => Credentials { password: Some(secret), ..credentials.clone() },
                };
                weak.update(cx, |this, cx| this.connect_later(credentials, cx)).ok();
            }),
        );
    }

    /// Connects again from outside a window callback.
    fn connect_later(&mut self, credentials: Credentials, cx: &mut Context<Self>) {
        self.state = State::Connecting;
        let weak = cx.entity().downgrade();
        cx.defer(move |cx| {
            if let Some(window) = cx.active_window() {
                let _ = window.update(cx, |_, window, cx| {
                    weak.update(cx, |this, cx| this.connect(credentials, window, cx)).ok();
                });
            }
        });
        cx.notify();
    }

    // --- browsing --------------------------------------------------------------

    fn open_start(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        self.run(tr!("Opening …"), cx, move || session.start_dir(), |this, start, cx| this.open_dir(start, cx));
    }

    fn open_dir(&mut self, path: String, cx: &mut Context<Self>) {
        self.visit(path, Visit::New, cx);
    }

    /// Shows the folder `path` once read – come to as `how` says, which
    /// the back and forward lists follow (not when it cannot be read).
    fn visit(&mut self, path: String, how: Visit, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        let dir = path.clone();
        self.run(tr!("Reading …"), cx, move || session.list(&dir), move |this, entries, cx| {
            let left = std::mem::take(&mut this.path);
            match how {
                // The same folder again (F5): nothing to go back to.
                Visit::New if left.is_empty() || left == path => {}
                Visit::New => {
                    this.back.push(left);
                    this.forward.clear();
                }
                Visit::Back => {
                    this.back.pop();
                    this.forward.push(left);
                }
                Visit::Forward => {
                    this.forward.pop();
                    this.back.push(left);
                }
            }
            this.show_dir(path, entries, cx);
        });
    }

    /// Shows `entries` as the folder `path`, from the top.
    fn show_dir(&mut self, path: String, mut entries: Vec<Entry>, cx: &mut Context<Self>) {
        sort_entries(&mut entries, self.sort, false);
        self.path = path;
        self.entries = entries;
        self.hits = None;
        self.refilter();
        self.selected.clear();
        self.anchor = None;
        self.cursor = None;
        // A name edited in place of an entry gone: nothing left to edit.
        if self.editing.as_ref().is_some_and(|editing| !self.entries.iter().any(|e| e.path == editing.entry.path)) {
            self.editing = None;
        }
        self.status = Some(trn!(self.entries.len(), "{n} item", "{n} items"));
        self.set_address(cx);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn set_address(&mut self, cx: &mut Context<Self>) {
        let path = self.path.clone();
        let address = self.address.clone();
        cx.defer(move |cx| {
            if let Some(window) = cx.active_window() {
                let _ = window.update(cx, |_, window, cx| address.update(cx, |i, cx| i.set_value(path, window, cx)));
            }
        });
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.path.is_empty() {
            self.open_dir(self.path.clone(), cx);
        }
    }

    fn run_search(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        let dir = self.path.clone();
        self.run(tr!("Searching on the host …"), cx, move || session.search(&dir, &text, SEARCH_LIMIT), |this, mut hits, cx| {
            this.status = Some(trn!(hits.len(), "{n} found on the host", "{n} found on the host"));
            this.selected.clear();
            (this.anchor, this.cursor) = (None, None);
            sort_entries(&mut hits, this.sort, true);
            this.hits = Some(hits);
            this.refilter();
            cx.notify();
        });
    }

    /// Runs `work` (blocking, with the session) in the background, then `done`.
    fn run<T: Send + 'static>(
        &mut self,
        doing: &str,
        cx: &mut Context<Self>,
        work: impl FnOnce() -> Result<T, Error> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        self.busy = Some(doing.to_string());
        let job = cx.background_executor().spawn(async move { work() });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok(value) => done(this, value, cx),
                    Err(err) => this.status = Some(err.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// [`run`](Self::run), with the window for what comes after (a text
    /// field to focus).
    fn run_in<T: Send + 'static>(
        &mut self,
        doing: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce() -> Result<T, Error> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.busy = Some(doing.to_string());
        let job = cx.background_executor().spawn(async move { work() });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = None;
                match result {
                    Ok(value) => done(this, value, window, cx),
                    Err(err) => this.status = Some(err.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// What the list shows: search hits or the folder – what the value
    /// filters let through.
    fn shown(&self) -> &[Entry] {
        self.filtered.as_deref().or(self.hits.as_deref()).unwrap_or(&self.entries)
    }

    /// The hits or the folder, before the value filters.
    fn listed(&self) -> &[Entry] {
        self.hits.as_deref().unwrap_or(&self.entries)
    }

    /// Filters the hits or the folder anew (they or the filters changed).
    fn refilter(&mut self) {
        self.filtered = (!self.filters.is_empty()).then(|| {
            let today = chrono::Local::now().date_naive();
            self.listed().iter().filter(|e| passes(e, &self.filters, today)).cloned().collect()
        });
    }

    /// How many the value filters let through, of how many (`None`: not
    /// filtered).
    fn filtered_counts(&self) -> Option<(usize, usize)> {
        self.filtered.as_ref().map(|shown| (shown.len(), self.listed().len()))
    }

    fn set_filter(&mut self, by: SortBy, chosen: Chosen, cx: &mut Context<Self>) {
        match chosen {
            Some(chosen) => self.filters.insert(by, chosen),
            None => self.filters.remove(&by),
        };
        self.refilter();
        cx.notify();
    }

    /// Opens the value filter of column `by` at `at`: open at once, the
    /// values of what the other columns' filters let through counted – on a
    /// thread for many entries.
    fn open_value_filter(&mut self, by: SortBy, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        fn slot(panel: &mut RemotePanel) -> &mut Option<Popup<SortBy>> {
            &mut panel.value_popup
        }
        let chosen = self.filters.get(&by).cloned();
        let apply = |panel: &mut Self, by, chosen, cx: &mut Context<Self>| panel.set_filter(by, chosen, cx);
        let mut popup = Popup::open(by, by.title(), chosen, at, slot, apply, window, cx);
        let entries = self.listed().to_vec();
        let mut others = self.filters.clone();
        others.remove(&by);
        let on_thread = entries.len() >= value_filter::THREAD_FROM;
        let count = move || {
            let today = chrono::Local::now().date_naive();
            let passing = entries.iter().filter(|e| passes(e, &others, today));
            value_filter::count(passing.map(|e| value_of(e, by, today)))
        };
        popup.count(on_thread, count, |counts| counts, cx);
        self.value_popup = Some(popup);
        cx.notify();
    }

    /// Whether a column's value filter is open (tests).
    #[cfg(test)]
    fn value_filter(&self) -> Option<Entity<value_filter::ValueFilter>> {
        self.value_popup.as_ref().map(|popup| popup.filter().clone())
    }

    /// Where the entry at `path` is in the list.
    fn index_of(&self, path: &str) -> Option<usize> {
        self.shown().iter().position(|e| e.path == path)
    }

    fn selection(&self) -> Vec<Entry> {
        self.shown().iter().filter(|e| self.selected.contains(&e.path)).cloned().collect()
    }

    fn click(&mut self, ix: usize, modifiers: Modifiers, count: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.shown().get(ix).cloned() else { return };
        if count >= 2 {
            return self.open(entry, cx);
        }
        if modifiers.shift && let Some(anchor) = self.anchor.as_deref().and_then(|a| self.index_of(a)) {
            let (a, b) = (anchor.min(ix), anchor.max(ix));
            let paths: Vec<String> = self.shown()[a..=b].iter().map(|e| e.path.clone()).collect();
            if !modifiers.control {
                self.selected.clear();
            }
            self.selected.extend(paths);
        } else if modifiers.control {
            if !self.selected.remove(&entry.path) {
                self.selected.insert(entry.path.clone());
            }
            self.anchor = Some(entry.path.clone());
        } else if modifiers == Modifiers::none() && self.selected.contains(&entry.path) {
            // A plain press on a row selected keeps the selection, so it can
            // be dragged; let go there, the row alone (see `released`).
            self.anchor = Some(entry.path.clone());
        } else {
            self.selected.clear();
            self.selected.insert(entry.path.clone());
            self.anchor = Some(entry.path.clone());
        }
        self.cursor = Some(entry.path);
        cx.notify();
    }

    /// The button went up on the row `ix` (not dragged away): a band
    /// selection ends; a plain click on one of many selected selects it
    /// alone.
    fn released(&mut self, ix: usize, modifiers: Modifiers, cx: &mut Context<Self>) {
        if self.end_marquee() {
            return cx.notify();
        }
        let Some(path) = self.shown().get(ix).map(|e| e.path.clone()) else { return };
        if modifiers == Modifiers::none() && self.selected.len() > 1 && self.selected.contains(&path) {
            self.selected = HashSet::from([path]);
            cx.notify();
        }
    }

    // --- transfers and changes -------------------------------------------------

    fn local_target(&self, cx: &App) -> Option<PathBuf> {
        self.local_folder.as_ref().and_then(|f| f(cx))
    }

    /// Downloads the selection into the local folder shown.
    fn download(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.local_target(cx) else {
            self.status = Some(tr!("Open a local folder first – downloads go there.").into());
            return cx.notify();
        };
        self.download_into(self.selection(), target, cx);
    }

    /// Downloads `entries` (folders with all they hold) into the local
    /// folder `target`, which is then read again.
    fn download_into(&mut self, entries: Vec<Entry>, target: PathBuf, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        if entries.is_empty() {
            return;
        }
        let progress = self.progress.clone();
        progress.store(0, Ordering::Relaxed);
        let folder = target.clone();
        self.run(tr!("Downloading …"), cx, move || download_all(&session, &entries, &folder, &progress), move |this, bytes, cx| {
            this.status = Some(tr!("Downloaded: {size} to {folder}", size = format::bytes(bytes), folder = target.display()));
            if let Some(changed) = this.on_local_change.clone() {
                changed(target.clone(), cx);
            }
        });
        self.watch_progress(cx);
    }

    /// Ctrl+C (and Ctrl+X: nothing leaves the host): the selection's
    /// paths on the clipboard as text, and remembered – pasted into a local
    /// folder they are downloaded there (see [`paste_remote`]).
    fn copy_selection(&mut self, cx: &mut Context<Self>) {
        let entries = self.selection();
        if entries.is_empty() {
            return;
        }
        let text = entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>().join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        self.status = Some(trn!(entries.len(), "{n} item copied – paste with Ctrl+V", "{n} items copied – paste with Ctrl+V"));
        cx.set_global(RemoteClip { panel: cx.entity().downgrade(), entries, text });
        cx.notify();
    }

    /// Ctrl+V: the local files on the clipboard (copied or cut – nothing
    /// local goes) uploaded into the folder shown.
    fn paste_here(&mut self, cx: &mut Context<Self>) {
        match clipboard_files() {
            Some(paths) if !paths.is_empty() => self.upload(paths, cx),
            _ => {
                self.status = Some(tr!("No files on the clipboard").into());
                cx.notify();
            }
        }
    }

    /// Uploads local files and folders into the folder shown.
    pub fn upload(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        if self.path.is_empty() || paths.is_empty() {
            return;
        }
        let progress = self.progress.clone();
        progress.store(0, Ordering::Relaxed);
        let dir = self.path.clone();
        self.run(tr!("Uploading …"), cx, move || upload_all(&session, &paths, &dir, &progress), |this, bytes, cx| {
            this.status = Some(tr!("Uploaded: {size}", size = format::bytes(bytes)));
            this.refresh(cx);
        });
        self.watch_progress(cx);
    }

    /// Shows the bytes transferred while a transfer runs.
    fn watch_progress(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
                let going = this
                    .update(cx, |this, cx| {
                        let Some(busy) = this.busy.as_mut() else { return false };
                        let base = busy.split(" · ").next().unwrap_or_default().to_string();
                        *busy = format!("{base} · {}", format::bytes(this.progress.load(Ordering::Relaxed)));
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !going {
                    break;
                }
            }
        })
        .detach();
    }

    /// Downloads a file to a temporary folder and opens it there.
    fn open_file(&mut self, entry: Entry, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        let dir = std::env::temp_dir().join("platzwart-remote").join(sanitize(&self.profile.name));
        // The server's name, made safe: the file goes into our temporary
        // folder and nowhere else.
        let Some(local) = platzwart_names::join(&dir, &entry.name) else { return };
        self.run(tr!("Downloading …"), cx, move || {
            std::fs::create_dir_all(&dir).map_err(|e| Error::Other(e.to_string()))?;
            let _ = std::fs::remove_file(&local);
            session.download(&entry.path, &local, &|_| {})?;
            Ok(local)
        }, |_, local, cx| crate::shell::open(&local, cx));
    }

    /// "New folder": made at once under a free name ("New folder (2)" …,
    /// against the folder as it is on the host now), then named in place –
    /// Enter or leaving the field keeps what is typed, Escape takes the
    /// folder away again (see `finish_edit`).
    fn new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        let (dir, base) = (self.path.clone(), tr!("New folder").to_string());
        let work = move || {
            let path = join(&dir, &free_name(&base, &session.list(&dir)?));
            session.make_dir(&path)?;
            let entries = session.list(&dir)?;
            Ok((dir, path, entries))
        };
        self.run_in(tr!("Creating …"), window, cx, work, |this, (dir, path, entries), window, cx| {
            this.show_dir(dir, entries, cx);
            if let Some(ix) = this.entries.iter().position(|e| e.path == path) {
                this.selected.insert(path.clone());
                (this.anchor, this.cursor) = (Some(path.clone()), Some(path.clone()));
                this.scroll.scroll_to_item(ix, ScrollStrategy::Center);
            }
            this.start_edit(&path, true, window, cx);
        });
    }

    fn rename(&mut self, entry: Entry, window: &mut Window, cx: &mut Context<Self>) {
        self.start_edit(&entry.path, false, window, cx);
    }

    /// What F2 renames: the entry at the cursor (clicked last) if it is
    /// selected, else the first one selected.
    fn to_rename(&self) -> Option<Entry> {
        let shown = self.shown();
        let selected = |e: &&Entry| self.selected.contains(&e.path);
        self.cursor.as_deref().and_then(|c| shown.iter().find(|e| e.path == c)).filter(selected).or_else(|| shown.iter().find(selected)).cloned()
    }

    /// Edits the name of the entry at `path` in place (`fresh`: a folder
    /// just made): all of a folder's name selected, of a file's the part
    /// before the extension. Enter or leaving the field applies it, Escape
    /// does not.
    fn start_edit(&mut self, path: &str, fresh: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.shown().iter().find(|e| e.path == path).cloned() else { return };
        let name = entry.name.clone();
        let stem = if entry.is_dir { name.len() } else { name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len()) };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        input.update(cx, |i, cx| i.set_selected_range(0..stem, cx));
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } | InputEvent::Blur = event {
                this.finish_edit(true, window, cx);
            }
        });
        window.focus(&input.focus_handle(cx), cx);
        self.editing = Some(Editing { entry, input, fresh, _subscription: subscription });
        cx.notify();
    }

    /// Editing a name in place ends: `apply` renames to what was typed;
    /// Escape (not `apply`) on a folder just made takes it away again –
    /// only while empty, what was put into it meanwhile stays.
    fn finish_edit(&mut self, apply: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.take() else { return };
        let name = editing.input.read(cx).value().trim().to_string();
        // Back to the list – unless the field was left for something else.
        if editing.input.focus_handle(cx).is_focused(window) {
            self.focus.focus(window, cx);
        }
        let entry = editing.entry;
        let Some(session) = self.session.clone() else { return cx.notify() };
        if !apply {
            if editing.fresh {
                let path = entry.path.clone();
                let work = move || {
                    Ok(match session.list(&path) {
                        Ok(inside) if !inside.is_empty() => Err(None),
                        _ => session.remove_empty_dir(&path).map_err(|err| Some(err.to_string())),
                    })
                };
                self.run(tr!("Deleting …"), cx, work, move |this, removed, cx| match removed {
                    Ok(()) => this.refresh(cx),
                    // Nothing changed: the message stays (no listing over it).
                    Err(None) => this.status = Some(tr!("“{name}” stays: something is in it now", name = entry.name)),
                    Err(Some(error)) => this.status = Some(tr!("“{name}” stays: {error}", name = entry.name, error = error)),
                });
            }
        } else if !name.is_empty() && name != entry.name {
            // On the host: no `/` (a `\` is a character there like any
            // other).
            if name.contains('/') {
                self.status = Some(tr!("Invalid name").into());
            } else {
                let target = join(&parent(&entry.path), &name);
                self.run(tr!("Renaming …"), cx, move || session.rename(&entry.path, &target), |this, (), cx| this.refresh(cx));
            }
        }
        cx.notify();
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.selection();
        if entries.is_empty() {
            return;
        }
        let weak = cx.entity().downgrade();
        let what = match entries.as_slice() {
            [one] => tr!("Delete “{name}” on the host? This cannot be undone.", name = one.name),
            many => trn!(many.len(), "Delete {n} item on the host? This cannot be undone.", "Delete {n} items on the host? This cannot be undone."),
        };
        let remove = move |_: &mut Window, cx: &mut App| {
            let entries = entries.clone();
            weak.update(cx, |this, cx| {
                let Some(session) = this.session.clone() else { return };
                this.run(
                    tr!("Deleting …"),
                    cx,
                    move || entries.iter().try_for_each(|e| session.remove(&e.path, e.is_dir)),
                    |this, (), cx| this.refresh(cx),
                );
            })
            .ok();
        };
        let choices = Choices::new(vec![Choice::cancel(tr!("Cancel")), Choice::new(tr!("Delete"), Kind::Danger, remove)], 1, cx);
        let buttons = choices.clone();
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog.title(tr!("Delete")).w(px(420.)).child(div().text_sm().child(what.clone())).choices(&buttons, window, cx)
        });
        choices.focus_main(window, cx);
    }

    fn size_of(&mut self, entry: Entry, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        let path = entry.path.clone();
        self.run(tr!("Measuring on the host …"), cx, move || session.size_of(&path), move |this, bytes, _| {
            this.status = Some(format!("{}: {}", entry.name, format::bytes(bytes)));
        });
    }

    // --- drawing ---------------------------------------------------------------

    fn render_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let searching = self.hits.is_some();
        let panel = cx.entity().downgrade();
        range
            .filter_map(|ix| self.shown().get(ix).cloned().map(|e| (ix, e)))
            .map(|(ix, entry)| {
                let selected = self.selected.contains(&entry.path);
                // The cursor moved with Ctrl, on a row not selected: a frame.
                let framed = !selected && self.cursor.as_deref() == Some(entry.path.as_str());
                let modified = chrono::DateTime::from_timestamp(entry.modified, 0)
                    .map(|t| t.with_timezone(&chrono::Local).format(crate::i18n::date_format()).to_string())
                    .unwrap_or_default();
                let name = if searching { entry.path.clone() } else { entry.name.clone() };
                // Being named in place: a text field instead of the name;
                // clicks in it stay there (no selecting).
                let name: AnyElement = match self.editing.as_ref().filter(|e| e.entry.path == entry.path) {
                    Some(editing) => div()
                        .flex_1()
                        .min_w(px(0.))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(Input::new(&editing.input).small())
                        .into_any_element(),
                    None => div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(name).into_any_element(),
                };
                let menu_entry = self.menu_entry.clone();
                // Dragged out: the selection if the row is in it, else the row.
                let drag = DragRemote { panel: panel.clone(), entries: if selected { self.selection() } else { vec![entry.clone()] } };
                h_flex()
                    .id(("remote-row", ix))
                    .on_drag(drag, |drag, grabbed, _, cx| cx.new(|_| DragPreview::at_pointer(drag.label(), grabbed)))
                    .debug_selector(move || format!("remote-row-{ix}"))
                    .w_full()
                    .h(crate::zoom::scaled(26., cx))
                    .px_2()
                    .gap_2()
                    .text_sm()
                    .border_1()
                    .border_color(if framed { theme.primary } else { transparent_black() })
                    .when(selected, |this| this.bg(theme.list_active))
                    .when(!selected, |this| this.hover(|s| s.bg(theme.list_hover)))
                    .child(Icon::new(if entry.is_dir { IconName::Folder } else { IconName::File }).small().text_color(if entry.is_dir { theme.primary } else { theme.muted_foreground }))
                    .child(name)
                    .child(div().w(px(90.)).text_right().text_color(theme.muted_foreground).child(if entry.is_dir { String::new() } else { format::bytes(entry.size) }))
                    .child(div().w(px(130.)).text_right().text_color(theme.muted_foreground).child(modified))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        this.press_on_row = true;
                        this.focus.focus(window, cx);
                        this.click(ix, event.modifiers, event.click_count, cx);
                    }))
                    .on_mouse_up(MouseButton::Left, cx.listener(move |this, event: &MouseUpEvent, _, cx| this.released(ix, event.modifiers, cx)))
                    .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                        if this.extend_marquee(ix, event.position, event.pressed_button) {
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        menu_entry.set(Some(ix));
                        let path = this.shown().get(ix).map(|e| e.path.clone()).unwrap_or_default();
                        if !this.selected.contains(&path) {
                            this.selected.clear();
                            this.selected.insert(path.clone());
                            (this.anchor, this.cursor) = (Some(path.clone()), Some(path));
                            cx.notify();
                        }
                    }))
                    .into_any_element()
            })
            .collect()
    }

    /// Sorts by `by` – by the same once more: the other way round. The
    /// selection stays, the cursor in sight.
    fn sort_by(&mut self, by: SortBy, cx: &mut Context<Self>) {
        let descending = self.sort.by == by && !self.sort.descending;
        self.sort = Sort { by, descending };
        sort_entries(&mut self.entries, self.sort, false);
        if let Some(hits) = self.hits.as_mut() {
            sort_entries(hits, self.sort, true);
        }
        self.refilter();
        if let Some(ix) = self.cursor.as_deref().and_then(|c| self.index_of(c)) {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Center);
        }
        cx.notify();
    }

    /// The column titles above the rows: a click sorts by the column, the
    /// next one the other way round; an arrow beside the one sorted by. A
    /// right-click opens the column's value filter; a funnel marks a
    /// filtered one.
    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let sort = self.sort;
        let open = self.value_popup.as_ref().map(|popup| popup.key);
        let title = |by: SortBy, id: &'static str| {
            let arrow = (sort.by == by).then(|| Icon::new(if sort.descending { IconName::ChevronDown } else { IconName::ChevronUp }).xsmall());
            let funnel = self.filters.contains_key(&by).then(|| Icon::new(IconName::Funnel).xsmall().text_color(theme.primary));
            h_flex()
                .id(id)
                .debug_selector(move || id.to_string())
                .gap_1()
                .cursor_pointer()
                .hover(|s| s.text_color(theme.foreground))
                .when(open == Some(by), |this| this.text_color(theme.primary))
                .child(by.title())
                .children(arrow)
                .children(funnel)
                .on_click(cx.listener(move |this, _, _, cx| this.sort_by(by, cx)))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_value_filter(by, event.position, window, cx);
                    }),
                )
        };
        let name = title(SortBy::Name, "remote-sort-name");
        let size = title(SortBy::Size, "remote-sort-size");
        let modified = title(SortBy::Modified, "remote-sort-modified");
        // Lined up with the rows (their padding and frame).
        h_flex()
            .w_full()
            .h(crate::zoom::scaled(22., cx))
            .px(px(9.))
            .gap_2()
            .text_xs()
            .text_color(theme.muted_foreground)
            .border_b_1()
            .border_color(theme.border)
            .child(div().flex_1().min_w(px(0.)).child(name))
            .child(h_flex().w(px(90.)).justify_end().child(size))
            .child(h_flex().w(px(130.)).justify_end().child(modified))
            .into_any_element()
    }

    /// The menu of the empty area below the rows, about the folder shown:
    /// a new folder there, read it again, its path. None for search hits.
    fn background_menu(&self, this: &Entity<Self>, menu: PopupMenu) -> PopupMenu {
        if self.hits.is_some() || self.path.is_empty() {
            return menu;
        }
        let ready = matches!(self.state, State::Ready) && self.busy.is_none();
        let item = |label: &'static str, icon: IconName| PopupMenuItem::new(label).icon(Icon::new(icon)).disabled(!ready);
        let (new, refresh, paste, path) = (this.clone(), this.clone(), this.clone(), self.path.clone());
        menu.item(item(tr!("New folder"), IconName::Plus).on_click(move |_, window, cx| {
            new.update(cx, |this, cx| this.new_folder(window, cx));
        }))
        .item(item(tr!("Paste"), IconName::ClipboardPaste).on_click(move |_, _, cx| {
            paste.update(cx, |this, cx| this.paste_here(cx));
        }))
        .item(item(tr!("Read again"), IconName::RefreshCw).on_click(move |_, _, cx| {
            refresh.update(cx, |this, cx| this.refresh(cx));
        }))
        .separator()
        .item(PopupMenuItem::new(tr!("Copy as path")).icon(Icon::new(IconName::ClipboardCopy)).on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
        }))
    }

    fn render_toolbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = matches!(self.state, State::Ready) && self.busy.is_none();
        let has_selection = !self.selected.is_empty();
        let button = |id: &'static str, icon: IconName, tip: &'static str, enabled: bool| {
            Button::new(id).ghost().small().icon(Icon::new(icon)).tooltip(tip).disabled(!enabled)
        };
        h_flex()
            .gap_1()
            .px_1()
            .py_1()
            .child(
                div().debug_selector(|| "remote-back".into()).child(
                    button("remote-back", IconName::ArrowLeft, tr!("Back (Alt+←)"), ready && !self.back.is_empty())
                        .on_click(cx.listener(|this, _, _, cx| this.go_history(false, cx))),
                ),
            )
            .child(
                div().debug_selector(|| "remote-forward".into()).child(
                    button("remote-forward", IconName::ArrowRight, tr!("Forward (Alt+→)"), ready && !self.forward.is_empty())
                        .on_click(cx.listener(|this, _, _, cx| this.go_history(true, cx))),
                ),
            )
            .child(button("remote-up", IconName::ArrowUp, tr!("Up"), ready && self.path != "/").on_click(cx.listener(|this, _, _, cx| this.go_up(cx))))
            .child(button("remote-refresh", IconName::RefreshCw, tr!("Read again"), ready).on_click(cx.listener(|this, _, _, cx| this.refresh(cx))))
            .child(div().flex_1().min_w(px(120.)).child(Input::new(&self.address).small()))
            .child(div().w(px(220.)).child(Input::new(&self.search).small().cleanable(true)))
            .child(
                button("remote-download", IconName::ArrowDown, tr!("Download into the local folder shown"), ready && has_selection)
                    .on_click(cx.listener(|this, _, _, cx| this.download(cx))),
            )
            .child(
                button("remote-new", IconName::Plus, tr!("New folder"), ready && self.hits.is_none())
                    .on_click(cx.listener(|this, _, window, cx| this.new_folder(window, cx))),
            )
            .child(
                button("remote-delete", IconName::Trash, tr!("Delete on the host"), ready && has_selection)
                    .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx))),
            )
    }
}

impl Focusable for RemotePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for RemotePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let body: AnyElement = match &self.state {
            State::Connecting => div().p_4().text_sm().text_color(theme.muted_foreground).child(tr!("Connecting to {address} …", address = self.profile.address())).into_any_element(),
            State::Failed(error) => v_flex()
                .p_4()
                .gap_2()
                .text_sm()
                .child(div().text_color(theme.danger).child(error.clone()))
                .child(h_flex().child(Button::new("remote-retry").small().label(tr!("Connect again")).on_click(cx.listener(|this, _, window, cx| this.connect(Credentials::default(), window, cx)))))
                .into_any_element(),
            State::Ready => {
                let count = self.shown().len();
                let weak = cx.entity().downgrade();
                let menu_entry = self.menu_entry.clone();
                let header = self.render_header(cx);
                let list = div()
                    .id("remote-list")
                    .flex_1()
                    .min_h_0()
                    .capture_any_mouse_down({
                        let menu_entry = menu_entry.clone();
                        move |_, _, _| menu_entry.set(None)
                    })
                    // Below the rows: the keys go to the list, the selection
                    // goes (with Ctrl it stays), dragging marks a range.
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        this.focus.focus(window, cx);
                        if this.background_pressed(event.modifiers, event.position) {
                            cx.notify();
                        }
                    }))
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        if this.move_band(event.position, event.pressed_button) {
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| {
                        if this.end_marquee() {
                            cx.notify();
                        }
                    }))
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.upload(paths.paths().to_vec(), cx)))
                    .on_drop(cx.listener(|this, entries: &DragEntries, _, cx| {
                        let paths = entries.paths().iter().map(|(p, _)| p.clone()).collect();
                        this.upload(paths, cx);
                    }))
                    .child(
                        uniform_list("remote-entries", count, cx.processor(|this, range: Range<usize>, _, cx| this.render_rows(range, cx)))
                            .track_scroll(&self.scroll)
                            .size_full(),
                    )
                    .context_menu(move |menu, _, cx| {
                        let Some(this) = weak.upgrade() else { return menu };
                        let item = |label: &'static str, icon: IconName| PopupMenuItem::new(label).icon(Icon::new(icon));
                        let Some(entry) = menu_entry.get().and_then(|ix| this.read(cx).shown().get(ix).cloned()) else {
                            return this.read(cx).background_menu(&this, menu);
                        };
                        let (open, download, rename, size, copy, delete) = (this.clone(), this.clone(), this.clone(), this.clone(), entry.clone(), this.clone());
                        let (e1, e2, e3) = (entry.clone(), entry.clone(), entry.clone());
                        let menu = menu
                            .item(item(tr!("Open"), IconName::FolderOpen).on_click(move |_, _, cx| {
                                open.update(cx, |this, cx| this.open(e1.clone(), cx));
                            }))
                            .item(item(tr!("Download into the local folder shown"), IconName::ArrowDown).on_click(move |_, _, cx| {
                                download.update(cx, |this, cx| this.download(cx));
                            }))
                            .item(item(tr!("Rename"), IconName::Pencil).on_click(move |_, window, cx| {
                                rename.update(cx, |this, cx| this.rename(e2.clone(), window, cx));
                            }))
                            .item(item(tr!("Copy as path"), IconName::ClipboardCopy).on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.path.clone()));
                            }));
                        let menu = if entry.is_dir {
                            menu.item(item(tr!("Size on the host"), IconName::HardDrive).on_click(move |_, _, cx| {
                                size.update(cx, |this, cx| this.size_of(e3.clone(), cx));
                            }))
                        } else {
                            menu
                        };
                        menu.separator().item(item(tr!("Delete on the host"), IconName::Trash).on_click(move |_, window, cx| {
                            delete.update(cx, |this, cx| this.delete(window, cx));
                        }))
                    });
                v_flex().flex_1().min_h_0().child(header).child(list).into_any_element()
            }
        };
        let status = self.busy.clone().or_else(|| self.status.clone()).unwrap_or_default();
        // Filtered by a column's values: how many are shown.
        let status = match self.filtered_counts().filter(|_| self.busy.is_none()) {
            Some((shown, total)) => format!("{status} · {}", tr!("{n} of {total} shown", n = shown, total = total)),
            None => status,
        };
        // The rubber band, over everything.
        let band = self.band().map(|bounds| {
            deferred(
                anchored().position(bounds.origin).child(
                    div()
                        .w(bounds.size.width)
                        .h(bounds.size.height)
                        .bg(theme.primary.opacity(0.12))
                        .border_1()
                        .border_color(theme.primary.opacity(0.6)),
                ),
            )
            .with_priority(2)
        });
        v_flex()
            .id("remote-panel")
            .track_focus(&self.focus)
            .size_full()
            // Escape while a name is edited in place: not renamed; a folder
            // just made goes again. The list's own keys (see `keys`) – not
            // in the panel's text fields.
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.editing.is_some() {
                    if event.keystroke.key == "escape" {
                        this.finish_edit(false, window, cx);
                        cx.stop_propagation();
                    }
                } else if this.focus.is_focused(window) && this.on_list_key(&event.keystroke, window, cx) {
                    cx.stop_propagation();
                }
            }))
            // The mouse's back and forward buttons: on the host (not in the
            // Files panel).
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.go_history(false, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.go_history(true, cx);
                    cx.stop_propagation();
                }),
            )
            .when(matches!(self.state, State::Ready), |this| this.child(self.render_toolbar(cx)))
            .child(body)
            .child(
                h_flex()
                    .px_2()
                    .py_0p5()
                    .gap_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .border_t_1()
                    .border_color(theme.border)
                    .child(Icon::new(IconName::Server).xsmall())
                    .child(format!("{} · {}", self.profile.address(), self.profile.protocol.name()))
                    .child(div().flex_1())
                    .child(status),
            )
            .children(band)
            // A column's value filter, over everything.
            .children(self.value_popup.as_ref().map(|popup| popup.render()))
    }
}

impl EventEmitter<gpui_kit::component::dock::PanelEvent> for RemotePanel {}

impl gpui_kit::component::dock::BasePanel for RemotePanel {
    fn panel_name(&self) -> &'static str {
        "remote"
    }
}

impl gpui_kit::component::dock::Panel for RemotePanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some(self.profile.name.clone().into())
    }

    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.tab_name(cx).unwrap_or_default()
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

/// Entries of a host dragged out of its panel: dropped on a local folder –
/// one in the Files panel or the folder tree, or the Files panel's empty
/// area – they are downloaded there.
#[derive(Clone)]
pub struct DragRemote {
    panel: WeakEntity<RemotePanel>,
    entries: Vec<Entry>,
}

impl DragRemote {
    pub fn label(&self) -> String {
        match self.entries.as_slice() {
            [one] => one.name.clone(),
            many => trn!(many.len(), "{n} item", "{n} items"),
        }
    }

    /// Downloads them into the local `folder`.
    pub fn download_to(&self, folder: PathBuf, cx: &mut App) {
        let entries = self.entries.clone();
        self.panel.update(cx, |panel, cx| panel.download_into(entries, folder, cx)).ok();
    }
}

/// Entries of a host copied with Ctrl+C in its panel, with the text put
/// on the clipboard for them.
struct RemoteClip {
    panel: WeakEntity<RemotePanel>,
    entries: Vec<Entry>,
    text: String,
}

impl Global for RemoteClip {}

/// Ctrl+V into the local `folder`: the host's entries copied last are
/// downloaded there – as long as the clipboard still holds what Ctrl+C
/// put on it (else something else was copied since). Whether it did.
pub fn paste_remote(folder: PathBuf, cx: &mut App) -> bool {
    let Some(clip) = cx.try_global::<RemoteClip>() else { return false };
    if cx.read_from_clipboard().and_then(|item| item.text()).as_deref() != Some(clip.text.as_str()) {
        return false;
    }
    let (panel, entries) = (clip.panel.clone(), clip.entries.clone());
    panel.update(cx, |panel, cx| panel.download_into(entries, folder, cx)).is_ok()
}

/// The local files on the clipboard. (Tests: [`CLIPBOARD_FILES`], never
/// the system's.)
#[cfg(not(test))]
fn clipboard_files() -> Option<Vec<PathBuf>> {
    platzwart_shell::files_from_clipboard().map(|files| files.paths)
}

#[cfg(test)]
fn clipboard_files() -> Option<Vec<PathBuf>> {
    CLIPBOARD_FILES.with_borrow(Clone::clone)
}

#[cfg(test)]
thread_local! {
    /// The local files on the clipboard, for tests.
    pub(crate) static CLIPBOARD_FILES: std::cell::RefCell<Option<Vec<PathBuf>>> = const { std::cell::RefCell::new(None) };
}

/// A name being edited in place: the entry, its text field.
struct Editing {
    entry: Entry,
    input: Entity<InputState>,
    /// A folder just made ("New folder"): Escape takes it away again.
    fresh: bool,
    _subscription: Subscription,
}

/// How a folder is come to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Visit {
    /// Opened: the one left goes on the back list.
    New,
    /// Back, to the last folder left.
    Back,
    /// Forward again.
    Forward,
}

/// A column of the remote list.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum SortBy {
    Name,
    Size,
    Modified,
}

impl SortBy {
    fn title(self) -> &'static str {
        match self {
            SortBy::Name => tr!("Name"),
            SortBy::Size => tr!("Size"),
            SortBy::Modified => tr!("Date modified"),
        }
    }
}

/// What column `by`'s value filter compares: names by their first letter,
/// sizes in ranges (a folder's, not shown, as "–"), dates in Explorer's
/// groups.
fn value_of(entry: &Entry, by: SortBy, today: chrono::NaiveDate) -> String {
    match by {
        SortBy::Name => value_filter::first_letter(&entry.name),
        SortBy::Size if entry.is_dir => value_filter::or_dash(""),
        SortBy::Size => value_filter::size_bucket(entry.size),
        SortBy::Modified => crate::model::DateGroup::of(entry.modified, today).label().to_string(),
    }
}

/// Whether `entry` has one of the values chosen for each column filtered.
fn passes(entry: &Entry, filters: &HashMap<SortBy, HashSet<String>>, today: chrono::NaiveDate) -> bool {
    filters.iter().all(|(&by, chosen)| chosen.contains(&value_of(entry, by, today)))
}

/// What the remote list is sorted by, which way.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Sort {
    by: SortBy,
    descending: bool,
}

impl Default for Sort {
    fn default() -> Self {
        Self { by: SortBy::Name, descending: false }
    }
}

/// Sorts `entries` as `sort` says – folders first either way, like the
/// Files panel; the same otherwise by name (`by_path`: search hits, by
/// their path, which they show).
fn sort_entries(entries: &mut [Entry], sort: Sort, by_path: bool) {
    let name = |e: &Entry| if by_path { e.path.to_lowercase() } else { e.name.to_lowercase() };
    match sort.by {
        SortBy::Name => entries.sort_by_cached_key(|e| (!e.is_dir, name(e))),
        SortBy::Size => entries.sort_by_cached_key(|e| (!e.is_dir, e.size, name(e))),
        SortBy::Modified => entries.sort_by_cached_key(|e| (!e.is_dir, e.modified, name(e))),
    }
    if sort.descending {
        let split = entries.iter().position(|e| !e.is_dir).unwrap_or(entries.len());
        entries[..split].reverse();
        entries[split..].reverse();
    }
}

/// `base`, or with the first number free among `entries` ("New folder
/// (2)" …), as for a new local folder. Told apart without case: a host
/// may not tell them apart either.
fn free_name(base: &str, entries: &[Entry]) -> String {
    let taken = |name: &str| entries.iter().any(|e| e.name.to_lowercase() == name.to_lowercase());
    std::iter::once(base.to_string()).chain((2..).map(|n| format!("{base} ({n})"))).find(|name| !taken(name)).unwrap_or_default()
}

fn sanitize(name: &str) -> String {
    name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

/// Downloads entries (folders with all they hold) into `folder`; existing
/// local files are not replaced. Returns the bytes. The server's names are
/// made local names ([`platzwart_names::join`]), so nothing lands outside
/// `folder`; an entry with nothing left of its name (`.`, `..`) is left out.
fn download_all(session: &Session, entries: &[Entry], folder: &Path, progress: &AtomicU64) -> Result<u64, Error> {
    let mut total = 0;
    for entry in entries {
        let Some(target) = platzwart_names::join(folder, &entry.name) else { continue };
        if entry.is_dir {
            std::fs::create_dir_all(&target).map_err(|e| Error::Other(e.to_string()))?;
            let inner = session.list(&entry.path)?;
            total += download_all(session, &inner, &target, progress)?;
        } else {
            let before = progress.load(Ordering::Relaxed);
            total += session.download(&entry.path, &target, &|n| progress.store(before + n, Ordering::Relaxed))?;
        }
    }
    Ok(total)
}

/// Uploads local files and folders into the host's folder `dir`.
fn upload_all(session: &Session, paths: &[PathBuf], dir: &str, progress: &AtomicU64) -> Result<u64, Error> {
    let mut total = 0;
    for path in paths {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let target = join(dir, &name);
        if path.is_dir() {
            session.make_dir(&target)?;
            let inner: Vec<PathBuf> = std::fs::read_dir(path).map_err(|e| Error::Other(e.to_string()))?.filter_map(|e| e.ok().map(|e| e.path())).collect();
            total += upload_all(session, &inner, &target, progress)?;
        } else {
            let before = progress.load(Ordering::Relaxed);
            total += session.upload(path, &target, &|n| progress.store(before + n, Ordering::Relaxed))?;
        }
    }
    Ok(total)
}

/// A host for tests – the SSH server in the test process, on a folder of
/// the test's own – and panels on it, for the app's tests too.
#[cfg(test)]
pub(crate) mod test_host {
    use super::*;
    use platzwart_remote::test_server;

    /// The server's folder holds `docs` and `liesmich.txt`; its key is
    /// known from a known_hosts of the test's own, the panel logs in with
    /// a key.
    pub(crate) struct Host {
        profile: Profile,
        known: PathBuf,
        /// The test's folder (for the test to take away at the end).
        pub dir: PathBuf,
        /// The server's folder, inside `dir`.
        pub root: PathBuf,
    }

    /// A host on a folder of its own for the test `name`.
    pub(crate) fn host(name: &str) -> Host {
        let dir = std::env::temp_dir().join(format!("platzwart-remote-panel-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("server");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("liesmich.txt"), "Hallo").unwrap();
        let port = test_server::start(root.clone());
        let known = dir.join("known_hosts");
        std::fs::write(&known, test_server::known_hosts_line(port)).unwrap();
        let key = dir.join("key");
        std::fs::write(&key, test_server::CLIENT_KEY).unwrap();
        let mut profile = Profile::new("Testserver", "127.0.0.1", test_server::USER);
        profile.port = port;
        profile.key_file = Some(key);
        Host { profile, known, dir, root }
    }

    impl RemotePanel {
        /// A panel on `host`, connecting.
        pub(crate) fn on_host(host: &Host, window: &mut Window, cx: &mut Context<Self>) -> Self {
            let mut panel = Self::new(host.profile.clone(), window, cx);
            panel.known_hosts = host.known.clone();
            panel.start(window, cx);
            panel
        }

        /// The folder shown and the names listed.
        pub(crate) fn shown_folder(&self) -> (String, Vec<String>) {
            (self.path.clone(), self.shown().iter().map(|e| e.name.clone()).collect())
        }

        /// The names selected, in the list's order.
        pub(crate) fn selected_names(&self) -> Vec<String> {
            self.selection().into_iter().map(|e| e.name).collect()
        }

        /// The name of the entry edited in place, if one is.
        pub(crate) fn name_edited(&self) -> Option<String> {
            self.editing.as_ref().map(|e| e.entry.name.clone())
        }

        pub(crate) fn address_focus(&self, cx: &App) -> FocusHandle {
            self.address.focus_handle(cx)
        }

        /// Why it is not ready (for a test's failure).
        pub(crate) fn not_ready(&self) -> String {
            match &self.state {
                State::Failed(error) => error.clone(),
                State::Connecting => "connecting".into(),
                State::Ready => self.busy.clone().unwrap_or_else(|| "nothing shown".into()),
            }
        }
    }

    /// Waits until nothing runs and a folder is shown.
    pub(crate) fn ready(panel: &Entity<RemotePanel>, cx: &mut VisualTestContext) -> bool {
        for _ in 0..100 {
            cx.run_until_parked();
            if panel.read_with(cx, |p, _| p.busy.is_none() && !p.path.is_empty()) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::RemotePanel;
    use super::test_host::{host, ready};
    use gpui_kit::component::input::InputEvent;
    use gpui_kit::AppContext as _;
    use gpui_kit::{Entity, Focusable as _, Modifiers, TestAppContext, VisualTestContext};
    use std::path::PathBuf;

    /// A panel logged in to a host of the test's own (see
    /// [`host`](super::test_host::host)) showing its start folder. The
    /// panel, the test's folder and the server's.
    fn on_test_server(cx: &mut TestAppContext, name: &str) -> (Entity<RemotePanel>, VisualTestContext, PathBuf, PathBuf) {
        cx.update(gpui_kit::init);
        let host = host(name);
        // In a window's root, as in the app: dialogs open there.
        let mut made = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| RemotePanel::on_host(&host, window, cx));
            made = Some(view.clone());
            gpui_kit::base::Root::new(view, window, cx)
        });
        let panel = made.expect("the panel");
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        assert!(ready(&panel, &mut cx), "{}", panel.read_with(&cx, |p, _| p.not_ready()));
        (panel, cx, host.dir, host.root)
    }

    /// The panel lists the host's start folder and uploads a dropped file
    /// into it.
    #[gpui_kit::test]
    fn browses_a_host(cx: &mut TestAppContext) {
        let (panel, mut cx, dir, root) = on_test_server(cx, "browse");
        let cx = &mut cx;
        let names: Vec<String> = panel.read_with(cx, |p, _| p.entries.iter().map(|e| e.name.clone()).collect());
        assert_eq!(names, ["docs", "liesmich.txt"]);

        let upload = dir.join("hoch.txt");
        std::fs::write(&upload, "rauf").unwrap();
        panel.update(cx, |p, cx| p.upload(vec![upload], cx));
        assert!(ready(&panel, cx));
        assert_eq!(std::fs::read_to_string(root.join("hoch.txt")).unwrap(), "rauf");
        assert!(panel.read_with(cx, |p, _| p.entries.iter().any(|e| e.name == "hoch.txt")));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// "New folder" makes the folder on the host at once, under a free
    /// name, and has its name edited in the row: typed over and Enter
    /// renames it. Escape takes a new one away again – not once something
    /// is in it. "Rename" edits in place too.
    #[gpui_kit::test]
    fn new_folders_are_named_in_place(cx: &mut TestAppContext) {
        let (panel, mut cx, dir, root) = on_test_server(cx, "new");
        let cx = &mut cx;
        let editing = |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.editing.as_ref().map(|e| e.entry.name.clone()));
        let names = |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>());
        let status = |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.status.clone().unwrap_or_default());
        let new_folder = tr!("New folder");

        panel.update_in(cx, |p, window, cx| p.new_folder(window, cx));
        assert!(ready(&panel, cx));
        assert!(root.join(new_folder).is_dir(), "made at once");
        assert_eq!(editing(cx).as_deref(), Some(new_folder), "its name edited in place");
        cx.simulate_input("Projekte");
        cx.simulate_keystrokes("enter");
        assert!(ready(&panel, cx));
        assert!(root.join("Projekte").is_dir() && !root.join(new_folder).exists());
        assert_eq!((names(cx), editing(cx)), (vec!["docs".to_string(), "Projekte".into(), "liesmich.txt".into()], None));

        // Next to one of that name: the first number free. Escape: gone.
        std::fs::create_dir(root.join(new_folder)).unwrap();
        let second = format!("{new_folder} (2)");
        panel.update_in(cx, |p, window, cx| p.new_folder(window, cx));
        assert!(ready(&panel, cx));
        assert_eq!(editing(cx), Some(second.clone()));
        cx.simulate_input("weg");
        cx.simulate_keystrokes("escape");
        assert!(ready(&panel, cx));
        assert!(!root.join(&second).exists() && !root.join("weg").exists() && root.join(new_folder).is_dir());
        assert_eq!(editing(cx), None);
        assert!(!names(cx).contains(&second));

        // Something put into it meanwhile: it stays, and says why.
        panel.update_in(cx, |p, window, cx| p.new_folder(window, cx));
        assert!(ready(&panel, cx));
        std::fs::write(root.join(&second).join("drin.txt"), "x").unwrap();
        cx.simulate_keystrokes("escape");
        assert!(ready(&panel, cx));
        assert!(root.join(&second).join("drin.txt").is_file());
        assert!(status(cx).contains(&second), "{}", status(cx));

        // "Rename": the name before the extension typed over.
        let entry = panel.read_with(cx, |p, _| p.entries.iter().find(|e| e.name == "liesmich.txt").cloned().unwrap());
        panel.update_in(cx, |p, window, cx| p.rename(entry, window, cx));
        cx.simulate_input("lies");
        cx.simulate_keystrokes("enter");
        assert!(ready(&panel, cx));
        assert_eq!(std::fs::read_to_string(root.join("lies.txt")).unwrap(), "Hallo");

        // Left for the address field: renamed, and the focus stays there.
        // (The field hears of it on the next frame, which a window in a
        // test does not draw: told by hand.)
        let entry = panel.read_with(cx, |p, _| p.entries.iter().find(|e| e.name == "Projekte").cloned().unwrap());
        panel.update_in(cx, |p, window, cx| p.rename(entry, window, cx));
        cx.simulate_input("Archiv");
        let field = panel.update_in(cx, |p, window, cx| {
            window.focus(&p.address.focus_handle(cx), cx);
            p.editing.as_ref().map(|e| e.input.clone()).expect("the name field")
        });
        field.update(cx, |_, cx| cx.emit(InputEvent::Blur));
        assert!(ready(&panel, cx));
        assert!(root.join("Archiv").is_dir());
        assert!(panel.update_in(cx, |p, window, cx| p.address.focus_handle(cx).is_focused(window)), "the address keeps the focus");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// F2 in the list renames the entry selected, in place – nothing with
    /// none selected, nor while typing in the panel's address field.
    #[gpui_kit::test]
    fn f2_renames_in_place(cx: &mut TestAppContext) {
        let (panel, mut cx, dir, root) = on_test_server(cx, "f2");
        let cx = &mut cx;
        let editing = |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.editing.as_ref().map(|e| e.entry.name.clone()));
        panel.update_in(cx, |p, window, cx| p.focus.focus(window, cx));
        cx.simulate_keystrokes("f2");
        assert_eq!(editing(cx), None, "none selected");

        let ix = panel.read_with(cx, |p, _| p.entries.iter().position(|e| e.name == "liesmich.txt").unwrap());
        panel.update(cx, |p, cx| p.click(ix, Modifiers::none(), 1, cx));
        panel.update_in(cx, |p, window, cx| window.focus(&p.address.focus_handle(cx), cx));
        cx.simulate_keystrokes("f2");
        assert_eq!(editing(cx), None, "typing in the address field");

        panel.update_in(cx, |p, window, cx| p.focus.focus(window, cx));
        cx.simulate_keystrokes("f2");
        assert_eq!(editing(cx).as_deref(), Some("liesmich.txt"));
        cx.simulate_input("lies");
        cx.simulate_keystrokes("enter");
        assert!(ready(&panel, cx));
        assert_eq!(std::fs::read_to_string(root.join("lies.txt")).unwrap(), "Hallo");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The list's keys, as in the Files panel: arrows (Shift extends, Ctrl
    /// moves the cursor alone, Ctrl+Space puts in or out), Ctrl+A, Escape,
    /// letters, Home, Enter into a folder, Backspace up, Del after asking.
    #[gpui_kit::test]
    fn keys_like_in_the_files_panel(cx: &mut TestAppContext) {
        let (panel, mut cx, dir, root) = on_test_server(cx, "keys");
        let cx = &mut cx;
        for name in ["alpha.txt", "beta.txt", "gamma.txt"] {
            std::fs::write(root.join(name), name).unwrap();
        }
        panel.update(cx, |p, cx| p.refresh(cx));
        assert!(ready(&panel, cx));
        let selected = |cx: &mut VisualTestContext| {
            panel.read_with(cx, |p, _| p.shown().iter().filter(|e| p.selected.contains(&e.path)).map(|e| e.name.clone()).collect::<Vec<_>>())
        };
        let path = |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.path.clone());
        panel.update_in(cx, |p, window, cx| p.focus.focus(window, cx));

        cx.simulate_keystrokes("down");
        assert_eq!(selected(cx), ["docs"], "down: the first");
        cx.simulate_keystrokes("down down shift-down shift-down");
        assert_eq!(selected(cx), ["beta.txt", "gamma.txt", "liesmich.txt"]);
        cx.simulate_keystrokes("ctrl-up ctrl-space");
        assert_eq!(selected(cx), ["beta.txt", "liesmich.txt"], "the cursor's entry out");
        cx.simulate_keystrokes("ctrl-a");
        assert_eq!(selected(cx).len(), 5);
        cx.simulate_keystrokes("escape");
        assert!(selected(cx).is_empty());
        cx.simulate_input("g");
        assert_eq!(selected(cx), ["gamma.txt"], "a letter: the first name with it");

        cx.simulate_keystrokes("home enter");
        assert!(ready(&panel, cx));
        assert_eq!(path(cx), "/docs");
        cx.simulate_keystrokes("backspace");
        assert!(ready(&panel, cx));
        assert_eq!(path(cx), "/");
        cx.simulate_keystrokes("home");
        assert_eq!(selected(cx), ["docs"], "Home with nothing selected yet: the first");
        cx.simulate_keystrokes("end");
        assert_eq!(selected(cx), ["liesmich.txt"]);

        // Del asks; Enter there deletes on the host.
        cx.simulate_input("a");
        assert_eq!(selected(cx), ["alpha.txt"]);
        cx.simulate_keystrokes("delete");
        assert!(root.join("alpha.txt").exists(), "not before asking");
        cx.simulate_keystrokes("enter");
        assert!(ready(&panel, cx));
        assert!(!root.join("alpha.txt").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A right click on the empty area below the rows opens the menu of
    /// the folder shown: a new folder there (named in place), read it
    /// again, copy its path. One on a row still opens the entry's menu.
    #[gpui_kit::test]
    fn the_empty_area_has_the_folders_menu(cx: &mut TestAppContext) {
        use gpui_kit::test::TestQueryExt as _;
        use gpui_kit::{MouseButton, point, px, size};
        let (panel, mut cx, dir, root) = on_test_server(cx, "menu");
        let cx = &mut cx;
        cx.simulate_resize(size(px(800.), px(500.)));
        cx.run_until_parked();
        let right_click = |cx: &mut VisualTestContext, at| {
            cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
            cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
            cx.run_until_parked();
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        };
        let click_item = |cx: &mut VisualTestContext, label: &str| {
            let item = cx.update(|window, _| window.try_find_by_label(label)).unwrap_or_else(|| panic!("“{label}” in the menu"));
            cx.simulate_click(item.bounds().center(), Modifiers::none());
            cx.run_until_parked();
        };
        let has = |cx: &mut VisualTestContext, label: &str| cx.update(|window, _| window.try_find_by_label(label).is_some());
        let below = point(px(400.), px(400.));

        // "Read again".
        std::fs::write(root.join("neu.txt"), "x").unwrap();
        right_click(cx, below);
        assert!(!has(cx, tr!("Open")), "nothing about an entry");
        click_item(cx, tr!("Read again"));
        assert!(ready(&panel, cx));
        assert!(panel.read_with(cx, |p, _| p.shown_folder().1.contains(&"neu.txt".to_string())));

        // "Copy as path": the folder's.
        right_click(cx, below);
        click_item(cx, tr!("Copy as path"));
        assert_eq!(cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text())).as_deref(), Some("/"));

        // "New folder": made there, its name edited in place.
        right_click(cx, below);
        click_item(cx, tr!("New folder"));
        assert!(ready(&panel, cx));
        assert!(root.join(tr!("New folder")).is_dir());
        assert_eq!(panel.read_with(cx, |p, _| p.name_edited()).as_deref(), Some(tr!("New folder")));
        cx.simulate_keystrokes("enter");
        assert!(ready(&panel, cx));

        // On a row: the entry's menu.
        let row = cx.debug_bounds("remote-row-1").expect("the row drawn");
        right_click(cx, row.center());
        assert!(has(cx, tr!("Open")) && has(cx, tr!("Delete on the host")), "the entry's menu");
        assert!(!has(cx, tr!("Read again")));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The column titles sort: a click by that column, another the other
    /// way round – folders first either way. The selection stays, and so
    /// does the order when the folder is read again.
    #[gpui_kit::test]
    fn the_columns_sort(cx: &mut TestAppContext) {
        use gpui_kit::{px, size};
        let (panel, mut cx, dir, root) = on_test_server(cx, "sort");
        let cx = &mut cx;
        // liesmich.txt: 5 bytes, written now.
        for (name, len, secs) in [("a.txt", 100, 2_000_000), ("z.txt", 50, 1_000_000)] {
            let file = std::fs::File::create(root.join(name)).unwrap();
            file.set_len(len).unwrap();
            file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)).unwrap();
        }
        cx.simulate_resize(size(px(800.), px(500.)));
        panel.update(cx, |p, cx| p.refresh(cx));
        assert!(ready(&panel, cx));
        let names = |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.shown_folder().1);
        let selected = |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.selection().into_iter().map(|e| e.name).collect::<Vec<_>>());
        let click = |cx: &mut VisualTestContext, column: &str| {
            let title = cx.debug_bounds(format!("remote-sort-{column}").leak()).expect("the title drawn");
            cx.simulate_click(title.center(), Modifiers::none());
            cx.run_until_parked();
        };
        assert_eq!(names(cx), ["docs", "a.txt", "liesmich.txt", "z.txt"], "by name");
        click(cx, "name");
        assert_eq!(names(cx), ["docs", "z.txt", "liesmich.txt", "a.txt"], "by name, the other way");
        panel.update(cx, |p, cx| p.click(2, Modifiers::none(), 1, cx));
        click(cx, "size");
        assert_eq!(names(cx), ["docs", "liesmich.txt", "z.txt", "a.txt"], "by size");
        click(cx, "size");
        assert_eq!(names(cx), ["docs", "a.txt", "z.txt", "liesmich.txt"], "by size, the other way");
        click(cx, "modified");
        assert_eq!(names(cx), ["docs", "z.txt", "a.txt", "liesmich.txt"], "by date");
        click(cx, "modified");
        assert_eq!(names(cx), ["docs", "liesmich.txt", "a.txt", "z.txt"], "by date, the other way");
        assert_eq!(selected(cx), ["liesmich.txt"], "the selection stays");
        panel.update(cx, |p, cx| p.refresh(cx));
        assert!(ready(&panel, cx));
        assert_eq!(names(cx), ["docs", "liesmich.txt", "a.txt", "z.txt"], "read again: sorted the same");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A right-click on a column's title opens its value filter – here the
    /// sizes, in ranges, with how many entries have each. Each range checked
    /// narrows the list at once, several at once; the sort goes on within
    /// it, the folder read again stays filtered, the status says how many
    /// are shown. While the filter is open, letters go into its search –
    /// the list does not jump –, Escape gives the keys back to the list;
    /// "Show all" lifts it.
    #[gpui_kit::test]
    fn the_value_filter_narrows_the_list(cx: &mut TestAppContext) {
        use crate::value_filter::size_bucket;
        use gpui_kit::{MouseButton, px, size};
        let (panel, mut cx, dir, root) = on_test_server(cx, "value-filter");
        let cx = &mut cx;
        for (name, len) in [("a.txt", 100), ("bild.png", 2_000_000)] {
            std::fs::File::create(root.join(name)).unwrap().set_len(len).unwrap();
        }
        cx.simulate_resize(size(px(800.), px(500.)));
        panel.update(cx, |p, cx| p.refresh(cx));
        assert!(ready(&panel, cx));
        let names = |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.shown_folder().1);
        assert_eq!(names(cx), ["docs", "a.txt", "bild.png", "liesmich.txt"]);

        let title = cx.debug_bounds("remote-sort-size").expect("the title drawn");
        cx.simulate_mouse_down(title.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(title.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        let filter = panel.read_with(cx, |p, _| p.value_filter()).expect("open");
        let mut expected = vec![(size_bucket(5), 2), (size_bucket(2_000_000), 1), ("–".to_string(), 1)];
        expected.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let shown = filter.read_with(cx, |f, cx| f.shown(cx));
        assert_eq!(shown, expected);
        let row_of = |value: &str| shown.iter().position(|(v, _)| v == value).unwrap();

        cx.simulate_input("l");
        assert_eq!(panel.read_with(cx, |p, _| p.cursor.clone()), None, "the list did not jump to liesmich.txt");
        cx.simulate_keystrokes("backspace");

        let click = |cx: &mut VisualTestContext, selector: String| {
            let bounds = cx.debug_bounds(selector.clone().leak()).unwrap_or_else(|| panic!("{selector} drawn"));
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };
        click(cx, format!("value-filter-row-{}", row_of(&size_bucket(5))));
        assert_eq!(names(cx), ["a.txt", "liesmich.txt"], "live");
        click(cx, format!("value-filter-row-{}", row_of(&size_bucket(2_000_000))));
        assert_eq!(names(cx), ["a.txt", "bild.png", "liesmich.txt"], "two ranges");
        assert_eq!(panel.read_with(cx, |p, _| p.filtered_counts()), Some((3, 4)));

        cx.simulate_keystrokes("escape");
        assert!(panel.read_with(cx, |p, _| p.value_filter().is_none()), "closed");
        let focused = cx.update(|window, cx| panel.read(cx).focus_handle(cx).is_focused(window));
        assert!(focused, "the keys back with the list");
        cx.simulate_keystrokes("l");
        assert_eq!(panel.read_with(cx, |p, _| p.selected_names()), ["liesmich.txt"], "letters jump again");

        let sort = cx.debug_bounds("remote-sort-name").expect("the title drawn");
        cx.simulate_click(sort.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(names(cx), ["liesmich.txt", "bild.png", "a.txt"], "sorted within the filter");
        panel.update(cx, |p, cx| p.refresh(cx));
        assert!(ready(&panel, cx));
        assert_eq!(names(cx), ["liesmich.txt", "bild.png", "a.txt"], "read again: still filtered");

        cx.simulate_mouse_down(title.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(title.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        click(cx, "value-filter-show-all".to_string());
        assert_eq!(names(cx).len(), 4);
        assert_eq!(panel.read_with(cx, |p, _| p.filtered_counts()), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Many entries' values are counted on a thread ("Loading …"
    /// meanwhile), a few right away; dates in Explorer's groups.
    #[gpui_kit::test]
    fn many_entries_are_counted_on_a_thread(cx: &mut TestAppContext) {
        use super::SortBy;
        use gpui_kit::{point, px};
        let (panel, mut cx, dir, _) = on_test_server(cx, "value-count");
        let cx = &mut cx;
        let entry = |n: usize| platzwart_remote::Entry {
            name: format!("teil{n}.dat"),
            path: format!("/viele/teil{n}.dat"),
            is_dir: false,
            size: 10,
            modified: 0,
        };
        let many = crate::value_filter::THREAD_FROM;
        panel.update(cx, |p, cx| p.show_dir("/viele".into(), (0..many).map(entry).collect(), cx));
        let open = |cx: &mut VisualTestContext| {
            panel.update_in(cx, |p, window, cx| p.open_value_filter(SortBy::Modified, point(px(40.), px(10.)), window, cx));
            panel.read_with(cx, |p, _| p.value_filter()).expect("open at once")
        };
        let filter = open(cx);
        assert!(filter.read_with(cx, |f, cx| f.is_counting(cx)), "counting on a thread");
        cx.run_until_parked();
        let unknown = crate::model::DateGroup::Unknown.label().to_string();
        assert_eq!(filter.read_with(cx, |f, cx| f.shown(cx)), [(unknown.clone(), many)]);

        panel.update(cx, |p, cx| p.show_dir("/wenige".into(), (0..3).map(entry).collect(), cx));
        let filter = open(cx);
        assert!(!filter.read_with(cx, |f, cx| f.is_counting(cx)), "a few: counted right away");
        assert_eq!(filter.read_with(cx, |f, cx| f.shown(cx)), [(unknown, 3)]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Back and forward go through the folders opened, as in the Files
    /// panel – the toolbar's arrows, the mouse's side buttons (Alt+←/→ are
    /// the window's: see the app's tests). Reading again is no step of its
    /// own; opening another folder after going back ends the way forward.
    #[gpui_kit::test]
    fn back_and_forward(cx: &mut TestAppContext) {
        use gpui_kit::{MouseButton, NavigationDirection, point, px, size};
        let (panel, mut cx, dir, root) = on_test_server(cx, "history");
        let cx = &mut cx;
        std::fs::create_dir(root.join("docs/inner")).unwrap();
        cx.simulate_resize(size(px(800.), px(500.)));
        cx.run_until_parked();
        let path = |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.path.clone());
        let go = |cx: &mut VisualTestContext, to: &str| {
            panel.update(cx, |p, cx| p.open_dir(to.into(), cx));
            assert!(ready(&panel, cx));
        };
        let side = |cx: &mut VisualTestContext, direction| {
            let at = point(px(400.), px(400.));
            cx.simulate_mouse_down(at, MouseButton::Navigate(direction), Modifiers::none());
            cx.simulate_mouse_up(at, MouseButton::Navigate(direction), Modifiers::none());
            assert!(ready(&panel, cx));
        };
        let button = |cx: &mut VisualTestContext, which: &'static str| {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let button = cx.debug_bounds(which).unwrap_or_else(|| panic!("{which} drawn"));
            cx.simulate_click(button.center(), Modifiers::none());
            assert!(ready(&panel, cx));
        };

        go(cx, "/docs");
        go(cx, "/docs/inner");
        panel.update(cx, |p, cx| p.refresh(cx));
        assert!(ready(&panel, cx));
        side(cx, NavigationDirection::Back);
        assert_eq!(path(cx), "/docs", "read again: no step of its own");
        button(cx, "remote-back");
        assert_eq!(path(cx), "/");
        side(cx, NavigationDirection::Back);
        assert_eq!(path(cx), "/", "nothing further back");
        side(cx, NavigationDirection::Forward);
        assert_eq!(path(cx), "/docs");
        button(cx, "remote-forward");
        assert_eq!(path(cx), "/docs/inner");

        // Back, then another folder: nothing forward any more.
        side(cx, NavigationDirection::Back);
        assert_eq!(path(cx), "/docs");
        panel.update(cx, |p, cx| p.go_up(cx));
        assert!(ready(&panel, cx));
        side(cx, NavigationDirection::Forward);
        assert_eq!(path(cx), "/", "nothing forward");
        side(cx, NavigationDirection::Back);
        assert_eq!(path(cx), "/docs");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Dragging from the empty area below the rows marks a range – from
    /// the last row up to the pointer –, a rubber band drawn meanwhile.
    /// The press lets go of the selection; with Ctrl it stays and the range
    /// comes on top. A press on a row is no band.
    #[gpui_kit::test]
    fn a_band_from_below_the_rows_selects(cx: &mut TestAppContext) {
        use gpui_kit::{MouseButton, point, px, size};
        let (panel, mut cx, dir, root) = on_test_server(cx, "band");
        let cx = &mut cx;
        for name in ["a.txt", "b.txt"] {
            std::fs::write(root.join(name), name).unwrap();
        }
        cx.simulate_resize(size(px(800.), px(500.)));
        panel.update(cx, |p, cx| p.refresh(cx));
        assert!(ready(&panel, cx));
        assert_eq!(panel.read_with(cx, |p, _| p.shown_folder().1), ["docs", "a.txt", "b.txt", "liesmich.txt"]);
        let selected = |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.selection().into_iter().map(|e| e.name).collect::<Vec<_>>());
        let band = |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.band().is_some());
        let row = |cx: &mut VisualTestContext, ix: usize| cx.debug_bounds(format!("remote-row-{ix}").leak()).expect("the row drawn").center();
        let below = point(px(400.), px(400.));
        let left = Some(MouseButton::Left);

        panel.update(cx, |p, cx| p.click(1, Modifiers::none(), 1, cx));
        cx.simulate_mouse_down(below, MouseButton::Left, Modifiers::none());
        assert!(selected(cx).is_empty(), "the press lets go");
        let at = row(cx, 2);
        cx.simulate_mouse_move(at, left, Modifiers::none());
        assert_eq!(selected(cx), ["b.txt", "liesmich.txt"]);
        assert!(band(cx), "a band drawn");
        let at = row(cx, 1);
        cx.simulate_mouse_move(at, left, Modifiers::none());
        assert_eq!(selected(cx), ["a.txt", "b.txt", "liesmich.txt"]);
        cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
        assert!(!band(cx), "gone with the button");
        assert_eq!(selected(cx), ["a.txt", "b.txt", "liesmich.txt"], "the range stays");

        // With Ctrl: what was selected stays.
        panel.update(cx, |p, cx| p.click(0, Modifiers::none(), 1, cx));
        cx.simulate_mouse_down(below, MouseButton::Left, Modifiers::control());
        assert_eq!(selected(cx), ["docs"]);
        let at = row(cx, 3);
        cx.simulate_mouse_move(at, left, Modifiers::control());
        cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::control());
        assert_eq!(selected(cx), ["docs", "liesmich.txt"]);

        // A plain click on one of those selected: pressed, the selection
        // stays (to be dragged); let go, that one alone.
        let at = row(cx, 3);
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        assert_eq!(selected(cx), ["docs", "liesmich.txt"], "pressed");
        cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
        assert_eq!(selected(cx), ["liesmich.txt"], "let go");

        // On a row: that row, no band.
        let at = row(cx, 2);
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        let to = row(cx, 0);
        cx.simulate_mouse_move(to, left, Modifiers::none());
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        assert_eq!(selected(cx), ["b.txt"]);
        assert!(!band(cx));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Ctrl+C (and Ctrl+X) puts the selection's paths on the clipboard and
    /// remembers the entries: pasted into a local folder they are
    /// downloaded there – not once something else was copied. Ctrl+V and
    /// "Paste" below the rows upload the local files on the clipboard
    /// (here the tests' own, never the system's).
    #[gpui_kit::test]
    fn copy_and_paste(cx: &mut TestAppContext) {
        use super::{CLIPBOARD_FILES, paste_remote};
        use gpui_kit::test::TestQueryExt as _;
        use gpui_kit::{ClipboardItem, MouseButton, point, px, size};
        let (panel, mut cx, dir, root) = on_test_server(cx, "clip");
        let cx = &mut cx;
        cx.simulate_resize(size(px(800.), px(500.)));
        let clipboard = |cx: &mut VisualTestContext| cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
        let status = |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.status.clone().unwrap_or_default());
        panel.update_in(cx, |p, window, cx| p.focus.focus(window, cx));

        // Ctrl+C: the paths; pasted into a local folder: downloaded there.
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        assert_eq!(clipboard(cx).as_deref(), Some("/docs\n/liesmich.txt"));
        let local = dir.join("lokal");
        std::fs::create_dir(&local).unwrap();
        assert!(cx.update(|_, cx| paste_remote(local.clone(), cx)));
        assert!(ready(&panel, cx));
        assert_eq!(std::fs::read_to_string(local.join("liesmich.txt")).unwrap(), "Hallo");
        assert!(local.join("docs").is_dir());

        // Something else copied since: nothing from the host.
        cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("anderes".into())));
        assert!(!cx.update(|_, cx| paste_remote(dir.join("nirgends"), cx)));
        // Ctrl+X copies too: nothing leaves the host.
        cx.simulate_keystrokes("ctrl-x");
        assert_eq!(clipboard(cx).as_deref(), Some("/docs\n/liesmich.txt"));
        assert!(root.join("liesmich.txt").is_file());

        // Ctrl+V: local files uploaded; none on the clipboard: said so.
        let upload = dir.join("hoch.txt");
        std::fs::write(&upload, "rauf").unwrap();
        CLIPBOARD_FILES.set(Some(vec![upload]));
        cx.simulate_keystrokes("ctrl-v");
        assert!(ready(&panel, cx));
        assert_eq!(std::fs::read_to_string(root.join("hoch.txt")).unwrap(), "rauf");
        CLIPBOARD_FILES.set(None);
        cx.simulate_keystrokes("ctrl-v");
        assert_eq!(status(cx), tr!("No files on the clipboard"));

        // "Paste" below the rows.
        let other = dir.join("zwei.txt");
        std::fs::write(&other, "zwei").unwrap();
        CLIPBOARD_FILES.set(Some(vec![other]));
        let below = point(px(400.), px(400.));
        cx.simulate_mouse_down(below, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(below, MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let item = cx.update(|window, _| window.try_find_by_label(tr!("Paste"))).expect("“Paste” in the menu");
        cx.simulate_click(item.bounds().center(), Modifiers::none());
        assert!(ready(&panel, cx));
        assert_eq!(std::fs::read_to_string(root.join("zwei.txt")).unwrap(), "zwei");
        CLIPBOARD_FILES.set(None);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A free name: the base, else the first number not there – whatever
    /// the case of the names there.
    #[test]
    fn free_names() {
        let entry = |name: &str| platzwart_remote::Entry { name: name.into(), path: format!("/{name}"), is_dir: true, size: 0, modified: 0 };
        assert_eq!(super::free_name("Neu", &[entry("docs")]), "Neu");
        assert_eq!(super::free_name("Neu", &[entry("neu"), entry("Neu (2)"), entry("Neu (4)")]), "Neu (3)");
    }
}
