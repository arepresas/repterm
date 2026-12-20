use super::search::{MAX_SEARCH_MATCHES, SEARCH_DEBOUNCE};
use super::App;
use alacritty_terminal::grid::Dimensions;

impl App {
    pub(super) fn handle_search_keys(&mut self, ctx: &egui::Context, can_open: bool) {
        let mut requested = None;
        if can_open || self.search.open {
            // Match the more specific shortcut first: consume_key ignores an
            // extra Shift when matching, so Cmd+Shift+F would also match Cmd+F.
            if ctx.input_mut(|input| {
                input.consume_key(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::F,
                )
            }) {
                requested = Some(true);
            } else if ctx
                .input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::F))
            {
                requested = Some(false);
            }
        }
        if let Some(regex) = requested {
            ctx.input_mut(|input| {
                input.events.retain(|event| {
                    !matches!(event, egui::Event::Text(text) if text.eq_ignore_ascii_case("f"))
                });
            });
            if self.search.open {
                if self.search.regex != regex {
                    self.search.regex = regex;
                    self.search.query_changed();
                }
                self.search.focus_requested = true;
            } else {
                self.search.open(regex);
            }
            ctx.request_repaint();
        }

        if self.search.open {
            if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                self.search.close();
                ctx.request_repaint();
                return;
            }
            if ctx.input_mut(|input| input.consume_key(egui::Modifiers::SHIFT, egui::Key::Enter)) {
                if self.search.dirty {
                    self.search.force();
                } else {
                    self.search.navigate(-1);
                }
                ctx.request_repaint();
            } else if ctx
                .input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
            {
                if self.search.dirty {
                    self.search.force();
                } else {
                    self.search.navigate(1);
                }
                ctx.request_repaint();
            }
            if ctx.input_mut(|input| input.consume_key(egui::Modifiers::SHIFT, egui::Key::F3)) {
                if self.search.dirty {
                    self.search.force();
                } else {
                    self.search.navigate(-1);
                }
                ctx.request_repaint();
            } else if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::F3))
            {
                if self.search.dirty {
                    self.search.force();
                } else {
                    self.search.navigate(1);
                }
                ctx.request_repaint();
            }
        } else if can_open
            && !self.search.query.is_empty()
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::F3))
        {
            self.search.open(self.search.regex);
            self.search.force();
            ctx.request_repaint();
        }
    }

    pub(super) fn update_search(&mut self, ctx: &egui::Context) {
        if !self.search.open {
            return;
        }
        let Some(pane_id) = self.tabs.active_pane_id() else {
            return;
        };
        if self.search.pane_id != Some(pane_id) {
            self.search.pane_id = Some(pane_id);
            self.search.current = 0;
            self.search.clear_results();
            self.search.mark_dirty();
        }

        // A resize/reflow rewraps the grid and moves absolute line and column
        // coordinates, so stored match points would otherwise keep pointing at
        // different text. Output events do not fire for resizes.
        let geometry = self.tabs.pane_mut(pane_id).map(|pane| {
            let content = pane.backend.last_content();
            (content.grid.columns(), content.grid.screen_lines())
        });
        if let Some((columns, screen_lines)) = geometry {
            if self.search.grid_columns != columns || self.search.grid_screen_lines != screen_lines
            {
                self.search.grid_columns = columns;
                self.search.grid_screen_lines = screen_lines;
                self.search.mark_dirty();
            }
        }

        // Deliver a completed background search, dropping results computed for
        // an older query, option set or terminal snapshot.
        let mut received = None;
        if let Some(receiver) = self.search.receiver.take() {
            match receiver.try_recv() {
                Ok(result) => received = Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.search.receiver = Some(receiver);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.search.pending = false;
                }
            }
        }
        if let Some((generation, result)) = received {
            self.search.pending = false;
            if generation == self.search.generation {
                match result {
                    Ok(result) => self.search.set_results(pane_id, result),
                    Err(error) => self.search.set_error(pane_id, error),
                }
            }
        }

        if self.search.query.is_empty() {
            self.search.clear_results();
        } else if self.search.dirty && !self.search.pending {
            let due = self
                .search
                .last_edit
                .is_none_or(|edited| edited.elapsed() >= SEARCH_DEBOUNCE);
            if due {
                let query = self.search.query.clone();
                let regex = self.search.regex;
                let case_sensitive = self.search.case_sensitive;
                let whole_word = self.search.whole_word;
                let generation = self.search.generation;
                let ctx = ctx.clone();
                let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let worker_cancel = cancel.clone();
                let (sender, receiver) = std::sync::mpsc::channel();
                let spawned = self.tabs.pane_mut(pane_id).map(|pane| {
                    pane.backend.search_async(
                        query,
                        regex,
                        case_sensitive,
                        whole_word,
                        MAX_SEARCH_MATCHES,
                        worker_cancel,
                        move |result| {
                            let _ = sender.send((generation, result));
                            ctx.request_repaint();
                        },
                    )
                });
                match spawned {
                    Some(Ok(())) => {
                        self.search.cancel = Some(cancel);
                        self.search.receiver = Some(receiver);
                        self.search.pending = true;
                        self.search.dirty = false;
                        self.search.last_edit = None;
                    }
                    Some(Err(error)) => self.search.set_error(pane_id, error.to_string()),
                    None => {}
                }
            } else if let Some(edited) = self.search.last_edit {
                ctx.request_repaint_after(SEARCH_DEBOUNCE.saturating_sub(edited.elapsed()));
            }
        }
        if let Some(point) = self.search.scroll_request.take() {
            if let Some(pane) = self.tabs.pane_mut(pane_id) {
                pane.backend.scroll_to_line(point.line.0);
            }
        }
    }

    pub(super) fn show_search_bar(&mut self, ctx: &egui::Context) {
        if !self.search.open || self.tabs.chat_open() || self.settings_open {
            return;
        }
        let mut query_changed = false;
        let mut toggle_case = false;
        let mut toggle_regex = false;
        let mut toggle_word = false;
        let mut close = false;
        let mut refocus = false;
        let area =
            egui::Area::new(egui::Id::unique("repterm-search")).order(egui::Order::Foreground);
        let max_width = self
            .search_anchor
            .map(|rect| (rect.width() - 16.0).clamp(120.0, 430.0))
            .unwrap_or_else(|| (ctx.content_rect().width() - 28.0).clamp(120.0, 430.0));
        let area = if let Some(rect) = self.search_anchor {
            let pos = egui::Pos2::new(
                (rect.right() - max_width - 8.0).max(rect.left() + 8.0),
                rect.top() + 8.0,
            );
            area.fixed_pos(pos).constrain_to(rect)
        } else {
            area.anchor(egui::Align2::RIGHT_TOP, egui::vec2(-14.0, 84.0))
        };
        area.show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_max_width((max_width - 8.0).max(1.0));
                ui.horizontal_wrapped(|ui| {
                    let input_width = (ui.available_width() - 130.0).clamp(96.0, 220.0);
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.search.query)
                            .desired_width(input_width)
                            .hint_text("Find in scrollback"),
                    );
                    if self.search.focus_requested {
                        response.request_focus();
                        self.search.focus_requested = false;
                    }
                    if response.changed() {
                        query_changed = true;
                    }
                    if ui
                        .selectable_label(self.search.case_sensitive, "Aa")
                        .on_hover_text("Match case")
                        .clicked()
                    {
                        toggle_case = true;
                    }
                    if ui
                        .selectable_label(self.search.regex, ".*")
                        .on_hover_text("Use regular expression")
                        .clicked()
                    {
                        toggle_regex = true;
                    }
                    if ui
                        .selectable_label(self.search.whole_word, "W")
                        .on_hover_text("Whole word")
                        .clicked()
                    {
                        toggle_word = true;
                    }
                    ui.label(self.search.counter());
                    if ui.button("×").on_hover_text("Close (Esc)").clicked() {
                        close = true;
                    }
                    if self.search.error.is_some() {
                        ui.colored_label(ui.visuals().error_fg_color, "invalid regex");
                    }
                });
            });
        });
        if query_changed {
            self.search.query_changed();
            refocus = true;
        }
        if toggle_case {
            self.search.case_sensitive = !self.search.case_sensitive;
            self.search.query_changed();
            refocus = true;
        }
        if toggle_regex {
            self.search.regex = !self.search.regex;
            self.search.query_changed();
            refocus = true;
        }
        if toggle_word {
            self.search.whole_word = !self.search.whole_word;
            self.search.query_changed();
            refocus = true;
        }
        if refocus {
            self.search.focus_requested = true;
            ctx.request_repaint();
            ctx.request_repaint_after(SEARCH_DEBOUNCE);
        }
        if close {
            self.search.close();
            ctx.request_repaint();
        }
    }
}
