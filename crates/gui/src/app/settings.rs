//! The settings: language, appearance, exclusions, what the window remembers.

use super::*;

impl Platzwart {
    pub(super) fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The press on the gear that closed the card (outside it) must not open it again.
        if self.settings_closed_at.take().is_some_and(|at| at.elapsed() < Duration::from_millis(400)) {
            return;
        }
        self.settings_open = !self.settings_open;
        // Whether a newer Platzwart is out: asked in the background, the
        // card does not wait for it.
        if self.settings_open {
            crate::update::opened(cx);
        }
        let _ = window;
        cx.notify();
    }

    pub(super) fn add_file_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.current;
        let ix = self.new_view(window, cx);
        self.views[ix].table.update(cx, |t, cx| {
            t.delegate_mut().set_mode(ListMode::Folder(current));
            // The folder's sort order: the arrow in the head too.
            t.refresh(cx);
            cx.notify();
        });
    }

    /// The gear: a small card with the panels to show, and the zoom.
    /// Details or large tiles, and with tiles their size.
    pub(super) fn render_view_switch(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = tiles::view();
        let tiled = self.shows_tiles(cx);
        // Ctrl + wheel over the tiles changes the size too: the slider follows.
        if let SliderValue::Single(share) = self.tile_slider.read(cx).value()
            && (share - view.share).abs() >= 0.5
        {
            self.tile_slider.update(cx, |s, cx| s.set_value(view.share, window, cx));
        }
        h_flex()
            .gap_0p5()
            .child(
                Button::new("view-details")
                    .ghost()
                    .icon(Icon::new(IconName::LayoutList))
                    .tooltip(tr!("Details"))
                    .selected(!tiled)
                    .on_click(cx.listener(|this, _, _, cx| this.set_tiles(false, cx))),
            )
            .child(
                Button::new("view-tiles")
                    .ghost()
                    .icon(Icon::new(IconName::Images))
                    .tooltip(tr!("Large tiles with previews – Ctrl + mouse wheel changes their size"))
                    .selected(tiled)
                    .on_click(cx.listener(|this, _, _, cx| this.set_tiles(true, cx))),
            )
            .when(tiled, |this| this.child(div().w(zoom::scaled(90., cx)).child(Slider::new(&self.tile_slider))))
            .into_any_element()
    }

    /// The language: the system's, or one chosen (from the next start on).
    pub(super) fn render_language_choice(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let chosen = i18n::chosen();
        let current = i18n::language();
        let name_of = |code: &str| i18n::LANGUAGE_NAMES.iter().find(|(c, _)| *c == code).map_or(code.to_string(), |(_, n)| n.to_string());
        let label = match chosen {
            Some(code) => name_of(code),
            None => tr!("System ({language})", language = name_of(i18n::system_language())),
        };
        // Takes effect at the next start: then offer that start.
        let wanted = chosen.unwrap_or_else(i18n::system_language);
        let pending = wanted != current;
        let weak = cx.entity().downgrade();
        let menu = Button::new("language")
            .small()
            .label(label)
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                let chosen = i18n::chosen();
                let weak_system = weak.clone();
                let menu = menu.item(
                    PopupMenuItem::new(tr!("Like the system")).checked(chosen.is_none()).on_click(move |_, _, cx| {
                        i18n::set_chosen(None);
                        weak_system.update(cx, |_, cx| cx.notify()).ok();
                    }),
                );
                i18n::LANGUAGE_NAMES.iter().fold(menu.separator(), |menu, &(code, name)| {
                    let weak = weak.clone();
                    menu.item(PopupMenuItem::new(name).checked(chosen == Some(code)).on_click(move |_, _, cx| {
                        i18n::set_chosen(Some(code));
                        weak.update(cx, |_, cx| cx.notify()).ok();
                    }))
                })
            });
        v_flex()
            .gap_1()
            .child(h_flex().child(menu))
            .when(pending, |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().text_xs().text_color(theme.muted_foreground).child(tr!("Takes effect when Platzwart starts again.")))
                        .child(Button::new("restart").xsmall().primary().label(tr!("Restart now")).on_click(|_, _, cx| crate::update::restart(cx))),
                )
            })
            .into_any_element()
    }

    pub(super) fn render_settings(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let button = Button::new("settings")
            .ghost()
            .icon(Icon::new(IconName::Settings))
            .tooltip(tr!("Settings"))
            .selected(self.settings_open)
            .on_click(cx.listener(|this, _, window, cx| this.toggle_settings(window, cx)));
        let card = self.settings_open.then(|| {
            let heading = |text: &'static str| div().text_xs().text_color(theme.muted_foreground).child(text);
            let cache_mb = content_memory::size_mb(cx);
            let cache_line = content_memory::status_line(self.last_content_search, cx);
            deferred(
                v_flex()
                    .id("settings-card")
                    .absolute()
                    .top(zoom::scaled(40., cx))
                    .right_0()
                    .w(zoom::scaled(300., cx))
                    .p_3()
                    .gap_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .text_color(theme.popover_foreground)
                    .text_sm()
                    .shadow_lg()
                    .occlude()
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" {
                            this.toggle_settings(window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    // A click anywhere else closes the card (but not a click on the
                    // gear itself, which toggles it).
                    .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        if this.settings_open {
                            this.settings_open = false;
                            this.settings_closed_at = Some(std::time::Instant::now());
                            cx.notify();
                        }
                    }))
                    .child(heading(tr!("Language")))
                    .child(self.render_language_choice(cx))
                    .when(default_explorer::SUPPORTED, |this| {
                        this.child(div().h(px(4.))).child(heading(tr!("System"))).child(
                            Checkbox::new("default-explorer")
                                .label(tr!("Open folders with Platzwart instead of Explorer"))
                                .checked(default_explorer::is_enabled())
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    if let Err(err) = default_explorer::set_enabled(*checked, tr!("Open in Platzwart")) {
                                        this.message = Some(err.into());
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    // Newer Windows 11 starts Explorer on Win+E past the entry above.
                    .when(crate::win_e::SUPPORTED, |this| {
                        this.child(
                            Checkbox::new("win-e-helper")
                                .label(tr!("Win+E opens Platzwart (small helper, starts at sign-in)"))
                                .checked(crate::win_e::is_enabled())
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.message = match crate::win_e::set_enabled(*checked) {
                                        Ok(true) if *checked => {
                                            Some(tr!("Win+E reaches Platzwart once Explorer restarts – sign out and in again.").into())
                                        }
                                        Ok(true) => {
                                            Some(tr!("Win+E opens Explorer again once Explorer restarts – sign out and in again.").into())
                                        }
                                        Ok(false) => None,
                                        Err(err) => Some(err.into()),
                                    };
                                    cx.notify();
                                })),
                        )
                    })
                    .child(div().h(px(4.)))
                    .child(heading(tr!("Content search: keep file contents in memory (compressed)")))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Slider::new(&self.cache_slider)))
                            .child(div().w(px(56.)).text_right().child(content_memory::size_label(cache_mb)))
                            .child(Button::new("cache-clear").xsmall().label(tr!("Empty")).on_click(cx.listener(|_, _, _, cx| {
                                content_memory::cache(cx).clear();
                                cx.notify();
                            }))),
                    )
                    .child(div().text_xs().text_color(theme.muted_foreground).child(cache_line))
                    .child(div().h(px(4.)))
                    .child(heading(tr!("Preview: read files up to")))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Slider::new(&self.preview_slider)))
                            .child(div().w(px(56.)).text_right().child(crate::preview_limit::label(crate::preview_limit::mb(cx)))),
                    )
                    // Which Platzwart this is (CHANGELOG.md tells what it
                    // brought), and the overview of what it can do.
                    .child(
                        h_flex()
                            .id("settings-version")
                            .mt_1()
                            .pt_2()
                            .justify_between()
                            .items_center()
                            .border_t_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("Platzwart {}", crate::version::VERSION))
                            .child(
                                Button::new("settings-overview")
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(IconName::Info))
                                    .label(tr!("What Platzwart can do"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.settings_open = false;
                                        crate::overview::open(window, cx);
                                        cx.notify();
                                    })),
                            ),
                    )
                    // Asking GitHub for a newer Platzwart when the card opens –
                    // and below, what it found.
                    .child(
                        div().debug_selector(|| "update-check".into()).child(
                            Checkbox::new("update-check")
                                .label(tr!("Look for updates when this menu opens"))
                                .checked(crate::update::enabled(cx))
                                .on_click(cx.listener(|_, checked: &bool, _, cx| {
                                    crate::update::set_enabled(*checked, cx);
                                    cx.notify();
                                })),
                        ),
                    )
                    .children(self.render_update_row(cx)),
            )
            .with_priority(1)
        });
        div().relative().child(button).children(card).into_any_element()
    }
}
