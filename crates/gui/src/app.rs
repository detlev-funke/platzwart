//! Main window: path bar, size table, status bar.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::table::{DataTable, TableEvent, TableState};
use gpui_kit::component::{ActiveTheme as _, h_flex, h_resizable, resizable_panel, v_flex};
use gpui_kit::*;
use platzwart_core::{FsTree, NodeId, Progress, ScanError, format};

use crate::tree_table::TreeDelegate;
use crate::treemap_view::{TreemapEvent, TreemapView};

struct ScanJob {
    root: PathBuf,
    progress: Arc<Progress>,
    started: Instant,
    _tasks: [Task<()>; 2],
}

pub struct Platzwart {
    path_input: Entity<InputState>,
    table: Entity<TableState<TreeDelegate>>,
    treemap: Entity<TreemapView>,
    /// Set while the table selection follows a treemap click, so the
    /// resulting `SelectRow` does not move the treemap again.
    selecting_from_treemap: Option<NodeId>,
    scan: Option<ScanJob>,
    status: SharedString,
    _subscriptions: Vec<Subscription>,
}

impl Platzwart {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let start_path = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Ordner oder Laufwerk, z. B. C:\\ oder /Users")
                .default_value(start_path)
        });
        let table = cx.new(|cx| TableState::new(TreeDelegate::default(), window, cx));
        let treemap = cx.new(|_| TreemapView::new());

        let subscriptions = vec![
            cx.subscribe_in(&path_input, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.start_scan(window, cx);
                }
            }),
            cx.subscribe_in(&table, window, |this, table, event: &TableEvent, _, cx| {
                match event {
                    TableEvent::DoubleClickedRow(row_ix) => {
                        table.update(cx, |table, cx| {
                            table.delegate_mut().toggle_row(*row_ix);
                            cx.notify();
                        });
                    }
                    TableEvent::SelectRow(row_ix) => {
                        let Some(node) = table.read(cx).delegate().node_at(*row_ix) else {
                            return;
                        };
                        if this.selecting_from_treemap.take() == Some(node) {
                            return;
                        }
                        this.treemap.update(cx, |treemap, cx| treemap.show(node, cx));
                    }
                    _ => {}
                }
            }),
            cx.subscribe_in(&treemap, window, |this, _, event: &TreemapEvent, _, cx| {
                let (TreemapEvent::Select(node) | TreemapEvent::Zoom(node)) = event;
                this.reveal_in_table(*node, cx);
            }),
        ];

        Self {
            path_input,
            table,
            treemap,
            selecting_from_treemap: None,
            scan: None,
            status: "Ordner wählen und „Scannen“ drücken.".into(),
            _subscriptions: subscriptions,
        }
    }

    fn start_scan(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.scan.is_some() {
            return;
        }
        let root = PathBuf::from(self.path_input.read(cx).value().trim());
        if root.as_os_str().is_empty() {
            return;
        }

        let progress = Arc::new(Progress::default());
        let work = cx.background_executor().spawn({
            let root = root.clone();
            let progress = progress.clone();
            async move { platzwart_core::scan(&root, &progress) }
        });
        let finish = cx.spawn(async move |this, cx| {
            let result = work.await;
            this.update(cx, |this, cx| this.finish_scan(result, cx)).ok();
        });
        // Repaint a few times per second so the live counters move.
        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                let running = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        this.scan.is_some()
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        });

        self.scan = Some(ScanJob {
            root,
            progress,
            started: Instant::now(),
            _tasks: [finish, ticker],
        });
        cx.notify();
    }

    fn cancel_scan(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.scan {
            job.progress.cancel();
        }
        cx.notify();
    }

    fn finish_scan(&mut self, result: Result<FsTree, ScanError>, cx: &mut Context<Self>) {
        let job = self.scan.take();
        match result {
            Ok(tree) => {
                let root = tree.node(tree.root());
                let mut status = format!(
                    "{} · {} Dateien · {} Ordner · {}",
                    format::bytes(root.size),
                    format::count(root.files),
                    format::count(root.dirs),
                    format::seconds(tree.elapsed),
                );
                if tree.errors > 0 {
                    status.push_str(&format!(
                        " · {} nicht lesbar (⚠)",
                        format::count(tree.errors)
                    ));
                }
                self.status = status.into();
                let tree = Arc::new(tree);
                self.selecting_from_treemap = None;
                self.table.update(cx, |table, cx| {
                    table.delegate_mut().set_tree(tree.clone());
                    table.refresh(cx);
                    table.scroll_to_row(0, cx);
                    cx.notify();
                });
                self.treemap.update(cx, |treemap, cx| treemap.set_tree(tree, cx));
            }
            Err(err) => {
                let root = job.map(|j| j.root.display().to_string()).unwrap_or_default();
                self.status = match err {
                    ScanError::Cancelled => format!("Scan von {root} abgebrochen."),
                    err => format!("Fehler: {err}"),
                }
                .into();
            }
        }
        cx.notify();
    }

    /// Expand the table down to `node`, select its row and scroll to it.
    fn reveal_in_table(&mut self, node: NodeId, cx: &mut Context<Self>) {
        let row = self.table.update(cx, |table, cx| {
            let row = table.delegate_mut().reveal(node);
            cx.notify();
            row
        });
        if let Some(row_ix) = row {
            self.selecting_from_treemap = Some(node);
            self.table.update(cx, |table, cx| {
                table.set_selected_row(row_ix, cx);
                table.scroll_to_row(row_ix, cx);
            });
        }
    }

    fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Scannen".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            this.update_in(cx, |this, window, cx| {
                this.path_input.update(cx, |input, cx| {
                    input.set_value(path.to_string_lossy().into_owned(), window, cx);
                });
                this.start_scan(window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn live_status(&self) -> SharedString {
        match &self.scan {
            Some(job) => {
                let p = &job.progress;
                let state = if p.is_cancelled() { "Breche ab …" } else { "Scanne …" };
                format!(
                    "{state} {} Dateien · {} Ordner · {} · {}",
                    format::count(p.files()),
                    format::count(p.dirs()),
                    format::bytes(p.bytes()),
                    format::seconds(job.started.elapsed()),
                )
                .into()
            }
            None => self.status.clone(),
        }
    }
}

impl Render for Platzwart {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let scanning = self.scan.is_some();

        let action = if scanning {
            Button::new("cancel")
                .label("Abbrechen")
                .on_click(cx.listener(|this, _, _, cx| this.cancel_scan(cx)))
        } else {
            Button::new("scan")
                .primary()
                .label("Scannen")
                .on_click(cx.listener(|this, _, window, cx| this.start_scan(window, cx)))
        };

        let toolbar = h_flex()
            .p_2()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .child(div().flex_1().child(Input::new(&self.path_input)))
            .child(
                Button::new("pick")
                    .label("Ordner …")
                    .on_click(cx.listener(|this, _, window, cx| this.pick_folder(window, cx))),
            )
            .child(action);

        let status_bar = h_flex()
            .px_3()
            .py_1()
            .border_t_1()
            .border_color(theme.border)
            .text_sm()
            .text_color(theme.muted_foreground)
            .child(self.live_status());

        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(toolbar)
            .child(
                div().flex_1().min_h(px(0.)).child(
                    h_resizable("main-split")
                        .child(
                            resizable_panel()
                                .size(px(680.))
                                .size_range(px(320.)..px(1600.))
                                .child(DataTable::new(&self.table).stripe(true)),
                        )
                        .child(resizable_panel().child(self.treemap.clone())),
                ),
            )
            .child(status_bar)
    }
}
