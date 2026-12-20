//! Problems panel for structured compiler, test and linter diagnostics.
//!
//! The panel is attached to the active pane and shows the diagnostics parsed
//! from the newest finished command block. Parsing stays local; the panel only
//! opens locations through the existing link/editor path and only asks the AI
//! about an explicitly selected problem.

use super::App;
use crate::blocks::BlockStore;
use crate::diagnostics::{ask_prompt, Diagnostic, Severity};
use crate::links::{self, Link, Target};
use crate::theme::Theme;
use std::path::PathBuf;

/// State for the problems panel. Selection follows the active pane so a tab or
/// pane switch never points at a stale diagnostic.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ProblemsState {
    pub(super) open: bool,
    selected: Option<usize>,
    pane_id: Option<u64>,
    block_id: Option<u64>,
}

impl Default for ProblemsState {
    fn default() -> Self {
        Self {
            open: true,
            selected: None,
            pane_id: None,
            block_id: None,
        }
    }
}

impl ProblemsState {
    pub(super) fn sync(&mut self, pane_id: u64, block_id: Option<u64>, count: usize) {
        if self.pane_id != Some(pane_id) || self.block_id != block_id {
            self.pane_id = Some(pane_id);
            self.block_id = block_id;
            self.selected = None;
        }
        if count == 0 {
            self.selected = None;
        } else {
            self.selected = Some(self.selected.unwrap_or(0).min(count - 1));
        }
    }

    pub(super) fn toggle(&mut self) {
        self.open = !self.open;
    }

    pub(super) fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub(super) fn select(&mut self, index: usize, count: usize) {
        if count == 0 {
            self.selected = None;
        } else {
            self.selected = Some(index.min(count - 1));
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Problem {
    pub(super) diagnostic: Diagnostic,
    pub(super) source: String,
    pub(super) cwd: Option<String>,
    pub(super) pane_id: u64,
    pub(super) block_id: u64,
}

/// Collects the diagnostics from the newest finished block, so the panel
/// mirrors the latest build/test/lint run and clears when a later command
/// finishes without diagnostics instead of showing stale errors.
pub(super) fn collect(pane_id: u64, blocks: &BlockStore) -> Vec<Problem> {
    let Some(block) = blocks.iter().rev().find(|block| block.ended_ms.is_some()) else {
        return Vec::new();
    };
    block
        .diagnostics
        .iter()
        .map(|diagnostic| Problem {
            diagnostic: diagnostic.clone(),
            source: block.command.clone(),
            cwd: block.cwd.clone(),
            pane_id,
            block_id: block.id,
        })
        .collect()
}

impl App {
    pub(super) fn show_problems(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if self.settings_open || self.tabs.chat_open() {
            return;
        }
        let Some(pane_id) = self.tabs.active_pane_id() else {
            return;
        };
        let Some(pane) = self
            .tabs
            .active_tab()
            .and_then(|tab| tab.panes.iter().find(|pane| pane.backend.id == pane_id))
        else {
            return;
        };
        let problems = collect(pane_id, &pane.blocks);
        let block_id = problems.first().map(|problem| problem.block_id);
        self.problems.sync(pane_id, block_id, problems.len());
        if !self.problems.open || problems.is_empty() {
            return;
        }

        let theme = self.theme.clone();
        let selected = self.problems.selected();
        let mut close = false;
        let mut open_request = None;
        let mut ask_request = None;
        egui::Panel::bottom("problems_panel")
            .resizable(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong(format!("Problems ({})", problems.len()));
                    ui.weak("Ctrl+Shift+D");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("×")
                            .on_hover_text("Close problems panel")
                            .clicked()
                        {
                            close = true;
                        }
                    });
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .max_height(150.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for (index, problem) in problems.iter().enumerate() {
                            let is_selected = selected == Some(index);
                            ui.horizontal(|ui| {
                                severity_badge(ui, &problem.diagnostic, &theme);
                                let location = problem
                                    .diagnostic
                                    .location()
                                    .unwrap_or_else(|| "(no location)".to_owned());
                                let label = ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(location)
                                            .monospace()
                                            .color(theme.accent()),
                                    )
                                    .sense(egui::Sense::click())
                                    .wrap_mode(egui::TextWrapMode::Truncate),
                                );
                                if label.clicked() {
                                    open_request = Some(index);
                                }
                                if problem.diagnostic.file.is_some() {
                                    label.on_hover_text("Open this location");
                                }
                                ui.weak(clip(&problem.source, 28));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("Ask AI").clicked() {
                                            ask_request = Some(index);
                                        }
                                        if ui.selectable_label(is_selected, "Open").clicked() {
                                            open_request = Some(index);
                                        }
                                    },
                                );
                            });
                            ui.label(
                                egui::RichText::new(&problem.diagnostic.message)
                                    .small()
                                    .color(ui.visuals().text_color()),
                            );
                        }
                    });
            });

        if close {
            self.problems.open = false;
        }
        if let Some(index) = open_request {
            self.problems.select(index, problems.len());
            self.open_problem(&problems[index]);
        }
        if let Some(index) = ask_request {
            self.problems.select(index, problems.len());
            self.ask_about_problem(&problems[index], ctx);
        }
    }

    fn open_problem(&self, problem: &Problem) {
        if self.tabs.pane_remote(problem.pane_id).is_some() {
            return;
        }
        let Some(file) = problem.diagnostic.file.as_deref() else {
            return;
        };
        let link = Link {
            start: 0,
            end: 0,
            target: Target::File {
                path: PathBuf::from(file),
                line: problem.diagnostic.line,
                column: problem.diagnostic.column,
            },
        };
        let cwd = problem.cwd.as_deref().map(std::path::Path::new);
        if !links::open(&link, cwd, &self.settings.editor_command) {
            log::warn!("failed to open diagnostic location: {file}");
        }
    }

    fn ask_about_problem(&mut self, problem: &Problem, ctx: &egui::Context) {
        let Some(tab_id) = self.tabs.active() else {
            return;
        };
        if self.chat_for_tab(tab_id).rx.is_some()
            || self.chat_for_tab(tab_id).running_exec.is_some()
            || self.chat_for_tab(tab_id).pending_exec.is_some()
        {
            log::warn!("diagnostic ask skipped while chat is busy");
            return;
        }
        let output = self
            .tabs
            .active_tab()
            .and_then(|tab| {
                tab.panes
                    .iter()
                    .find(|pane| pane.backend.id == problem.pane_id)
            })
            .and_then(|pane| pane.blocks.block(problem.block_id))
            .map(|block| block.output.clone());
        let context = if self.settings.include_terminal_context {
            output
        } else {
            None
        };
        let prompt = ask_prompt(
            &problem.diagnostic,
            &problem.source,
            problem.cwd.as_deref(),
            context.as_deref(),
        );
        self.chat_for_tab_mut(tab_id).input = prompt;
        self.open_chat(ctx);
        self.send_chat(ctx, true);
    }
}

fn severity_badge(ui: &mut egui::Ui, diagnostic: &Diagnostic, theme: &Theme) {
    let (marker, color) = match diagnostic.severity {
        Severity::Error => ("●", theme.del()),
        Severity::Warning => ("▲", theme.warn()),
    };
    ui.colored_label(color, marker)
        .on_hover_text(diagnostic.severity.label());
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
    use super::{collect, ProblemsState};
    use crate::blocks::BlockStore;

    #[test]
    fn collect_uses_the_latest_block_with_diagnostics() {
        let mut blocks = BlockStore::default();
        let first = blocks.begin("cargo test", Some("/repo".to_owned()), None, 0);
        assert!(blocks.finish(first, Some(1), "src/a.rs:1:1: error: old", None, 1));
        let empty = blocks.begin("ls", None, None, 2);
        assert!(blocks.finish(empty, Some(0), "src/listing.txt", None, 3));
        let second = blocks.begin("cargo build", Some("/repo".to_owned()), None, 4);
        assert!(blocks.finish(second, Some(1), "src/b.rs:2:2: warning: new", None, 5));

        let problems = collect(7, &blocks);
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].source, "cargo build");
        assert_eq!(problems[0].pane_id, 7);
        assert_eq!(
            problems[0].diagnostic.location().as_deref(),
            Some("src/b.rs:2:2")
        );
    }

    #[test]
    fn collect_clears_after_a_successful_run() {
        let mut blocks = BlockStore::default();
        let failed = blocks.begin("cargo build", Some("/repo".to_owned()), None, 0);
        assert!(blocks.finish(failed, Some(1), "src/a.rs:1:1: error: old", None, 1));
        let fixed = blocks.begin("cargo build", Some("/repo".to_owned()), None, 2);
        assert!(blocks.finish(fixed, Some(0), "Finished dev target(s)", None, 3));

        assert!(collect(7, &blocks).is_empty());
    }

    #[test]
    fn collect_is_empty_without_diagnostics() {
        let blocks = BlockStore::default();
        assert!(collect(1, &blocks).is_empty());
    }

    #[test]
    fn switching_panes_or_blocks_resets_the_selection() {
        let mut state = ProblemsState::default();
        state.sync(1, Some(10), 3);
        state.select(2, 3);
        assert_eq!(state.selected(), Some(2));

        state.sync(2, Some(10), 3);
        assert_eq!(state.selected(), Some(0));

        state.select(2, 3);
        state.sync(2, Some(11), 3);
        assert_eq!(state.selected(), Some(0));
    }

    #[test]
    fn selection_clamps_to_the_available_problems() {
        let mut state = ProblemsState::default();
        state.sync(1, Some(10), 4);
        state.select(9, 4);
        assert_eq!(state.selected(), Some(3));

        state.sync(1, Some(10), 2);
        assert_eq!(state.selected(), Some(1));

        state.sync(1, None, 0);
        assert_eq!(state.selected(), None);
    }

    #[test]
    fn toggle_controls_visibility() {
        let mut state = ProblemsState::default();
        assert!(state.open);
        state.toggle();
        assert!(!state.open);
        state.toggle();
        assert!(state.open);
    }
}
