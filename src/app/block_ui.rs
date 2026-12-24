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

/// Height reserved below a terminal grid for command-block actions. Panes
/// that can show block overlays reserve the strip so hovering a block never
/// resizes the PTY or paints over terminal output rows.
pub(super) const BLOCK_TOOLBAR_HEIGHT: f32 = 32.0;

/// Minimum terminal grid height that makes reserving the toolbar strip
/// worthwhile; smaller panes keep the full area for the terminal grid.
const MIN_GRID_HEIGHT: f32 = 24.0;

/// Splits a pane rectangle into the PTY grid (top) and a reserved block
/// toolbar/status strip (bottom). The two rectangles never overlap. Panes too
/// short to keep a usable terminal grid reserve nothing instead of clipping
/// the terminal down to a few pixels.
pub(super) fn split_pane(rect: egui::Rect) -> (egui::Rect, egui::Rect) {
    if rect.height() < BLOCK_TOOLBAR_HEIGHT + MIN_GRID_HEIGHT {
        return (rect, egui::Rect::NOTHING);
    }
    let grid_bottom = rect.bottom() - BLOCK_TOOLBAR_HEIGHT;
    let grid = egui::Rect::from_min_max(rect.min, egui::pos2(rect.max.x, grid_bottom));
    let toolbar = egui::Rect::from_min_max(egui::pos2(rect.min.x, grid_bottom), rect.max);
    (grid, toolbar)
}

/// Reserves the toolbar strip only when the pane can display block overlays
/// and actually has blocks. Full-screen applications and empty panes keep the
/// full terminal area.
pub(super) fn split_pane_for(
    rect: egui::Rect,
    terminal_mode: TermMode,
    has_blocks: bool,
) -> (egui::Rect, egui::Rect) {
    if overlay_allowed(terminal_mode) && has_blocks {
        split_pane(rect)
    } else {
        (rect, egui::Rect::NOTHING)
    }
}

/// Draws the hover toolbar and collapsed-block overlay for the hovered block.
/// The terminal grid stays the source of truth for scrollback; collapse only
/// hides the captured tail in the block overlay so selection and search still
/// work. No persistent gutter line or colored dots are painted: the hover
/// toolbar lives in the reserved strip below the grid and invisible jump
/// targets remain available without leaving marks in the terminal.
pub(super) fn show(
    ui: &mut egui::Ui,
    pane: &mut Pane,
    rect: egui::Rect,
    toolbar_rect: egui::Rect,
    theme: &Theme,
) -> Option<BlockAction> {
    if !overlay_allowed(pane.backend.last_content().terminal_mode) {
        pane.block_hover = None;
        pane.block_toolbar = None;
        pane.block_toolbar_popup = None;
        return None;
    }
    if pane.blocks.is_empty() {
        pane.block_hover = None;
        pane.block_toolbar = None;
        pane.block_toolbar_popup = None;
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
        pane.block_toolbar_popup = None;
        pane.block_failures_open = None;
        return None;
    }

    // Keep the toolbar reachable while the pointer is over it, otherwise pick
    // the newest block whose row range contains the pointer. While the pointer
    // is moving across rows on its way to the reserved toolbar strip, keep the
    // current block so crossing another block does not swap the actions out.
    let ctx = ui.ctx().clone();
    let pointer = ctx.pointer_hover_pos();
    let pointer_moving = ctx.input(|input| input.pointer.delta().length_sq() > 0.25);
    if pointer_moving {
        // A stopped pointer produces a zero-delta frame; make sure that frame
        // is painted so the retained hover catches up to the pointer.
        ctx.request_repaint();
    }
    let over_toolbar = pointer_over_toolbar(pointer, pane.block_toolbar, pane.block_toolbar_popup);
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
        update_block_hover(&mut pane.block_hover, hovered, pointer_moving, in_pane);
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
        pane.block_toolbar_popup = None;
        return None;
    };
    let Some(block) = pane.blocks.block(hovered).cloned() else {
        pane.block_toolbar = None;
        pane.block_toolbar_popup = None;
        return None;
    };
    if !views.iter().any(|view| view.id == hovered) {
        pane.block_toolbar = None;
        pane.block_toolbar_popup = None;
        return None;
    }
    let pane_id = pane.backend.id;
    let failures_expanded = pane.block_failures_open == Some(hovered)
        && block
            .test_results
            .as_ref()
            .is_some_and(|summary| !summary.failures.is_empty());
    let mut toggle_failures = false;
    let mut clicked = None;
    let mut popup_bounds = None;
    if toolbar_rect.height() > 0.0 && toolbar_rect.width() > 0.0 {
        ui.scope_builder(egui::UiBuilder::new().max_rect(toolbar_rect), |ui| {
            ui.set_clip_rect(toolbar_rect);
            ui.painter().line_segment(
                [toolbar_rect.left_top(), toolbar_rect.right_top()],
                egui::Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color),
            );
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(8, 2))
                .show(ui, |ui| {
                    ui.set_max_width((toolbar_rect.width() - 16.0).max(1.0));
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                    egui::ScrollArea::horizontal()
                        .id_salt(("repterm-block-toolbar", pane_id, hovered))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.horizontal_centered(|ui| {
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
                        });
                });
        });
        if failures_expanded {
            if let Some(summary) = &block.test_results {
                let max_width = (rect.width() - 16.0).clamp(1.0, FAILURE_POPUP_MAX_WIDTH);
                let anchor =
                    egui::pos2(toolbar_rect.left() + 8.0, toolbar_rect.top() - TOOLBAR_GAP);
                let popup = egui::Area::new(egui::Id::unique((
                    "repterm-block-failures",
                    pane_id,
                    hovered,
                )))
                .order(egui::Order::Foreground)
                .pivot(egui::Align2::LEFT_BOTTOM)
                .fixed_pos(anchor)
                .constrain_to(rect)
                .show(&ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_max_width(max_width);
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                        egui::ScrollArea::vertical()
                            .id_salt(("repterm-block-failures-list", pane_id, hovered))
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
                    });
                });
                popup_bounds = Some(popup.response.rect);
            }
        }
    }
    if toggle_failures {
        pane.block_failures_open = if failures_expanded {
            None
        } else {
            Some(hovered)
        };
    }
    pane.block_toolbar = Some(toolbar_rect);
    pane.block_toolbar_popup = popup_bounds;
    clicked
}

/// Updates hovered block from pointer position, retaining the current block
/// while the pointer is moving toward the toolbar. Once motion settles, the
/// next frame applies the block under the pointer.
fn update_block_hover(
    block_hover: &mut Option<u64>,
    hovered: Option<u64>,
    pointer_moving: bool,
    in_pane: bool,
) {
    if !in_pane {
        *block_hover = None;
    } else if !pointer_moving {
        *block_hover = hovered;
    }
}

/// Gap above the toolbar that still counts as hovering it, so moving from the
/// block row into the reserved strip does not briefly clear the toolbar.
const TOOLBAR_GAP: f32 = 4.0;
/// Cap the expanded-failures popup width so long test names still wrap inside
/// wide panes instead of stretching edge-to-edge.
const FAILURE_POPUP_MAX_WIDTH: f32 = 560.0;

/// The toolbar stays hovered across the gap separating it from the grid, so
/// moving toward it does not pass through a non-block row and clear hover.
fn toolbar_retention_rect(toolbar: egui::Rect) -> egui::Rect {
    toolbar.expand(TOOLBAR_GAP)
}

/// Retains hover over the reserved strip (plus its gap) or the expanded
/// failures popup, without treating terminal rows beside the popup as toolbar.
fn pointer_over_toolbar(
    pointer: Option<egui::Pos2>,
    toolbar: Option<egui::Rect>,
    popup: Option<egui::Rect>,
) -> bool {
    pointer.is_some_and(|pointer| {
        toolbar.is_some_and(|toolbar| toolbar_retention_rect(toolbar).contains(pointer))
            || popup.is_some_and(|popup| popup.contains(pointer))
    })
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
    fn pane_split_reserves_toolbar_below_terminal_grid() {
        let pane = egui::Rect::from_min_size(egui::pos2(0.0, 40.0), egui::vec2(800.0, 600.0));
        let (grid, toolbar) = split_pane(pane);

        assert_eq!(grid.min, pane.min);
        assert_eq!(grid.max.x, pane.max.x);
        assert_eq!(toolbar.min.x, pane.min.x);
        assert_eq!(toolbar.max, pane.max);
        assert_eq!(toolbar.height(), BLOCK_TOOLBAR_HEIGHT);
        assert_eq!(grid.bottom(), toolbar.top());
        assert!(grid.intersect(toolbar).height() <= 0.0);
    }

    #[test]
    fn split_pane_reserves_strip_only_when_overlays_can_render() {
        let pane = egui::Rect::from_min_size(egui::pos2(0.0, 40.0), egui::vec2(800.0, 600.0));

        let (grid, toolbar) = split_pane_for(pane, TermMode::empty(), true);
        assert_eq!(grid.bottom(), toolbar.top());
        assert_eq!(toolbar.height(), BLOCK_TOOLBAR_HEIGHT);

        let (grid, toolbar) = split_pane_for(pane, TermMode::ALT_SCREEN, true);
        assert_eq!(grid, pane);
        assert_eq!(toolbar, egui::Rect::NOTHING);

        let (grid, toolbar) = split_pane_for(pane, TermMode::empty(), false);
        assert_eq!(grid, pane);
        assert_eq!(toolbar, egui::Rect::NOTHING);
    }

    #[test]
    fn block_hover_updates_once_pointer_motion_settles() {
        let mut block_hover = Some(1);
        // Retain the current block while the pointer moves across rows toward
        // the toolbar, then apply the hovered block once motion settles.
        update_block_hover(&mut block_hover, Some(2), true, true);
        assert_eq!(block_hover, Some(1));
        update_block_hover(&mut block_hover, Some(2), false, true);
        assert_eq!(block_hover, Some(2));
    }

    #[test]
    fn failures_popup_does_not_retain_hover_beside_it() {
        let pane = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
        let (_, toolbar) = split_pane(pane);
        let popup = egui::Rect::from_min_max(
            egui::pos2(8.0, toolbar.top() - 4.0 - 180.0),
            egui::pos2(400.0, toolbar.top() - 4.0),
        );
        assert!(pointer_over_toolbar(
            Some(popup.center()),
            Some(toolbar),
            Some(popup)
        ));
        assert!(!pointer_over_toolbar(
            Some(egui::pos2(600.0, popup.center().y)),
            Some(toolbar),
            Some(popup)
        ));
    }

    #[test]
    fn toolbar_stays_below_every_visible_block_row() {
        let pane = egui::Rect::from_min_size(egui::pos2(20.0, 60.0), egui::vec2(640.0, 420.0));
        let (grid, toolbar) = split_pane(pane);
        let cell_height = 18.0;
        let rows = (grid.height() / cell_height).floor() as i32;
        assert!(rows > 0);
        for row in 0..rows {
            let row_rect = egui::Rect::from_min_max(
                egui::pos2(grid.left(), grid.top() + row as f32 * cell_height),
                egui::pos2(grid.right(), grid.top() + (row as f32 + 1.0) * cell_height),
            );
            assert!(
                row_rect.intersect(toolbar).height() <= 0.0,
                "toolbar overlaps terminal row {row}"
            );
            assert!(row_rect.bottom() <= toolbar.top());
        }
    }

    #[test]
    fn pane_split_skips_toolbar_when_grid_would_be_unusable() {
        for size in [
            egui::vec2(80.0, 40.0),
            egui::vec2(80.0, 12.0),
            egui::vec2(0.0, 0.0),
        ] {
            let pane = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), size);
            let (grid, toolbar) = split_pane(pane);
            assert_eq!(grid, pane);
            assert_eq!(toolbar, egui::Rect::NOTHING);
        }

        let small = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(80.0, 40.0));
        let (grid, toolbar) = split_pane_for(small, TermMode::empty(), true);
        assert_eq!(grid, small);
        assert_eq!(toolbar, egui::Rect::NOTHING);
    }

    #[test]
    fn toolbar_retains_hover_across_grid_gap() {
        let pane = egui::Rect::from_min_size(egui::pos2(0.0, 40.0), egui::vec2(800.0, 600.0));
        let (grid, toolbar) = split_pane(pane);
        let row = egui::Rect::from_min_size(
            egui::pos2(grid.left(), grid.bottom() - 18.0),
            egui::vec2(grid.width(), 18.0),
        );
        let retention = toolbar_retention_rect(toolbar);
        let x = toolbar.center().x;
        let from = row.bottom() - 0.5;
        let to = toolbar.top() + 0.5;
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
        assert!(row.contains(egui::pos2(x, to)) || retention.contains(egui::pos2(x, to)));
    }
}
