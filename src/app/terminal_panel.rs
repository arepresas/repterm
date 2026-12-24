use super::block_ui;
use super::history_palette::{paint_ghost, Ghost};
use super::keymap::ctrl_backspace_bindings;
use super::search;
use super::titles::pane_cwd_from_title;
use super::App;
use crate::tabs::{SplitAxis, PANE_GAP};
use egui_term::TerminalView;

impl App {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn show_terminal_panel(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        ghost: Option<&Ghost>,
        exit_agent: bool,
        permission_pending: bool,
        pending_close: bool,
        search_open: bool,
        log_follow_open: bool,
    ) {
        let mut inline_question = None;
        let mut bang_draft = None;
        let mut block_action = None;
        let theme = self.theme.clone();
        let agent_pane_active =
            super::agent_pane_is_active(self.tabs.active_pane_id(), self.agent_pane);
        let inline_lines = if agent_pane_active {
            self.inline_agent_lines()
        } else {
            Vec::new()
        };
        let agent_history = &self.agent_history;
        let agent_conversation = self.agent_conversation;
        let agent_output_committed = self.agent_output_committed;
        let selection_requires_shift = self.settings.selection_requires_shift;
        let terminal_font = self.terminal_font();
        let terminal_theme = self.theme.terminal_theme();
        let (cursor_style, cursor_blink) = self.terminal_cursor();
        let chat_open = self.tabs.chat_open();
        let settings_open = self.settings_open;
        let picker_open = self.picker.is_some();
        let ssh_picker_open = self.ssh_picker.is_some() || self.project_env.open;
        let palette_open = self.palette.open;
        let history_palette_open = self.history.palette.open;
        let workflow_preview_open = self.workflow_preview.is_some();
        let system_open = self.system.open
            || self.ports.open
            || self.containers.open
            || self.command_explain.open;
        let links_enabled = self.settings.links_enabled;
        let editor_command = self.settings.editor_command.clone();
        let home = std::env::var("HOME").ok();
        let in_git_repo = self.repo.as_ref().is_some_and(|repo| repo.git.is_some());
        let link_color = self.theme.accent();
        let ghost_color = {
            let fg = self.theme.foreground();
            egui::Color32::from_rgba_unmultiplied(fg.r(), fg.g(), fg.b(), 96)
        };
        let active_tab_id = self.tabs.active().unwrap_or(0);
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let Some(tab) = self.tabs.active_tab_mut() else {
                ui.centered_and_justified(|ui| {
                    ui.label("No tabs. Press Ctrl+T to open one.");
                });
                return;
            };
            let area = ui.available_rect_before_wrap();
            let count = tab.panes.len();
            if count == 0 {
                return;
            }
            let active = tab.active_pane.min(count - 1);
            let broadcast = tab.broadcast;
            let mut pane_rects = vec![None; count];
            for (index, rect) in tab.layout.rects(area, PANE_GAP) {
                if let Some(slot) = pane_rects.get_mut(index) {
                    *slot = Some(rect);
                }
            }
            let dividers = tab.layout.dividers(area, PANE_GAP);
            let mut clicked_pane = None;
            let mut active_pane_rect = None;
            for index in 0..count {
                let Some(rect) = pane_rects.get(index).copied().flatten() else {
                    continue;
                };
                let focused = index == active;
                if focused {
                    active_pane_rect = Some(rect);
                }
                let (before, rest) = tab.panes.split_at_mut(index);
                let (pane, after) = rest.split_at_mut(1);
                let pane = &mut pane[0];
                let pane_cwd = if pane.remote.is_some() {
                    None
                } else {
                    pane_cwd_from_title(&pane.title, home.as_deref())
                };
                let targets = if focused && broadcast {
                    before
                        .iter_mut()
                        .chain(after.iter_mut())
                        .map(|pane| &mut pane.backend)
                        .collect()
                } else {
                    Vec::new()
                };
                let has_live_blocks = pane
                    .blocks
                    .iter()
                    .any(|block| block.start_line.or(block.end_line).is_some());
                let (terminal_rect, toolbar_rect) = block_ui::split_pane_for(
                    rect,
                    pane.backend.last_content().terminal_mode,
                    has_live_blocks,
                );
                if toolbar_rect.height() > 0.0 && toolbar_rect.width() > 0.0 {
                    // Paint the reserved strip every frame with the same
                    // background and opacity as the terminal so it fades with
                    // the pane instead of flashing opaque on hover.
                    ui.painter().rect_filled(
                        toolbar_rect,
                        0.0,
                        crate::theme::with_alpha(theme.background(), self.settings.opacity),
                    );
                }
                ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                    let mut terminal = TerminalView::new(ui, &mut pane.backend)
                        .set_focus(
                            focused
                                && !chat_open
                                && !settings_open
                                && !picker_open
                                && !ssh_picker_open
                                && !palette_open
                                && !history_palette_open
                                && !workflow_preview_open
                                && !system_open
                                && !permission_pending
                                && !pending_close
                                && !search_open
                                && !log_follow_open,
                        )
                        .set_size(terminal_rect.size())
                        .set_theme(terminal_theme.clone())
                        .set_font(terminal_font.clone())
                        .set_opacity(self.settings.opacity)
                        .set_cursor_style(cursor_style, cursor_blink)
                        .set_selection_requires_shift(selection_requires_shift)
                        .set_links_enabled(links_enabled || pane.remote.is_some())
                        .add_bindings(ctrl_backspace_bindings());
                    if focused {
                        terminal = terminal
                            .set_bang_submit(&mut inline_question)
                            .set_bang_draft(&mut bang_draft)
                            .set_agent_history(agent_history)
                            .set_inline_lines(&inline_lines)
                            .set_agent_conversation(agent_pane_active && agent_conversation)
                            .set_release_overlay(agent_pane_active && agent_output_committed)
                            .set_clear_draft(exit_agent)
                            .set_broadcast_targets(targets);
                    }
                    let response = ui.add(terminal);
                    let modals_open = chat_open
                        || settings_open
                        || picker_open
                        || ssh_picker_open
                        || palette_open
                        || workflow_preview_open
                        || system_open
                        || permission_pending
                        || pending_close
                        || search_open
                        || log_follow_open;
                    if !modals_open {
                        if let Some(action) =
                            block_ui::show(ui, pane, terminal_rect, toolbar_rect, &theme)
                        {
                            block_action = Some((pane.backend.id, action));
                        }
                    }
                    if response.clicked() {
                        clicked_pane = Some(index);
                    }
                    if focused
                        && !search_open
                        && !palette_open
                        && !history_palette_open
                        && !workflow_preview_open
                        && !system_open
                        && !settings_open
                        && !picker_open
                        && !ssh_picker_open
                        && !permission_pending
                        && !pending_close
                        && !log_follow_open
                    {
                        if let Some(ghost) = ghost.as_ref() {
                            paint_ghost(
                                ui.painter(),
                                terminal_rect,
                                pane.backend.id,
                                ghost,
                                pane.backend.last_content(),
                                &terminal_font,
                                ghost_color,
                            );
                        }
                    }
                    if focused && search_open {
                        let painter = ui.painter().with_clip_rect(terminal_rect);
                        search::paint(
                            &painter,
                            terminal_rect,
                            pane.backend.last_content(),
                            &self.search,
                        );
                    }
                    let links_active = links_enabled
                        && pane.remote.is_none()
                        && (focused || response.clicked())
                        && !search_open
                        && !chat_open
                        && !settings_open
                        && !picker_open
                        && !ssh_picker_open
                        && !workflow_preview_open
                        && !system_open
                        && !log_follow_open
                        && !permission_pending
                        && !pending_close;
                    if links_active {
                        let pointer = response
                            .hover_pos()
                            .or_else(|| response.interact_pointer_pos());
                        if let Some(pointer) = pointer {
                            if let Some((link, row, start, end)) = link_under_pointer(
                                &pane.backend,
                                terminal_rect,
                                pointer,
                                in_git_repo,
                            ) {
                                let content = pane.backend.last_content();
                                let mouse_captured = content
                                    .terminal_mode
                                    .intersects(alacritty_terminal::term::TermMode::MOUSE_MODE);
                                if !mouse_captured {
                                    let cell_width = content.terminal_size.cell_width as f32;
                                    let cell_height = content.terminal_size.cell_height as f32;
                                    let underline_y = terminal_rect.min.y
                                        + (row as f32 + 1.0) * cell_height
                                        - 1.0;
                                    ui.painter().line_segment(
                                        [
                                            egui::pos2(
                                                terminal_rect.min.x + start as f32 * cell_width,
                                                underline_y,
                                            ),
                                            egui::pos2(
                                                terminal_rect.min.x + end as f32 * cell_width,
                                                underline_y,
                                            ),
                                        ],
                                        egui::Stroke::new(1.0, link_color),
                                    );
                                    if response.clicked()
                                        && is_link_modifier(ui.input(|input| input.modifiers))
                                        && !crate::links::open(
                                            &link,
                                            pane_cwd.as_deref(),
                                            &editor_command,
                                        )
                                    {
                                        log::warn!("failed to open link: {}", link.tooltip());
                                    }
                                    response.on_hover_text(link.tooltip());
                                }
                            }
                        }
                    }
                });
            }
            for divider in &dividers {
                let response = ui.interact(
                    divider.hit_rect(),
                    egui::Id::unique(("repterm-pane-divider", active_tab_id, &divider.path)),
                    egui::Sense::drag(),
                );
                let dragging = response.dragged();
                let highlighted = dragging || response.hovered();
                if highlighted {
                    ui.ctx().set_cursor_icon(match divider.axis {
                        SplitAxis::Vertical => egui::CursorIcon::ResizeHorizontal,
                        SplitAxis::Horizontal => egui::CursorIcon::ResizeVertical,
                    });
                }
                if dragging {
                    if let Some(pointer) = response.interact_pointer_pos() {
                        let ratio = divider.ratio_at(pointer, PANE_GAP);
                        tab.layout
                            .set_ratio_at(&divider.path, ratio, area, PANE_GAP);
                    }
                }
                let stroke = if highlighted {
                    egui::Stroke::new(1.0, link_color)
                } else {
                    egui::Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color)
                };
                match divider.axis {
                    SplitAxis::Vertical => {
                        let x = divider.divider.center().x;
                        ui.painter().line_segment(
                            [
                                egui::pos2(x, divider.divider.top()),
                                egui::pos2(x, divider.divider.bottom()),
                            ],
                            stroke,
                        );
                    }
                    SplitAxis::Horizontal => {
                        let y = divider.divider.center().y;
                        ui.painter().line_segment(
                            [
                                egui::pos2(divider.divider.left(), y),
                                egui::pos2(divider.divider.right(), y),
                            ],
                            stroke,
                        );
                    }
                }
            }
            if let Some(index) = clicked_pane {
                tab.active_pane = index;
            }
            self.search_anchor = active_pane_rect;
        });

        if let Some((pane_id, action)) = block_action {
            self.apply_block_action(pane_id, action, ctx);
        }
        if let Some(question) = inline_question {
            self.submit_inline_question(&question, ctx);
        }
    }
}

pub(super) fn is_link_modifier(modifiers: egui::Modifiers) -> bool {
    modifiers.command_only()
}

#[derive(Debug, PartialEq, Eq)]
struct GridPoint {
    row: usize,
    column: usize,
    grid_line: i32,
}

fn pointer_grid_point(
    rect: egui::Rect,
    pointer: egui::Pos2,
    cell_width: f32,
    cell_height: f32,
    display_offset: usize,
) -> Option<GridPoint> {
    if cell_width <= 0.0 || cell_height <= 0.0 {
        return None;
    }
    let x = pointer.x - rect.min.x;
    let y = pointer.y - rect.min.y;
    if x < 0.0 || y < 0.0 || x >= rect.width() || y >= rect.height() {
        return None;
    }
    let row = (y / cell_height).floor() as i32;
    Some(GridPoint {
        row: row as usize,
        column: (x / cell_width).floor() as usize,
        grid_line: row - display_offset as i32,
    })
}

/// Returns the link under a pointer, plus its visible row and character range.
/// The range is used to draw the hover underline.
fn link_under_pointer(
    backend: &egui_term::TerminalBackend,
    rect: egui::Rect,
    pointer: egui::Pos2,
    in_git_repo: bool,
) -> Option<(crate::links::Link, usize, usize, usize)> {
    let content = backend.last_content();
    let point = pointer_grid_point(
        rect,
        pointer,
        content.terminal_size.cell_width as f32,
        content.terminal_size.cell_height as f32,
        content.grid.display_offset(),
    )?;
    let column = point.column;
    let grid_line = point.grid_line;

    let mut cells: Vec<char> = Vec::new();
    for indexed in content.grid.display_iter() {
        if indexed.point.line.0 != grid_line
            || indexed
                .cell
                .flags
                .contains(alacritty_terminal::term::cell::Flags::WIDE_CHAR_SPACER)
        {
            continue;
        }
        let column = indexed.point.column.0;
        if cells.len() <= column {
            cells.resize(column + 1, ' ');
        }
        cells[column] = indexed.c;
    }
    if cells.is_empty() {
        return None;
    }
    let line: String = cells.into_iter().collect();
    let link = crate::links::find_links(&line, in_git_repo)
        .into_iter()
        .find(|link| link.start <= column && column < link.end)?;
    let (start, end) = (link.start, link.end);
    Some((link, point.row, start, end))
}

#[cfg(test)]
mod tests;
