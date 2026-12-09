//! Opening a window of Platzwart: the first one at the start, more with
//! Ctrl+N. All windows of a process share one index (see `crate::index`).

use std::path::PathBuf;

use gpui_kit::*;

use crate::handover::Handover;
use crate::{app, appearance, content_memory, lines, overview, preview_limit, zoom};

/// Opens a window – at `bounds` (else centred), on `folder` once the scan
/// has found it, going on from `handover` if one came.
pub fn open(
    bounds: Option<WindowBounds>,
    folder: Option<PathBuf>,
    handover: Option<Handover>,
    cx: &mut App,
) -> Option<Entity<app::Platzwart>> {
    let first = cx.windows().is_empty();
    let options = WindowOptions {
        window_bounds: bounds.or_else(|| Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1500.), px(900.)), cx)))),
        titlebar: Some(TitlebarOptions {
            title: Some("Platzwart".into()),
            ..Default::default()
        }),
        // On Linux the Wayland app id and the X11 WM_CLASS: the desktop
        // finds platzwart.desktop (packaging/linux) and its icon by it.
        app_id: Some("platzwart".into()),
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, |window, cx| {
        appearance::restore(window, cx);
        zoom::restore(window, cx);
        // What holds for the whole process: once.
        if first {
            lines::restore(cx);
            content_memory::restore(cx);
            preview_limit::restore(cx);
        }
        cx.new(|cx| {
            let mut app = app::Platzwart::new(window, cx);
            if let Some(folder) = folder {
                app.start_at(folder);
            }
            match handover {
                Some(handover) => app.take_over(handover, window, cx),
                // What Platzwart can do – at the first start.
                None if first => cx.defer_in(window, |_, window, cx| overview::open_if_due(window, cx)),
                None => {}
            }
            app
        })
    })
    .ok()
    .map(|(handle, app)| {
        // Another window (Ctrl+N, a later start): to the front.
        if !first {
            handle.update(cx, |_, window, _| window.activate_window()).ok();
        }
        app
    })
}

/// The window last in front (see [`front`]).
struct LastActive(AnyWindowHandle);

impl Global for LastActive {}

/// `window` came to the front.
pub fn activated(window: AnyWindowHandle, cx: &mut App) {
    cx.set_global(LastActive(window));
}

/// The window for what concerns none in particular – an offer from a
/// device nearby, files received: the one last in front while it is open,
/// else the first. Every window comes to the same answer.
pub fn front(cx: &App) -> Option<AnyWindowHandle> {
    let windows = cx.windows();
    cx.try_global::<LastActive>().map(|last| last.0).filter(|last| windows.contains(last)).or_else(|| windows.first().copied())
}
