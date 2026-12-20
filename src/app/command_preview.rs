//! Interactive confirmation card for opt-in shell command previews.

use super::App;
use crate::command_preview::{self, PreviewAnalysis};
use egui_term::BackendCommand;
use std::path::PathBuf;

#[derive(Clone)]
pub(super) struct PendingCommandPreview {
    pub pane_id: u64,
    pub tab_id: u64,
    pub cwd: Option<PathBuf>,
    /// The exact text currently in the shell's editable buffer. Confirming
    /// sends Enter only; the command text is never rewritten.
    pub command: String,
    pub analysis: PreviewAnalysis,
    pub refresh_notice: Option<String>,
}

/// Every key egui_term maps to CR/LF and therefore treats as submitting the
/// shell's current input line.
fn is_submit_key(event: &egui::Event) -> bool {
    match event {
        egui::Event::Key {
            key: egui::Key::Enter,
            pressed: true,
            modifiers,
            ..
        } => {
            !modifiers.alt && !modifiers.mac_cmd && (modifiers.is_none() || modifiers.shift_only())
        }
        egui::Event::Key {
            key: egui::Key::M | egui::Key::J,
            pressed: true,
            modifiers,
            ..
        } => modifiers.ctrl && !modifiers.alt && !modifiers.mac_cmd,
        _ => false,
    }
}

impl App {
    fn verified_pane_cwd(&self, pane_id: u64) -> Option<PathBuf> {
        self.tabs
            .pane_verified_cwd(pane_id)
            .map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()))
    }

    /// Intercepts an Enter submission at the active local shell prompt when
    /// command preview is enabled and the submitted line belongs to the
    /// supported risky set. The event is removed so the analyzed command is not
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
        // Prompt hooks carry the verified shell cwd. Drain pending markers
        // before analyzing so a just-finished `cd` cannot leave it stale.
        if let Some(pane_id) = self.tabs.active_pane_id() {
            let threshold = self
                .settings
                .notify_threshold_secs
                .map(std::time::Duration::from_secs);
            for task in self
                .tabs
                .refresh_task_state(pane_id, threshold, std::time::Instant::now())
            {
                self.notify_task(task);
            }
        }
        let frame_input = ctx.input(|input| {
            let enter = input.events.iter().any(is_submit_key);
            let editing = input.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::Ime(_)
                )
            });
            (enter, editing)
        });
        let (has_enter, editing) = frame_input;
        if !has_enter {
            return;
        }
        if editing {
            ctx.input_mut(|input| {
                input.events.retain(|event| !is_submit_key(event));
            });
            return;
        }
        let Some(pane_id) = self.tabs.active_pane_id() else {
            return;
        };
        if self.tabs.pane_remote(pane_id).is_some() {
            return;
        }
        let Some(command) = self.tabs.pane_command_input_line(pane_id) else {
            // Never consume Enter without showing a card: if the input line
            // cannot be reconstructed (multiline paste, unknown prompt prefix,
            // or mid-line editing), let the shell receive the key unchanged.
            return;
        };
        if command.trim().is_empty() {
            return;
        }
        let cwd = self.verified_pane_cwd(pane_id);
        let analysis = match &cwd {
            Some(cwd) => {
                let analysis = command_preview::analyze(&command, cwd);
                if !analysis.is_applicable() {
                    return;
                }
                analysis
            }
            None => {
                if !command_preview::mentions_risky_command(&command) {
                    return;
                }
                PreviewAnalysis::Unsupported {
                    command: command.clone(),
                    cwd: PathBuf::new(),
                    reason: "the shell working directory has not been reported yet; wait for the prompt and try again".to_owned(),
                }
            }
        };
        let Some(tab_id) = self.tabs.tab_for_pane(pane_id) else {
            return;
        };
        // Consume the submission key so egui_term writes nothing to the PTY.
        // The typed text stays in the shell's readline buffer, untouched.
        ctx.input_mut(|input| {
            input.events.retain(|event| !is_submit_key(event));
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
                    let fresh = match &pending.cwd {
                        Some(cwd) => command_preview::analyze(&pending.command, cwd),
                        None => PreviewAnalysis::Unsupported {
                            command: pending.command.clone(),
                            cwd: PathBuf::new(),
                            reason: "the shell working directory is still unknown".to_owned(),
                        },
                    };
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
                && self.verified_pane_cwd(pending.pane_id) == pending.cwd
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
        let layout = super::viewport::ModalLayout::new(ctx, 560.0);
        let modal = egui::Modal::new(egui::Id::unique("repterm-command-preview")).show(ctx, |ui| {
            layout.begin(ui);
            layout.body(ui, "command-preview-body", |ui| {
                ui.strong("Review risky shell command");
                ui.add_space(6.0);
                super::viewport::field_row(ui, "Command", &pending.command);
                let directory = match &pending.cwd {
                    Some(cwd) => command_preview::quote_path(cwd),
                    None => "unknown (shell metadata unavailable)".to_owned(),
                };
                super::viewport::field_row(ui, "Directory", &directory);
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
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(line).monospace(),
                                            )
                                            .wrap(),
                                        );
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
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(line).monospace(),
                                            )
                                            .wrap(),
                                        );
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
            });
            super::viewport::ModalLayout::footer(ui, |ui| {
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
