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
mod host_dialog;
mod hosts;
mod marks;
mod model;
mod nearby;
mod photos;
mod zoom;
mod chip_help;
mod search_chips;
mod search_terms;
mod shell;
mod tiles;
mod trash_dialog;
mod treemap_view;
mod version;
mod visits;

use gpui_kit::*;

fn main() {
    crash_log::install();
    gpui_kit::application().with_assets(assets::AppAssets).run(|cx| {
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

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1500.), px(900.)),
                cx,
            ))),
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
            cx.new(|cx| app::Platzwart::new(window, cx))
        })
        .expect("failed to open window");
        cx.activate(true);
    });
}
