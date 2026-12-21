//! Thin command-block gutter and hover toolbar.

use super::exec_run::PendingExec;
use super::App;
use crate::blocks::{explain_prompt, now_millis, BlockStatus, CommandBlock, AUTO_COLLAPSE_LINES};
use crate::exec::{self, ExecDecision, ExecPolicy};
use crate::tabs::Pane;
use crate::test_results::RerunTarget;
use crate::theme::Theme;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::TermMode;
use egui_term::BackendCommand;
use std::time::Instant;

pub(super) enum BlockAction {
    CopyOutput(u64),
    CopyCommand(u64),
    Rerun(u64),
    Explain(u64),
    Bookmark(u64),
    Jump(u64),
    ToggleCollapsed(u64),
    RerunTest {
        id: u64,
        failure: usize,
        target: RerunTarget,
    },
}

/// The block overlay is a shell-prompt affordance, never something that
/// should paint over a full-screen application (nano, vim, less, ...). The
/// dot/gutter markers are also suppressed there because they would float over
/// unrelated editor rows.
pub(super) fn overlay_allowed(terminal_mode: TermMode) -> bool {
    !terminal_mode.contains(TermMode::ALT_SCREEN)
}

/// Draws the hover toolbar and collapsed-block overlay for the hovered block.
/// The terminal grid stays the source of truth for scrollback; collapse only
/// hides the captured tail in the block overlay so selection and search still
/// work. No persistent gutter line or colored dots are painted: the hover
/// toolbar and invisible jump targets remain available without leaving marks
/// in the terminal.
pub(super) fn show(
    ui: &mut egui::Ui,
    pane: &mut Pane,
    rect: egui::Rect,
    theme: &Theme,
) -> Option<BlockAction> {
    if !overlay_allowed(pane.backend.last_content().terminal_mode) {
        pane.block_hover = None;
        pane.block_toolbar = None;
        return None;
    }
    if pane.blocks.is_empty() {
        pane.block_hover = None;
        pane.block_toolbar = None;
        pane.block_failures_open = None;
        return None;
    }
    if pane
        .block_failures_open
        .is_some_and(|id| pane.blocks.block(id).is_none())
    {
        pane.block_failures_open = None;
    }

    let (cell_height, display_offset, screen_lines) = {
        let content = pane.backend.last_content();
        (
            content.terminal_size.cell_height.max(1) as f32,
            content.grid.display_offset() as i32,
            content.grid.screen_lines() as i32,
        )
    };
    let top_line = -display_offset;
    let bottom_line = top_line + screen_lines - 1;

    let mut action = None;
    // Restored bookmarks have no grid coordinates. Pinning them to synthetic
    // viewport rows left their dots stuck at the top while the terminal
    // scrolled, so they get no gutter view; they stay in `pane.blocks`
    // for persistence but anchor to no row.
    let views: Vec<BlockView> = pane
        .blocks
        .iter()
        .filter_map(|block| BlockView::new(block, top_line, bottom_line))
        .collect();
    if views.is_empty() {
        pane.block_hover = None;
        pane.block_toolbar = None;
        pane.block_failures_open = None;
        return None;
    }

    // Keep the toolbar reachable while the pointer is over it, otherwise pick
    // the newest block whose row range contains the pointer.
    let ctx = ui.ctx().clone();
    let pointer = ctx.pointer_hover_pos();
    let over_toolbar = pointer
        .zip(pane.block_toolbar)
        .is_some_and(|(pointer, toolbar)| toolbar_retention_rect(toolbar).contains(pointer));
    let in_pane = pointer.is_some_and(|pointer| rect.contains(pointer));
    if !over_toolbar {
        let hovered = pointer.filter(|_| in_pane).and_then(|pointer| {
            let row = ((pointer.y - rect.top()) / cell_height).floor() as i32;
            views
                .iter()
                .rev()
                .find(|view| view.contains_row(row))
                .map(|view| view.id)
        });
        if in_pane {
            pane.block_hover = hovered;
        } else {
            pane.block_hover = None;
        }
    }
    if pane
        .block_hover
        .is_some_and(|id| pane.blocks.block(id).is_none())
    {
        pane.block_hover = None;
    }

    for view in &views {
        // Invisible click/hover target where the gutter dot used to be: jump
        // and hover help stay reachable without painting colored circles into
        // the terminal text.
        let center = egui::pos2(
            rect.left() + 6.0,
            rect.top() + (view.dot_row as f32 + 0.5) * cell_height,
        );
        let dot = egui::Rect::from_center_size(center, egui::vec2(14.0, 14.0));
        let response = ui.interact(
            dot,
            egui::Id::unique(("repterm-block-dot", pane.backend.id, view.id)),
            egui::Sense::click(),
        );
        if response.hovered() {
            pane.block_hover = Some(view.id);
        }
        if response.clicked() {
            return Some(BlockAction::Jump(view.id));
        }
        response.on_hover_text(view.tooltip());
        if view.status.is_running() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }

        if view.collapsed && view.hidden_lines > 0 {
            let hidden_start = view.start_line + AUTO_COLLAPSE_LINES as i32;
            if hidden_start <= bottom_line {
                let from = hidden_start.max(top_line);
                // Stop at the last captured output row instead of the block's
                // cursor row: the latter can already be the next prompt, which
                // would be covered by the collapsed overlay.
                let span = if view.displayed_lines > 0 {
                    view.displayed_lines
                } else {
                    view.output_lines
                };
                // Span already excludes the next prompt row.
                let last_output_line = view.start_line + span as i32 - 1;
                let to = last_output_line.min(view.end_line).min(bottom_line);
                if to >= from {
                    let overlay = egui::Rect::from_min_max(
                        egui::pos2(
                            rect.left() + 14.0,
                            rect.top() + (from - top_line) as f32 * cell_height,
                        ),
                        egui::pos2(
                            rect.right(),
                            rect.top() + (to - top_line + 1) as f32 * cell_height,
                        ),
                    );
                    ui.painter().rect_filled(
                        overlay,
                        0.0,
                        ui.visuals().extreme_bg_color.gamma_multiply(0.94),
                    );
                    ui.painter().text(
                        overlay.center(),
                        egui::Align2::CENTER_CENTER,
                        format!("{} lines hidden — click to expand", view.hidden_lines),
                        egui::FontId::monospace(12.0),
                        theme.accent(),
                    );
                    let response = ui.interact(
                        overlay,
                        egui::Id::unique(("repterm-block-expand", pane.backend.id, view.id)),
                        egui::Sense::click(),
                    );
                    if response.clicked() {
                        return Some(BlockAction::ToggleCollapsed(view.id));
                    }
                }
            }
        }
    }

    let Some(hovered) = pane.block_hover else {
        pane.block_toolbar = None;
        return action;
    };
    let Some(block) = pane.blocks.block(hovered).cloned() else {
        pane.block_toolbar = None;
        return action;
    };
    let Some(view) = views.iter().find(|view| view.id == hovered) else {
        pane.block_toolbar = None;
        return action;
    };
    let row_top = rect.top() + view.dot_row as f32 * cell_height;
    // The toolbar is sized by its content, so use the previous frame's size
    // when available to place it; a one-frame repaint corrects any size change.
    let size_estimate = pane
        .block_toolbar
        .map(|toolbar| toolbar.size())
        .filter(|size| size.x > 0.0 && size.y > 0.0)
        .unwrap_or_else(|| {
            egui::vec2(
                (rect.width() - 2.0 * TOOLBAR_MARGIN).min(TOOLBAR_MAX_WIDTH),
                cell_height + 12.0,
            )
        });
    let pos = toolbar_pos(rect, row_top, cell_height, size_estimate);
    let failures_expanded = pane.block_failures_open == Some(hovered)
        && block
            .test_results
            .as_ref()
            .is_some_and(|summary| !summary.failures.is_empty());
    let mut toggle_failures = false;
    let mut clicked = None;
    let area = egui::Area::new(egui::Id::unique((
        "repterm-block-toolbar",
        pane.backend.id,
        hovered,
    )))
    .order(egui::Order::Foreground)
    .fixed_pos(pos)
    .constrain_to(rect)
    .show(&ctx, |ui| {
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            // Keep the popup off the pane edges and away from stretching
            // edge-to-edge: wrap the actions instead of clipping them. Leave
            // room for the popup frame's own inner margin. Truncate text so
            // wrapped widgets can still shrink inside narrow panes.
            let max_width = (rect.width() - 2.0 * TOOLBAR_MARGIN - 16.0).max(1.0);
            ui.set_max_width(max_width.min(TOOLBAR_MAX_WIDTH));
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "{} {}",
                    status_marker(block.status()),
                    clip(&block.command, 34)
                ));
                ui.weak(block_summary(&block));
                if let Some(summary) = &block.test_results {
                    ui.separator();
                    ui.label(
                        egui::RichText::new(format!(
                            "{} · {}",
                            summary.runner.label(),
                            summary.label()
                        ))
                        .small(),
                    );
                    if !summary.failures.is_empty() {
                        let label = if failures_expanded {
                            format!("Hide failures ({})", summary.failures.len())
                        } else {
                            format!("Failures ({})", summary.failures.len())
                        };
                        if ui.small_button(label).clicked() {
                            toggle_failures = true;
                        }
                    }
                }
                if ui.small_button("Copy output").clicked() {
                    clicked = Some(BlockAction::CopyOutput(hovered));
                }
                if ui.small_button("Copy command").clicked() {
                    clicked = Some(BlockAction::CopyCommand(hovered));
                }
                if ui.small_button("Re-run").clicked() {
                    clicked = Some(BlockAction::Rerun(hovered));
                }
                if block.failed() && ui.small_button("Explain error").clicked() {
                    clicked = Some(BlockAction::Explain(hovered));
                }
                if ui
                    .small_button(if block.bookmarked { "★" } else { "☆" })
                    .on_hover_text("Bookmark")
                    .clicked()
                {
                    clicked = Some(BlockAction::Bookmark(hovered));
                }
                if block.start_line.is_some()
                    && block.collapse_span() > AUTO_COLLAPSE_LINES
                    && ui
                        .small_button(if block.collapsed {
                            "Expand"
                        } else {
                            "Collapse"
                        })
                        .clicked()
                {
                    clicked = Some(BlockAction::ToggleCollapsed(hovered));
                }
            });
            if let Some(summary) = &block.test_results {
                if failures_expanded && !summary.failures.is_empty() {
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .max_height(180.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for (index, failure) in summary.failures.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    let label = ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(clip(&failure.name, 56))
                                                .monospace(),
                                        )
                                        .wrap_mode(egui::TextWrapMode::Truncate),
                                    );
                                    label.on_hover_text(&failure.name);
                                    if let Some(file) = &failure.file {
                                        ui.weak(clip(file, 36)).on_hover_text(file);
                                    }
                                    if let Some(command) = summary.rerun_test_command(failure) {
                                        if ui
                                            .small_button("Rerun test")
                                            .on_hover_text(format!("Run: {command}"))
                                            .clicked()
                                        {
                                            clicked = Some(BlockAction::RerunTest {
                                                id: hovered,
                                                failure: index,
                                                target: RerunTarget::Test,
                                            });
                                        }
                                    }
                                    if let Some(command) = summary.rerun_file_command(failure) {
                                        if ui
                                            .small_button("Rerun file")
                                            .on_hover_text(format!("Run: {command}"))
                                            .clicked()
                                        {
                                            clicked = Some(BlockAction::RerunTest {
                                                id: hovered,
                                                failure: index,
                                                target: RerunTarget::File,
                                            });
                                        }
                                    }
                                });
                            }
                        });
                }
            }
        });
    });
    if toggle_failures {
        pane.block_failures_open = if failures_expanded {
            None
        } else {
            Some(hovered)
        };
    }
    let toolbar_rect = area.response.rect;
    let settled = toolbar_pos(rect, row_top, cell_height, toolbar_rect.size());
    // `Area` positions snap to physical pixels; leave one-pixel slack so
    // fractional pane coordinates do not repaint forever.
    if toolbar_rect.min.distance(settled) > 1.0 / ctx.pixels_per_point() {
        ctx.request_repaint();
    }
    pane.block_toolbar = Some(toolbar_rect);
    action = clicked.or(action);
    action
}

/// Horizontal/vertical gap between the toolbar and the pane edge or block row.
const TOOLBAR_MARGIN: f32 = 8.0;
const TOOLBAR_GAP: f32 = 4.0;
/// Cap the single-row toolbar width so it does not stretch edge-to-edge in
/// wide panes; narrower panes wrap the actions instead.
const TOOLBAR_MAX_WIDTH: f32 = 560.0;

/// The toolbar stays hovered across the gap separating it from the block row,
/// so moving toward it does not pass through a non-block row and clear hover.
fn toolbar_retention_rect(toolbar: egui::Rect) -> egui::Rect {
    toolbar.expand(TOOLBAR_GAP)
}

/// Places the hover toolbar next to the hovered block's first visible row.
/// Prefers just below the row, flips above it when there is no room below,
/// and clamps inside `pane` so it never covers the bars above the pane. When
/// the toolbar is too large for the margins, collapse them before egui's
/// `Area::constrain_to` has to shift the area, keeping the settled position
/// stable across frames.
fn toolbar_pos(pane: egui::Rect, row_top: f32, row_height: f32, size: egui::Vec2) -> egui::Pos2 {
    let margin = TOOLBAR_MARGIN
        .min(pane.width() / 2.0)
        .min(pane.height() / 2.0)
        .max(0.0);
    let min_x = pane.left() + margin;
    let max_x = (pane.right() - margin - size.x).max(pane.left());
    let min_y = pane.top() + margin;
    let max_y = (pane.bottom() - margin - size.y).max(min_y);

    let below = row_top + row_height + TOOLBAR_GAP;
    let above = row_top - TOOLBAR_GAP - size.y;
    let y = if below <= max_y {
        below.max(min_y)
    } else if above >= min_y {
        above
    } else {
        below.clamp(min_y, max_y)
    };
    // Prefer the left/top margin, but drop it toward the pane edge when the
    // toolbar does not fit instead of letting `constrain_to` move it later.
    let y = y
        .clamp(min_y, max_y)
        .min((pane.bottom() - margin - size.y).max(pane.top()));
    egui::pos2(min_x.min(max_x), y)
}

/// Invoked after the pane loop so the action can borrow all of `App`.
impl App {
    pub(super) fn apply_block_action(
        &mut self,
        pane_id: u64,
        action: BlockAction,
        ctx: &egui::Context,
    ) {
        let (id, kind) = match action {
            BlockAction::CopyOutput(id) => (id, BlockKind::CopyOutput),
            BlockAction::CopyCommand(id) => (id, BlockKind::CopyCommand),
            BlockAction::Rerun(id) => (id, BlockKind::Rerun),
            BlockAction::Explain(id) => (id, BlockKind::Explain),
            BlockAction::Bookmark(id) => (id, BlockKind::Bookmark),
            BlockAction::Jump(id) => (id, BlockKind::Jump),
            BlockAction::ToggleCollapsed(id) => (id, BlockKind::ToggleCollapsed),
            BlockAction::RerunTest {
                id,
                failure,
                target,
            } => (id, BlockKind::RerunTest { failure, target }),
        };
        let Some(block) = self
            .tabs
            .pane_mut(pane_id)
            .and_then(|pane| pane.blocks.block(id).cloned())
        else {
            return;
        };
        match kind {
            BlockKind::CopyOutput => {
                ctx.copy_text(block.output.clone());
                self.copy_toast = Some(Instant::now());
            }
            BlockKind::CopyCommand => {
                ctx.copy_text(block.command.clone());
                self.copy_toast = Some(Instant::now());
            }
            BlockKind::Rerun => {
                if block.command.trim().is_empty() || !self.tabs.pane_at_prompt(pane_id) {
                    log::warn!("command block cannot re-run while the shell is busy");
                    return;
                }
                if let Some(pane) = self.tabs.pane_mut(pane_id) {
                    pane.backend.process_command(BackendCommand::Write(
                        format!("{}\n", block.command).into_bytes(),
                    ));
                }
            }
            BlockKind::Explain => {
                let prompt = self.tabs.pane_mut(pane_id).and_then(|pane| {
                    pane.blocks
                        .block(id)
                        .filter(|block| block.failed())
                        .map(explain_prompt)
                });
                let Some(tab_id) = self.tabs.active() else {
                    return;
                };
                let busy = self.chat_for_tab(tab_id).rx.is_some()
                    || self.chat_for_tab(tab_id).running_exec.is_some()
                    || self.chat_for_tab(tab_id).pending_exec.is_some();
                if busy {
                    log::warn!("command block explain skipped while chat is busy");
                    return;
                }
                if let Some(prompt) = prompt {
                    self.chat_for_tab_mut(tab_id).input = prompt;
                    self.open_chat(ctx);
                    self.send_chat(ctx, true);
                }
            }
            BlockKind::Bookmark => {
                if let Some(pane) = self.tabs.pane_mut(pane_id) {
                    pane.blocks.toggle_bookmark(id);
                }
            }
            BlockKind::Jump => {
                if let Some(pane) = self.tabs.pane_mut(pane_id) {
                    let jump_to_end = pane.block_jump_end == Some(id);
                    let line = if jump_to_end {
                        pane.blocks
                            .block(id)
                            .and_then(|block| block.end_line.or(block.start_line))
                    } else {
                        pane.blocks
                            .block(id)
                            .and_then(|block| block.start_line.or(block.end_line))
                    };
                    pane.block_jump_end = if jump_to_end { None } else { Some(id) };
                    if let Some(line) = line {
                        pane.backend.scroll_to_line(line);
                    }
                }
            }
            BlockKind::ToggleCollapsed => {
                if let Some(pane) = self.tabs.pane_mut(pane_id) {
                    if let Some(block) = pane.blocks.block_mut(id) {
                        block.toggle_collapsed();
                    }
                }
            }
            BlockKind::RerunTest { failure, target } => {
                let Some(summary) = block.test_results.as_ref() else {
                    return;
                };
                let Some(failure) = summary.failures.get(failure) else {
                    return;
                };
                let Some(command) = summary.rerun_command(failure, target) else {
                    log::warn!("test rerun command could not be generated");
                    return;
                };
                self.run_test_rerun(pane_id, &command, ctx);
            }
        }
        ctx.request_repaint();
    }

    /// Runs a generated test-rerun command. When agent execute mode is on,
    /// the same command policy and approval card apply as for any other
    /// generated command; otherwise this follows the normal manual command
    /// block rerun path at an idle prompt.
    fn run_test_rerun(&mut self, pane_id: u64, command: &str, ctx: &egui::Context) {
        if command.trim().is_empty() {
            return;
        }
        if self.settings.agent_exec {
            let Some(tab_id) = self.tabs.active() else {
                return;
            };
            // Same busy guard as run_after_policy: never start a non-tool
            // exec (or overwrite pending_exec) while a chat turn is active.
            if self.chat_for_tab(tab_id).rx.is_some()
                || self.chat_for_tab(tab_id).turn.is_some()
                || self.chat_for_tab(tab_id).running_exec.is_some()
                || self.chat_for_tab(tab_id).pending_exec.is_some()
            {
                self.chat_for_tab_mut(tab_id).error =
                    Some("Wait for the current chat turn to finish".to_owned());
                ctx.request_repaint();
                return;
            }
            let policy = ExecPolicy::from_config(&self.settings.exec_allowlist);
            let cwd = self
                .active_cwd()
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
            let cwd = std::fs::canonicalize(&cwd).unwrap_or(cwd);
            match policy.evaluate(command) {
                ExecDecision::Allow => {
                    let pending = PendingExec {
                        command: command.to_owned(),
                        cwd,
                        pane_id,
                    };
                    if let Err(err) = self.start_code_block_exec(pending, ExecDecision::Allow, ctx)
                    {
                        log::warn!("test rerun failed: {err}");
                    }
                }
                ExecDecision::Prompt => {
                    self.chat_for_tab_mut(tab_id).pending_exec = Some(PendingExec {
                        command: command.to_owned(),
                        cwd,
                        pane_id,
                    });
                }
                ExecDecision::Deny => {
                    exec::audit(command, &cwd, ExecDecision::Deny, policy.risk(command));
                    log::warn!(
                        "test rerun denied by command policy: {}",
                        exec::deny_reason(command).unwrap_or("denied")
                    );
                }
                ExecDecision::Cancel | ExecDecision::Approve | ExecDecision::SessionAllow => {}
            }
            ctx.request_repaint();
            return;
        }
        if !self.tabs.pane_at_prompt(pane_id) {
            log::warn!("test rerun cannot run while the shell is busy");
            return;
        }
        if let Some(pane) = self.tabs.pane_mut(pane_id) {
            pane.backend
                .process_command(BackendCommand::Write(format!("{command}\n").into_bytes()));
        }
        ctx.request_repaint();
    }
}

#[derive(Clone, Copy)]
enum BlockKind {
    CopyOutput,
    CopyCommand,
    Rerun,
    Explain,
    Bookmark,
    Jump,
    ToggleCollapsed,
    RerunTest { failure: usize, target: RerunTarget },
}

struct BlockView {
    id: u64,
    start_line: i32,
    end_line: i32,
    start_row: i32,
    end_row: i32,
    dot_row: i32,
    status: BlockStatus,
    collapsed: bool,
    hidden_lines: usize,
    command: String,
    exit_code: Option<i32>,
    duration_ms: Option<u64>,
    output_lines: usize,
    displayed_lines: usize,
    test_summary: Option<String>,
}

impl BlockView {
    fn new(block: &CommandBlock, top_line: i32, bottom_line: i32) -> Option<Self> {
        // Restored bookmarks have neither grid line, so there is no row for
        // a dot to scroll with; they render no gutter view at all.
        let start = block.start_line.or(block.end_line)?;
        let end = block.end_line.unwrap_or(start).max(start);
        let start_row = start - top_line;
        let end_row = end - top_line;
        if end_row < 0 || start_row > bottom_line - top_line {
            return None;
        }
        let dot_line = start.clamp(top_line, bottom_line);
        Some(Self {
            id: block.id,
            start_line: start,
            end_line: end,
            start_row,
            end_row,
            dot_row: dot_line - top_line,
            status: block.status(),
            collapsed: block.collapsed,
            hidden_lines: block.hidden_lines(),
            command: block.command.clone(),
            exit_code: block.exit_code,
            duration_ms: block
                .duration()
                .map(|duration| duration.as_millis() as u64)
                .or_else(|| {
                    (block.status().is_running())
                        .then(|| now_millis().saturating_sub(block.started_ms))
                }),
            output_lines: block.output_lines,
            displayed_lines: block.displayed_lines,
            test_summary: block
                .test_results
                .as_ref()
                .map(|summary| format!("{} · {}", summary.runner.label(), summary.label())),
        })
    }

    fn tooltip(&self) -> String {
        let summary = self
            .test_summary
            .as_deref()
            .map(|summary| format!(" · {summary}"))
            .unwrap_or_default();
        format!(
            "{} · {} · exit {} · {} · {} lines{}",
            clip(&self.command, 60),
            self.status.label(),
            self.exit_code
                .map(|code| code.to_string())
                .unwrap_or_else(|| {
                    if self.status.is_running() {
                        "running".to_owned()
                    } else {
                        "signal".to_owned()
                    }
                }),
            format_duration(self.duration_ms),
            self.displayed_lines.max(self.output_lines),
            summary
        )
    }

    fn contains_row(&self, row: i32) -> bool {
        (self.start_row..=self.end_row).contains(&row)
    }
}

fn status_marker(status: BlockStatus) -> &'static str {
    match status {
        BlockStatus::Success => "✓",
        BlockStatus::Failure => "✗",
        BlockStatus::Running => "◌",
    }
}

fn block_summary(block: &CommandBlock) -> String {
    let code = block
        .exit_code
        .map(|code| code.to_string())
        .unwrap_or_else(|| {
            if block.status().is_running() {
                "running".to_owned()
            } else {
                "signal".to_owned()
            }
        });
    format!(
        "exit {code} · {}",
        format_duration(
            block
                .duration()
                .map(|duration| duration.as_millis() as u64)
                .or_else(|| {
                    block
                        .status()
                        .is_running()
                        .then(|| now_millis().saturating_sub(block.started_ms))
                })
        )
    )
}

fn format_duration(ms: Option<u64>) -> String {
    let Some(ms) = ms else {
        return "—".to_owned();
    };
    let seconds = ms / 1000;
    if seconds >= 60 {
        format!("{}m {}s", seconds / 60, seconds % 60)
    } else if seconds > 0 {
        format!("{}.{}s", seconds, (ms % 1000) / 100)
    } else {
        format!("{ms}ms")
    }
}

fn clip(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let tail: String = text.chars().skip(count - keep).collect();
    format!("…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_overlay_is_suppressed_on_the_alternate_screen() {
        assert!(overlay_allowed(TermMode::empty()));
        assert!(!overlay_allowed(TermMode::ALT_SCREEN));
        assert!(!overlay_allowed(
            TermMode::ALT_SCREEN | TermMode::MOUSE_MODE
        ));
    }

    #[test]
    fn restored_bookmarks_have_no_gutter_view() {
        let block = CommandBlock {
            id: 1,
            command: "cargo test".to_owned(),
            bookmarked: true,
            exit_code: Some(0),
            ended_ms: Some(2),
            ..CommandBlock::default()
        };
        // No grid lines: no synthetic row, so no dot stuck at the top.
        assert!(BlockView::new(&block, 0, 20).is_none());

        let live = CommandBlock {
            id: 2,
            start_line: Some(3),
            end_line: Some(5),
            ..block
        };
        let view = BlockView::new(&live, 0, 20).expect("live block should render");
        assert_eq!(view.dot_row, 3);
        assert!(view.contains_row(3));
        assert!(view.contains_row(5));
        assert!(!view.contains_row(6));
    }

    #[test]
    fn toolbar_anchors_below_top_and_middle_blocks() {
        let pane = egui::Rect::from_min_size(egui::pos2(0.0, 40.0), egui::vec2(800.0, 600.0));
        let size = egui::vec2(400.0, 30.0);
        let top_row = pane.top() + 10.0;
        let top = toolbar_pos(pane, top_row, 18.0, size);
        assert_eq!(
            top,
            egui::pos2(pane.left() + TOOLBAR_MARGIN, top_row + 18.0 + TOOLBAR_GAP)
        );

        let middle_row = pane.top() + 300.0;
        let middle = toolbar_pos(pane, middle_row, 18.0, size);
        assert_eq!(
            middle,
            egui::pos2(
                pane.left() + TOOLBAR_MARGIN,
                middle_row + 18.0 + TOOLBAR_GAP
            )
        );
    }

    #[test]
    fn toolbar_flips_above_bottom_block() {
        let pane = egui::Rect::from_min_size(egui::pos2(0.0, 40.0), egui::vec2(800.0, 600.0));
        let size = egui::vec2(400.0, 30.0);
        let row_top = pane.bottom() - 18.0;
        let pos = toolbar_pos(pane, row_top, 18.0, size);
        assert_eq!(pos.y, row_top - TOOLBAR_GAP - size.y);
        assert!(pos.y >= pane.top() + TOOLBAR_MARGIN);
        assert!(pos.y + size.y <= pane.bottom() - TOOLBAR_MARGIN);
    }

    #[test]
    fn toolbar_retains_hover_across_gap() {
        let pane = egui::Rect::from_min_size(egui::pos2(0.0, 40.0), egui::vec2(800.0, 600.0));
        let size = egui::vec2(400.0, 30.0);
        let row_height = 18.0;

        // Both placements: below a top block and flipped above a bottom block.
        for row_top in [pane.top() + 10.0, pane.bottom() - row_height] {
            let toolbar =
                egui::Rect::from_min_size(toolbar_pos(pane, row_top, row_height, size), size);
            let row = egui::Rect::from_min_size(
                egui::pos2(pane.left(), row_top),
                egui::vec2(pane.width(), row_height),
            );
            let retention = toolbar_retention_rect(toolbar);
            let (from, to) = if toolbar.top() >= row.bottom() {
                (row.bottom() - 0.5, toolbar.top() + 0.5)
            } else {
                (row.top() + 0.5, toolbar.bottom() - 0.5)
            };
            let x = toolbar.center().x;
            let step = (to - from).signum() * 0.25;
            let mut y = from;
            while (y - to).abs() > 0.01 {
                let pointer = egui::pos2(x, y);
                assert!(
                    row.contains(pointer) || retention.contains(pointer),
                    "hover lost at y={y}"
                );
                y += step;
            }
            let pointer = egui::pos2(x, to);
            assert!(row.contains(pointer) || retention.contains(pointer));
        }
    }

    #[test]
    fn toolbar_stays_inside_right_edge_and_narrow_panes() {
        let size = egui::vec2(280.0, 30.0);
        let right_pane =
            egui::Rect::from_min_size(egui::pos2(600.0, 40.0), egui::vec2(300.0, 600.0));
        let pos = toolbar_pos(right_pane, right_pane.top() + 100.0, 18.0, size);
        assert!(pos.x >= right_pane.left() + TOOLBAR_MARGIN);
        assert!(pos.x + size.x <= right_pane.right() - TOOLBAR_MARGIN);

        let narrow = egui::Rect::from_min_size(egui::pos2(0.0, 40.0), egui::vec2(240.0, 400.0));
        let narrow_size = egui::vec2(220.0, 30.0);
        let pos = toolbar_pos(narrow, narrow.top() + 100.0, 18.0, narrow_size);
        assert!(pos.x >= narrow.left() + TOOLBAR_MARGIN);
        assert!(pos.x + narrow_size.x <= narrow.right() - TOOLBAR_MARGIN);
    }

    #[test]
    fn toolbar_collapses_margins_when_too_large_for_pane() {
        // MIN_PANE_WIDTH is 80px; a toolbar wider than the 64px available
        // inside the margins must settle inside the pane without shifting.
        let pane = egui::Rect::from_min_size(egui::pos2(0.0, 40.0), egui::vec2(80.0, 400.0));
        let row_top = pane.top() + 100.0;

        let wide = egui::vec2(72.0, 30.0);
        let pos = toolbar_pos(pane, row_top, 18.0, wide);
        assert_eq!(pos.x, pane.left());
        assert!(pos.x + wide.x <= pane.right());
        assert_eq!(pos, toolbar_pos(pane, row_top, 18.0, wide));

        let tall = egui::vec2(60.0, 395.0);
        let pos = toolbar_pos(pane, row_top, 18.0, tall);
        assert_eq!(pos.y, pane.top());
        assert!(pos.y + tall.y <= pane.bottom());
        assert_eq!(pos, toolbar_pos(pane, row_top, 18.0, tall));

        let oversized = egui::vec2(120.0, 500.0);
        let pos = toolbar_pos(pane, row_top, 18.0, oversized);
        assert_eq!(pos, pane.left_top());
        assert_eq!(pos, toolbar_pos(pane, row_top, 18.0, oversized));
    }
}
