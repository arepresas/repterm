//! Interactive confirmation card for opt-in shell command previews.

use super::App;
use crate::command_preview::{self, PreviewAnalysis};
use egui_term::BackendCommand;
use std::path::PathBuf;

#[derive(Clone)]
pub(super) struct PendingCommandPreview {
    pub pane_id: u64,
    pub tab_id: u64,
    pub cwd: PathBuf,
    /// The exact text currently in the shell's editable buffer. Confirming
    /// sends Enter only; the command text is never rewritten.
    pub command: String,
    pub analysis: PreviewAnalysis,
    pub refresh_notice: Option<String>,
}

fn is_plain_enter(event: &egui::Event) -> bool {
    matches!(
        event,
        egui::Event::Key {
            key: egui::Key::Enter,
            pressed: true,
            modifiers,
            ..
        } if modifiers.is_none()
    )
}

impl App {
    /// Intercepts a plain Enter at the active local shell prompt when command
    /// preview is enabled and the submitted line belongs to the supported
    /// risky set. The Enter event is removed so the analyzed command is not
    /// executed until the user confirms.
    pub(super) fn maybe_intercept_command_preview(
        &mut self,
        ctx: &egui::Context,
        terminal_focused: bool,
    ) {
        if !self.settings.command_preview
            || self.pending_command_preview.is_some()
            || !terminal_focused
            || self.inline_agent_open
            || self.agent_conversation
            || self.pane_prefix
            || self.tabs.broadcast_active()
        {
            return;
        }
        let frame_input = ctx.input(|input| {
            let enter = input.events.iter().any(is_plain_enter);
            let editing = input.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::Ime(_)
                )
            });
            (enter, editing)
        });
        let (has_enter, editing) = frame_input;
        if !has_enter || editing {
            return;
        }
        let Some(pane_id) = self.tabs.active_pane_id() else {
            return;
        };
        if self.tabs.pane_remote(pane_id).is_some() {
            return;
        }
        let Some(command) = self.tabs.pane_command_input_line(pane_id) else {
            return;
        };
        if command.trim().is_empty() {
            return;
        }
        let Some(cwd) = self
            .active_cwd()
            .map(PathBuf::from)
            .map(|path| std::fs::canonicalize(&path).unwrap_or(path))
        else {
            return;
        };
        let analysis = command_preview::analyze(&command, &cwd);
        if !analysis.is_applicable() {
            return;
        }
        let Some(tab_id) = self.tabs.tab_for_pane(pane_id) else {
            return;
        };
        // Consume the Enter so egui_term writes nothing to the PTY. The typed
        // text stays in the shell's readline buffer, untouched.
        ctx.input_mut(|input| {
            input.events.retain(|event| !is_plain_enter(event));
        });
        self.pending_command_preview = Some(PendingCommandPreview {
            pane_id,
            tab_id,
            cwd,
            command,
            analysis,
            refresh_notice: None,
        });
        ctx.request_repaint();
    }

    fn cancel_command_preview(&mut self, ctx: &egui::Context) {
        // No PTY input is sent: the shell and its typed line are left as they
        // were before Enter was pressed.
        self.pending_command_preview = None;
        ctx.request_repaint();
    }

    fn confirm_command_preview(&mut self, ctx: &egui::Context) {
        let Some(mut pending) = self.pending_command_preview.take() else {
            return;
        };
        if self.tabs.has_pane(pending.pane_id) {
            if let PreviewAnalysis::Ready(preview) = &pending.analysis {
                if let Err(reason) = command_preview::revalidate(preview) {
                    let fresh = command_preview::analyze(&pending.command, &pending.cwd);
                    pending.analysis = fresh;
                    pending.refresh_notice = Some(reason);
                    self.pending_command_preview = Some(pending);
                    ctx.request_repaint();
                    return;
                }
            }
            let still_same_context = self.tabs.tab_for_pane(pending.pane_id)
                == Some(pending.tab_id)
                && self.tabs.active() == Some(pending.tab_id)
                && self.tabs.active_pane_id() == Some(pending.pane_id)
                && self.tabs.pane_remote(pending.pane_id).is_none()
                && self
                    .tabs
                    .pane_command_input_line(pending.pane_id)
                    .as_deref()
                    == Some(pending.command.as_str());
            if still_same_context {
                if let Some(pane) = self.tabs.pane_mut(pending.pane_id) {
                    // Enter only: the shell has the unchanged approved command
                    // in its own input buffer.
                    pane.backend
                        .process_command(BackendCommand::Write(vec![0x0d]));
                }
            }
        }
        ctx.request_repaint();
    }

    pub(super) fn show_command_preview(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending_command_preview.clone() else {
            return;
        };
        if !self.tabs.has_pane(pending.pane_id)
            || self.tabs.tab_for_pane(pending.pane_id) != Some(pending.tab_id)
            || self.tabs.active() != Some(pending.tab_id)
            || self.tabs.active_pane_id() != Some(pending.pane_id)
        {
            self.pending_command_preview = None;
            return;
        }
        let mut confirm = false;
        let mut cancel = false;
        let warn = self.theme.warn();
        let del = self.theme.del();
        let modal = egui::Modal::new(egui::Id::unique("repterm-command-preview")).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.strong("Review risky shell command");
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.strong("Command");
                ui.monospace(&pending.command);
            });
            ui.horizontal(|ui| {
                ui.strong("Directory");
                ui.monospace(command_preview::quote_path(&pending.cwd));
            });
            if let Some(notice) = &pending.refresh_notice {
                ui.add_space(4.0);
                ui.colored_label(warn, notice);
            }
            ui.separator();
            match &pending.analysis {
                PreviewAnalysis::Ready(preview) => {
                    ui.strong(&preview.summary);
                    if !preview.targets.is_empty() {
                        ui.add_space(4.0);
                        ui.strong(format!(
                            "Exact targets ({}{})",
                            preview.targets.len(),
                            if preview.target_count > preview.targets.len() {
                                format!(" of {}", preview.target_count)
                            } else {
                                String::new()
                            }
                        ));
                        egui::ScrollArea::vertical()
                            .id_salt("repterm-preview-targets")
                            .max_height(150.0)
                            .show(ui, |ui| {
                                for target in &preview.targets {
                                    let mut line = format!(
                                        "{} [{}]",
                                        target.quoted(),
                                        target.kind.label()
                                    );
                                    if let Some(scope) = target.scope {
                                        line.push_str(&format!(": {}", scope.label()));
                                    }
                                    if let Some(note) = &target.note {
                                        line.push_str(&format!(" — {note}"));
                                    }
                                    ui.monospace(line);
                                }
                            });
                    }
                    if !preview.details.is_empty() {
                        ui.add_space(4.0);
                        ui.strong("Relevant changes");
                        egui::ScrollArea::vertical()
                            .id_salt("repterm-preview-details")
                            .max_height(180.0)
                            .show(ui, |ui| {
                                for line in &preview.details {
                                    ui.monospace(line);
                                }
                            });
                    }
                    if !preview.warnings.is_empty() {
                        ui.add_space(4.0);
                        for warning in &preview.warnings {
                            ui.colored_label(warn, format!("Warning: {warning}"));
                        }
                    }
                }
                PreviewAnalysis::Unsupported {
                    command: _,
                    cwd: _,
                    reason,
                } => {
                    ui.colored_label(del, format!("Preview refused: {reason}"));
                    ui.label(
                        "This command uses syntax the preview will not guess about. Confirming still runs the exact command shown above.",
                    );
                }
                PreviewAnalysis::NotApplicable => {}
            }
            ui.add_space(6.0);
            ui.weak(command_preview::ADVISORY);
            ui.separator();
            ui.horizontal(|ui| {
                let run_label = if matches!(pending.analysis, PreviewAnalysis::Unsupported { .. }) {
                    "Run anyway"
                } else {
                    "Run command"
                };
                if ui.button(run_label).clicked() {
                    confirm = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
                ui.weak("Enter was not sent to the shell");
            });
        });
        if modal.backdrop_response.clicked() {
            cancel = true;
        }
        if !confirm
            && !cancel
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            cancel = true;
        }
        if cancel {
            self.cancel_command_preview(ctx);
        } else if confirm {
            self.confirm_command_preview(ctx);
        }
    }
}
