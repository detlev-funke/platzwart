// No console window for release builds on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[macro_use]
mod i18n;
#[macro_use]
mod panels;

mod rename_panel;
mod undo;
mod default_explorer;

mod app;
mod app_window;
mod archive_table;
mod appearance;
mod details_panel;
mod dock_skin;
mod exclusion_editor;
mod archive_dialog;
mod clip_plan;
mod clipboard_view;
mod column_fit;
mod assets;
mod favorites;
mod icons;
mod index;
mod layout;
mod lines;
mod entry_menu;
mod menu_custom;
mod preview_panel;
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
mod marks;
mod model;
mod nearby;
mod overview;
mod photos;
mod zoom;
mod chip_help;
mod search_chips;
mod search_terms;
mod shell;
mod single_instance;
mod tiles;
mod type_ahead;
mod trash_dialog;
mod dialog_choices;
mod treemap_view;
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
    // Started by another Platzwart ("Open as administrator"): its settings
    // and where it was. Before anything reads the settings.
    let handover = handover::from_args();
    if let Some(settings) = handover.as_ref().and_then(|(_, h)| h.settings.clone()) {
        platzwart_core::browse::use_config_dir(settings);
    }
    // The folder from the command line (Win+E / "Open folder" when
    // Platzwart replaces Explorer).
    let folder = std::env::args_os().nth(1).map(std::path::PathBuf::from).filter(|p| p.exists());
    // One Platzwart is enough: a later start hands its folder to the one
    // running – which opens a window for it – and ends.
    let single = single_instance::applies(handover.is_some());
    let restarted = std::env::args_os().any(|arg| arg == single_instance::RESTARTED);
    if single && !restarted && single_instance::hand_over(folder.as_deref()) {
        return;
    }
    crash_log::install();
    // The Win+E helper, if switched on but gone (ended by an update, say);
    // never one with administrator rights.
    if single {
        win_e::ensure_running();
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
