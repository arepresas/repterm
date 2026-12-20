use super::App;
use crate::log_follow::{format_relative_ms, LogSeverity};
use crate::theme::Theme;

impl App {
    /// Reads followed panes from the live terminal grid into their bounded log
    /// buffers. This only reads the rendered grid; it never writes to the PTY.
    pub(super) fn poll_log_follow(&mut self, ctx: &egui::Context) {
        let pane_ids: Vec<u64> = self
            .tabs
            .ids()
            .into_iter()
            .filter_map(|tab_id| self.tabs.tab(tab_id))
            .flat_map(|tab| tab.panes.iter().map(|pane| pane.backend.id))
            .collect();
        let mut captured = false;
        for pane_id in pane_ids {
            let Some(pane) = self.tabs.pane_mut(pane_id) else {
                continue;
            };
            if !pane.log_follow.is_active() {
                continue;
            }
            let now_ms = pane.log_follow.elapsed_ms();
            let content = pane.backend.sync();
            let before = pane.log_follow.total_count();
            pane.log_follow.ingest_content(content, now_ms);
            if pane.log_follow.total_count() != before {
                captured = true;
            }
        }
        if captured {
            ctx.request_repaint();
        }
    }

    pub(super) fn toggle_log_follow(&mut self, ctx: &egui::Context) {
        let Some(pane_id) = self.tabs.active_pane_id() else {
            return;
        };
        if let Some(pane) = self.tabs.pane_mut(pane_id) {
            if pane.log_follow.is_active() {
                pane.log_follow.stop();
            } else {
                pane.log_follow.start();
            }
        }
        ctx.request_repaint();
    }

    pub(super) fn show_log_follow_panel(&mut self, ctx: &egui::Context) {
        let Some(pane_id) = self.tabs.active_pane_id() else {
            return;
        };
        let theme = self.theme.clone();
        let Some(pane) = self.tabs.pane_mut(pane_id) else {
            return;
        };
        if !pane.log_follow.is_active() {
            return;
        }

        let mut open = true;
        let mut filter = pane.log_follow.filter().clone();
        let mut toggle_pause = false;
        let mut clear = false;
        let mut toggle_bookmark = None;
        let mut jump_stream = None;
        let mut filter_changed = false;
        let log_follow = &pane.log_follow;

        super::viewport::fit_window(
            egui::Window::new("Log follow")
                .id(egui::Id::unique(("repterm-log-follow", pane_id)))
                .open(&mut open)
                .resizable(true),
            ctx,
            [620.0, 360.0],
            [420.0, 180.0],
        )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let pause_label = if log_follow.is_paused() {
                        "Resume"
                    } else {
                        "Pause"
                    };
                    if ui
                        .button(pause_label)
                        .on_hover_text("Freeze the filtered view; the command keeps running")
                        .clicked()
                    {
                        toggle_pause = true;
                    }
                    if ui
                        .button("Clear")
                        .on_hover_text("Clear captured lines only; terminal output is unchanged")
                        .clicked()
                    {
                        clear = true;
                    }
                    if log_follow.is_paused() {
                        ui.colored_label(
                            theme.warn(),
                            "Paused (process keeps running)",
                        );
                    }
                    ui.weak(format!(
                        "{} shown / {} captured · {} bookmarks",
                        log_follow.visible_count(),
                        log_follow.total_count(),
                        log_follow.bookmark_count()
                    ));
                });

                ui.horizontal_wrapped(|ui| {
                    ui.weak("Severity");
                    for severity in LogSeverity::ALL {
                        let mut enabled = filter.severities.contains(severity);
                        if ui
                            .checkbox(&mut enabled, severity_label(severity))
                            .changed()
                        {
                            filter.severities.set(severity, enabled);
                            filter_changed = true;
                        }
                    }
                });

                ui.horizontal_wrapped(|ui| {
                    ui.label("Include");
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut filter.include)
                                .hint_text("regex include")
                                .desired_width(150.0),
                        )
                        .changed()
                    {
                        filter_changed = true;
                    }
                    ui.label("Exclude");
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut filter.exclude)
                                .hint_text("regex exclude")
                                .desired_width(150.0),
                        )
                        .changed()
                    {
                        filter_changed = true;
                    }
                    if ui
                        .checkbox(&mut filter.case_sensitive, "Aa")
                        .on_hover_text("Match case")
                        .changed()
                    {
                        filter_changed = true;
                    }
                    if ui
                        .checkbox(&mut filter.bookmarks_only, "★ only")
                        .on_hover_text("Show bookmarked lines only")
                        .changed()
                    {
                        filter_changed = true;
                    }
                });

                if let Some(error) = log_follow.filter_error() {
                    ui.colored_label(theme.del(), error);
                }
                ui.weak(
                    "View-only filter · timestamps relative to start · click a row to jump in scrollback",
                );
                ui.separator();

                if log_follow.visible_count() == 0 {
                    ui.weak(if log_follow.total_count() == 0 {
                        "Waiting for output. Keep a streaming command such as `tail -f`, `journalctl -f` or `logs --follow` running in this pane."
                    } else {
                        "No lines match the current filters."
                    });
                } else {
                    let row_height = ui.text_style_height(&egui::TextStyle::Monospace) + 4.0;
                    let paused = log_follow.is_paused();
                    let count = log_follow.visible_count();
                    egui::ScrollArea::vertical()
                        .id_salt(("log-follow-lines", pane_id))
                        .auto_shrink([false, false])
                        .stick_to_bottom(!paused)
                        .show_rows(ui, row_height, count, |ui, range| {
                            for index in range {
                                let Some(line) = log_follow.visible_line(index) else {
                                    continue;
                                };
                                let mut row_action = None;
                                ui.horizontal(|ui| {
                                    let star = if line.bookmarked { "★" } else { "☆" };
                                    if ui
                                        .small_button(star)
                                        .on_hover_text("Bookmark this line")
                                        .clicked()
                                    {
                                        row_action = Some(RowAction::Bookmark(line.id));
                                    }
                                    ui.weak(format_relative_ms(line.offset_ms));
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{:<5}",
                                            line.severity.label()
                                        ))
                                        .monospace()
                                        .color(severity_color(line.severity, &theme)),
                                    );
                                    let text = ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(&line.text).monospace(),
                                        )
                                        .sense(egui::Sense::click())
                                        .truncate(),
                                    );
                                    if let Some(stream) = line.stream_line {
                                        if text.clicked() {
                                            row_action = Some(RowAction::Jump(stream));
                                        }
                                        text.on_hover_text("Click to jump to this line in scrollback");
                                    }
                                });
                                match row_action {
                                    Some(RowAction::Bookmark(id)) => toggle_bookmark = Some(id),
                                    Some(RowAction::Jump(stream)) => jump_stream = Some(stream),
                                    None => {}
                                }
                            }
                        });
                }
            });

        if !open {
            pane.log_follow.stop();
            return;
        }
        if toggle_pause {
            pane.log_follow.toggle_pause();
        }
        if clear {
            pane.log_follow.clear();
        }
        if let Some(id) = toggle_bookmark {
            pane.log_follow.toggle_bookmark(id);
        }
        if filter_changed && filter != *pane.log_follow.filter() {
            pane.log_follow.set_filter(filter);
        }
        let jump_line = jump_stream.map(|stream| pane.log_follow.current_grid_line(stream));
        if let Some(line) = jump_line {
            pane.backend.scroll_to_line(line);
        }
        if toggle_pause
            || clear
            || toggle_bookmark.is_some()
            || filter_changed
            || jump_stream.is_some()
        {
            ctx.request_repaint();
        }
    }
}

enum RowAction {
    Bookmark(u64),
    Jump(i64),
}

fn severity_label(severity: LogSeverity) -> &'static str {
    match severity {
        LogSeverity::Trace => "Trace",
        LogSeverity::Debug => "Debug",
        LogSeverity::Info => "Info",
        LogSeverity::Warn => "Warn",
        LogSeverity::Error => "Error",
        LogSeverity::Critical => "Crit",
        LogSeverity::Unknown => "Other",
    }
}

fn severity_color(severity: LogSeverity, theme: &Theme) -> egui::Color32 {
    match severity {
        LogSeverity::Critical | LogSeverity::Error => theme.del(),
        LogSeverity::Warn => theme.warn(),
        LogSeverity::Info => theme.add(),
        LogSeverity::Debug | LogSeverity::Trace | LogSeverity::Unknown => {
            theme.foreground().gamma_multiply(0.75)
        }
    }
}
