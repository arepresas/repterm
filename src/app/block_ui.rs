//! Thin command-block gutter and hover toolbar.

use super::exec_run::PendingExec;
use super::App;
use crate::blocks::{explain_prompt, now_millis, BlockStatus, CommandBlock, AUTO_COLLAPSE_LINES};
use crate::exec::{self, ExecDecision, ExecPolicy};
use crate::tabs::Pane;
use crate::test_results::RerunTarget;
use crate::theme::Theme;
use alacritty_terminal::grid::Dimensions;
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

/// Draws the gutter dots and a toolbar for the hovered block. The terminal
/// grid stays the source of truth for scrollback; collapse only hides the
/// captured tail in the block overlay so selection and search still work.
pub(super) fn show(
    ui: &mut egui::Ui,
    pane: &mut Pane,
    rect: egui::Rect,
    theme: &Theme,
) -> Option<BlockAction> {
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
    // Restored bookmarks have no grid coordinates, so give each one a distinct
    // synthetic row instead of stacking them all on the first line.
    let mut restored_slot = 0usize;
    let views: Vec<BlockView> = pane
        .blocks
        .iter()
        .filter_map(|block| {
            let slot = (block.start_line.is_none() && block.end_line.is_none()).then(|| {
                let slot = restored_slot;
                restored_slot += 1;
                slot
            });
            BlockView::new(block, top_line, bottom_line, slot)
        })
        .collect();

    // Keep the toolbar reachable while the pointer is over it, otherwise pick
    // the newest block whose row range contains the pointer.
    let ctx = ui.ctx().clone();
    let pointer = ctx.pointer_hover_pos();
    let over_toolbar = pointer
        .zip(pane.block_toolbar)
        .is_some_and(|(pointer, toolbar)| toolbar.contains(pointer));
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

    let gutter_color = ui.visuals().widgets.noninteractive.bg_stroke.color;
    ui.painter().line_segment(
        [
            egui::pos2(rect.left() + 6.0, rect.top()),
            egui::pos2(rect.left() + 6.0, rect.bottom()),
        ],
        egui::Stroke::new(1.0, gutter_color.gamma_multiply(0.35)),
    );

    for view in &views {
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
        // Restored bookmarks have no grid row to scroll to; hovering still
        // exposes their toolbar actions.
        if response.clicked() && !view.restored {
            return Some(BlockAction::Jump(view.id));
        }
        let color = status_color(view.status, theme);
        let radius = if view.status.is_running() {
            let pulse = (ui.input(|input| input.time) * 4.0).sin() * 0.8;
            3.4 + pulse as f32
        } else {
            3.0
        };
        ui.painter().circle_filled(center, radius, color);
        if view.bookmarked {
            ui.painter().text(
                egui::pos2(center.x + 5.0, center.y - 5.0),
                egui::Align2::CENTER_CENTER,
                "★",
                egui::FontId::proportional(8.0),
                theme.accent(),
            );
        }
        response.on_hover_text(view.tooltip());
        if view.status.is_running() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }

        if !view.restored && view.collapsed && view.hidden_lines > 0 {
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
    if !views.iter().any(|view| view.id == hovered) {
        pane.block_toolbar = None;
        return action;
    }

    let pos = egui::pos2(rect.left() + 16.0, rect.top() + 4.0);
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
            ui.set_max_width((rect.width() - 32.0).max(250.0));
            ui.horizontal(|ui| {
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
    pane.block_toolbar = Some(area.response.rect);
    action = clicked.or(action);
    action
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
                let busy = self.chat.rx.is_some()
                    || self.chat.running_exec.is_some()
                    || self.chat.pending_exec.is_some();
                if busy {
                    log::warn!("command block explain skipped while chat is busy");
                    return;
                }
                if let Some(prompt) = prompt {
                    self.chat.input = prompt;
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
            // Same busy guard as run_after_policy: never start a non-tool
            // exec (or overwrite pending_exec) while a chat turn is active.
            if self.chat.rx.is_some()
                || self.chat.turn.is_some()
                || self.chat.running_exec.is_some()
                || self.chat.pending_exec.is_some()
            {
                self.chat.error =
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
                    self.chat.pending_exec = Some(PendingExec {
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
    restored: bool,
    status: BlockStatus,
    bookmarked: bool,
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
    fn new(
        block: &CommandBlock,
        top_line: i32,
        bottom_line: i32,
        restored_slot: Option<usize>,
    ) -> Option<Self> {
        let (start, end, start_row, end_row, dot_row, restored) = if let Some(slot) = restored_slot
        {
            let row = slot as i32;
            if row > bottom_line - top_line {
                return None;
            }
            let line = top_line + row;
            (line, line, row, row, row, true)
        } else {
            let start = block.start_line.or(block.end_line)?;
            let end = block.end_line.unwrap_or(start).max(start);
            let start_row = start - top_line;
            let end_row = end - top_line;
            if end_row < 0 || start_row > bottom_line - top_line {
                return None;
            }
            let dot_line = start.clamp(top_line, bottom_line);
            (start, end, start_row, end_row, dot_line - top_line, false)
        };
        Some(Self {
            id: block.id,
            start_line: start,
            end_line: end,
            start_row,
            end_row,
            dot_row,
            restored,
            status: block.status(),
            bookmarked: block.bookmarked,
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

fn status_color(status: BlockStatus, theme: &Theme) -> egui::Color32 {
    match status {
        BlockStatus::Success => theme.add(),
        BlockStatus::Failure => theme.del(),
        BlockStatus::Running => theme.warn(),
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
    fn restored_bookmarks_get_distinct_rows() {
        let block = CommandBlock {
            id: 1,
            command: "cargo test".to_owned(),
            bookmarked: true,
            exit_code: Some(0),
            ended_ms: Some(2),
            ..CommandBlock::default()
        };
        let first = BlockView::new(&block, 0, 20, Some(0)).expect("bookmark should render");
        let second = BlockView::new(&CommandBlock { id: 2, ..block }, 0, 20, Some(1))
            .expect("second bookmark should render");
        assert!(first.restored);
        assert_eq!(first.dot_row, 0);
        assert_eq!(second.dot_row, 1);
        assert!(first.contains_row(0));
        assert!(!first.contains_row(1));
        assert!(second.contains_row(1));
    }
}
