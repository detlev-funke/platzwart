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
mod appearance;
mod details_panel;
mod dock_skin;
mod exclusion_editor;
mod archive_dialog;
mod clip_plan;
mod clipboard_view;
mod assets;
mod favorites;
mod icons;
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
mod tiles;
mod type_ahead;
mod trash_dialog;
mod dialog_choices;
mod treemap_view;
mod version;
mod visits;

use gpui_kit::*;

fn main() {
    // Started by another Platzwart ("Open as administrator"): its settings
    // and where it was. Before anything reads the settings.
    let handover = handover::from_args();
    if let Some(settings) = handover.as_ref().and_then(|(_, h)| h.settings.clone()) {
        platzwart_core::browse::use_config_dir(settings);
    }
    crash_log::install();
    gpui_kit::application().with_assets(assets::AppAssets).run(move |cx| {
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

        let (handover_file, handover) = handover.unzip();
        let options = WindowOptions {
            // Handed over: where the window of the one before was.
            window_bounds: handover.as_ref().and_then(|h| h.window).or_else(|| {
                Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1500.), px(900.)), cx)))
            }),
            titlebar: Some(TitlebarOptions {
                title: Some("Platzwart".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| {
            appearance::restore(window, cx);
            zoom::restore(window, cx);
            lines::restore(cx);
            content_memory::restore(cx);
            preview_limit::restore(cx);
            cx.new(|cx| {
                let mut app = app::Platzwart::new(window, cx);
                match handover {
                    Some(handover) => app.take_over(handover, window, cx),
                    // What Platzwart can do – at the first start.
                    None => cx.defer_in(window, |_, window, cx| overview::open_if_due(window, cx)),
                }
                app
            })
        })
        .expect("failed to open window");
        cx.activate(true);
        // The window is there: the one before may go.
        if let Some(file) = handover_file {
            handover::remove(&file);
        }
    });
}
