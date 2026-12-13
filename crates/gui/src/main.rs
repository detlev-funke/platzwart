//! platzwart.exe: the app. `main` decides how this start goes, then opens
//! the first window.
//!
//! Ways in:
//! - `--win-e` ([`win_e::ARG`]): the Win+E helper of before, started at
//!   sign-in – it starts the helper of its own (`win_e`) and ends.
//! - `--handover <file>` ([`handover::FLAG`]): "Open as administrator" – this
//!   one takes over the search, the folders, the window of the one before;
//!   that one ends once the window is open.
//! - A later start (Win+E, a double click, "Open folder" while Platzwart
//!   stands in for Explorer): its folder goes to the Platzwart already
//!   running ([`single_instance`]), which opens a window for it; this one
//!   ends. Not with administrator rights: that one stays on its own.
//! - Otherwise: the first Platzwart of the session – it listens for later
//!   starts and opens a window.
//!
//! The layers, from the bottom:
//! - [`index`]: one per process – the tree of all drives and the scans that
//!   fill it (`platzwart_core`), shared by every window.
//! - [`app_window`] opens a window, [`app`] is one: the toolbar, the dock
//!   and the status bar, and its own lens on the index (what its exclusions
//!   leave out).
//! - The panels in the dock ([`app::PanelKind`]): [`files_panel`] (with
//!   [`file_list`] or [`tiles`]), [`folder_tree`], [`treemap_view`],
//!   [`details_panel`], [`preview_panel`], [`console_panel`]; and beside
//!   them [`remote_panel`] (SSH) and [`nearby`] (LocalSend).
//! - The rest are dialogs, menus and helpers those use; file operations go
//!   through `platzwart_shell` and [`undo`].

// No console window for release builds on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[macro_use]
mod i18n;
#[macro_use]
mod panels;

mod rename_panel;
mod right_drag;
mod extract_conflicts;
mod undo;
mod default_explorer;

mod app;
mod app_window;
mod archive_lock;
mod archive_table;
mod background;
mod appearance;
mod changes;
mod changes_panel;
mod details_panel;
mod dock_skin;
mod exclusion_editor;
mod archive_dialog;
mod clip_plan;
mod clipboard_view;
mod own_change;
mod column_fit;
mod assets;
mod favorites;
mod icons;
mod jobs;
mod index;
mod layout;
mod lines;
mod entry_menu;
mod menu_custom;
mod preview_panel;
mod hex_view;
mod line_view;
mod preview_limit;
mod pretty;
mod remote_panel;
mod explorer_menu;
mod console_panel;
mod crypto;
mod content_memory;
mod crash_log;
mod file_list;
mod files_panel;
mod folder_views;
mod folder_tree;
mod group_dialog;
mod handover;
mod host_dialog;
mod hosts;
mod login_dialog;
mod marks;
mod model;
mod nearby;
mod overview;
mod photos;
mod zoom;
mod chip;
mod chip_help;
mod search_bar;
mod search_chips;
mod search_terms;
mod shell;
mod single_instance;
mod tables;
mod tiles;
mod type_ahead;
mod trash_dialog;
mod dialog_choices;
mod treemap_view;
mod update;
mod value_filter;
mod version;
mod win_e;
mod visits;


fn main() {
    // Started as the Win+E helper of before (at sign-in): the helper of its
    // own takes over (see `win_e`).
    if std::env::args_os().nth(1).is_some_and(|arg| arg == win_e::ARG) {
        win_e::ensure_running();
        return;
    }
    // Started by another Platzwart ("Open as administrator"): where it was.
    // The settings are this account's own (see `handover`).
    let handover = handover::from_args();
    // The folder from the command line (Win+E / "Open folder" when
    // Platzwart replaces Explorer).
    let folder = std::env::args_os().nth(1).map(default_explorer::folder_arg).filter(|p| p.exists());
    // One Platzwart is enough: a later start sends its folder to the one
    // running – which opens a window for it – and ends.
    let single = single_instance::applies(handover.is_some());
    let restarted = std::env::args_os().any(|arg| arg == single_instance::RESTARTED);
    if single && !restarted && single_instance::send_to_running(folder.as_deref()) {
        return;
    }
    crash_log::install();
    // Where this Platzwart runs from, before an update may replace it.
    update::remember_program();
    // The Win+E helper, if switched on but gone (ended by an update, say);
    // never one with administrator rights.
    if single {
        win_e::ensure_running();
        // Opening folders, if switched on: through a helper and a
        // platzwart.exe that are there (an update may have moved it).
        default_explorer::repair();
        // What an update left: the program put aside, old downloads.
        update::clean_up();
    }
    let application = gpui_kit::application().with_assets(assets::AppAssets);
    // macOS hands a running app what it should open (Finder, `open`).
    let (opened, to_open) = async_channel::unbounded::<std::path::PathBuf>();
    application.on_open_urls(move |urls| {
        for folder in single_instance::folders_of_urls(&urls) {
            opened.send_blocking(folder).ok();
        }
    });
    application.run(move |cx| {
        gpui_kit::init(cx);
        i18n::init();
        // Started with administrator rights ("Open as administrator"): read
        // every folder, past its permissions – else most locked ones (System
        // Volume Information, other users' folders) stay locked even so.
        shell::enable_backup_reading();
        // Linux: whether the file manager has a properties dialog (D-Bus),
        // asked before the first menu.
        shell::ask_ahead();

        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        // Later starts: a window each.
        let requests = if single { single_instance::listen(restarted) } else { None };
        cx.spawn(async move |cx| {
            let Some(requests) = requests else { return };
            while let Ok(request) = requests.recv().await {
                cx.update(|cx| app_window::open(None, request.folder, None, cx));
            }
        })
        .detach();
        cx.spawn(async move |cx| {
            while let Ok(folder) = to_open.recv().await {
                cx.update(|cx| app_window::open(None, Some(folder), None, cx));
            }
        })
        .detach();

        let (handover_file, handover) = handover.unzip();
        // Handed over: where the window of the one before was.
        let bounds = handover.as_ref().and_then(|h| h.window);
        app_window::open(bounds, folder, handover, cx).expect("failed to open window");
        cx.activate(true);
        // The window is there: the one before may go.
        if let Some(file) = handover_file {
            handover::remove(&file);
        }
    });
}
