use super::{shell_quote, App};
use crate::gitinfo::expand_home;
use crate::workflows::{self, Workflow, WorkflowStep};
use egui_term::BackendCommand;
use std::collections::BTreeMap;
use std::path::Path;

pub(super) struct WorkflowPreview {
    workflow: Workflow,
    values: BTreeMap<String, String>,
    pane_id: Option<u64>,
    error: Option<String>,
}

impl App {
    pub(super) fn open_workflow_preview(
        &mut self,
        workflow: Workflow,
        provided: Option<BTreeMap<String, String>>,
        ctx: &egui::Context,
    ) {
        let values = workflow.initial_values(provided.as_ref());
        let pane_id = self.tabs.active_pane_id();
        self.workflow_preview = Some(WorkflowPreview {
            workflow,
            values,
            pane_id,
            error: None,
        });
        self.palette.open = false;
        self.history.palette.open = false;
        self.picker = None;
        self.search.close();
        ctx.request_repaint();
    }

    pub(super) fn show_workflow_preview(&mut self, ctx: &egui::Context) {
        let Some(mut preview) = self.workflow_preview.take() else {
            return;
        };
        let mut close = false;
        let mut action: Option<(usize, bool)> = None;
        let mut run_all = false;
        let mut insert_all = false;

        let param_names = preview_param_names(&preview.workflow);
        let missing = preview.workflow.missing_params(&preview.values);
        if missing.is_empty()
            && ctx.memory(|memory| memory.focused().is_none())
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
        {
            insert_all = true;
        }
        let layout = super::viewport::ModalLayout::new(ctx, 620.0);
        let modal =
            egui::Modal::new(egui::Id::unique("repterm-workflow-preview")).show(ctx, |ui| {
                layout.begin(ui);
                layout.body(ui, "workflow-preview-body", |ui| {
                    ui.strong(format!("Workflow: {}", preview.workflow.name));
                    if !preview.workflow.description.is_empty() {
                        ui.weak(&preview.workflow.description);
                    }
                    if let Some(error) = &preview.error {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }

                    if !param_names.is_empty() {
                        ui.separator();
                        ui.strong("Parameters");
                        for name in &param_names {
                            let description = preview
                                .workflow
                                .params
                                .iter()
                                .find(|param| &param.name == name)
                                .map(|param| param.description.as_str())
                                .unwrap_or("");
                            ui.horizontal_wrapped(|ui| {
                                ui.label(name);
                                if let Some(value) = preview.values.get_mut(name) {
                                    ui.add(
                                        egui::TextEdit::singleline(value)
                                            .hint_text("value")
                                            .desired_width(180.0),
                                    );
                                }
                                if !description.is_empty() {
                                    ui.weak(description);
                                }
                            });
                        }
                    }

                    ui.separator();
                    ui.strong("Steps");
                    egui::ScrollArea::vertical()
                        .max_height(320.0)
                        .show(ui, |ui| {
                            for (index, step) in preview.workflow.steps.iter().enumerate() {
                                ui.group(|ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.strong(format!("{}.", index + 1));
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(workflows::render(
                                                    &step.cmd,
                                                    &preview.values,
                                                ))
                                                .monospace(),
                                            )
                                            .wrap(),
                                        );
                                        if step.confirm {
                                            ui.weak("confirm");
                                        } else {
                                            ui.weak("no confirm");
                                        }
                                    });
                                    ui.horizontal_wrapped(|ui| {
                                        ui.weak("cwd");
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(workflows::render(
                                                    &step.cwd,
                                                    &preview.values,
                                                ))
                                                .monospace(),
                                            )
                                            .wrap(),
                                        );
                                    });
                                    ui.horizontal_wrapped(|ui| {
                                        ui.add_enabled_ui(missing.is_empty(), |ui| {
                                            if ui.small_button("Run").clicked() {
                                                action = Some((index, true));
                                            }
                                            if ui.small_button("Insert").clicked() {
                                                action = Some((index, false));
                                            }
                                        });
                                    });
                                });
                            }
                        });

                    if !missing.is_empty() {
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            format!("Fill parameters first: {}", missing.join(", ")),
                        );
                    }
                    ui.weak("Enter inserts all steps. Nothing runs until you use Run or Run all.");
                });
                super::viewport::ModalLayout::footer(ui, |ui| {
                    let ready = missing.is_empty();
                    let run_all_ready = ready && preview.workflow.all_steps_unconfirmed();
                    if ui
                        .add_enabled(ready, egui::Button::new("Insert all"))
                        .on_hover_text("Insert every step as one shell line without running it")
                        .clicked()
                    {
                        insert_all = true;
                    }
                    if ui
                        .add_enabled(run_all_ready, egui::Button::new("Run all"))
                        .on_hover_text(
                            "Run all is only available when every step sets confirm: false",
                        )
                        .clicked()
                    {
                        run_all = true;
                    }
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
            });

        if modal.backdrop_response.clicked()
            || ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            close = true;
        }

        let mut keep_open = !close;
        if let Some((index, run)) = action {
            match workflow_line(&preview.workflow.steps[index], &preview.values) {
                Ok(line) => match self.write_workflow_lines(preview.pane_id, &[line], run) {
                    Ok(()) => keep_open = false,
                    Err(err) => preview.error = Some(err),
                },
                Err(err) => preview.error = Some(err),
            }
        }
        if run_all || insert_all {
            let mut lines = Vec::new();
            for step in &preview.workflow.steps {
                match workflow_line(step, &preview.values) {
                    Ok(line) => lines.push(line),
                    Err(err) => {
                        preview.error = Some(err);
                        break;
                    }
                }
            }
            if preview.error.is_none() {
                let lines = if insert_all {
                    vec![lines.join(" && ")]
                } else {
                    lines
                };
                match self.write_workflow_lines(preview.pane_id, &lines, run_all) {
                    Ok(()) => keep_open = false,
                    Err(err) => preview.error = Some(err),
                }
            }
        }

        if keep_open {
            self.workflow_preview = Some(preview);
        }
    }

    fn write_workflow_lines(
        &mut self,
        pane_id: Option<u64>,
        lines: &[String],
        run: bool,
    ) -> Result<(), String> {
        let Some(pane_id) = pane_id else {
            return Err("No active pane to run the workflow".to_owned());
        };
        if self.tabs.active_pane_id() != Some(pane_id) {
            return Err("The active pane changed; reopen the workflow".to_owned());
        }
        if !self.tabs.pane_running(pane_id) {
            return Err("The shell process has exited; open a new tab".to_owned());
        }
        // Re-check the live shell instead of trusting a snapshot taken when the
        // preview opened. Keys typed into the preview set the input flag even
        // though they never reach the PTY, so only that flag is ignored.
        if !self.tabs.pane_at_prompt_from_modal(pane_id) {
            return Err(
                "The shell is busy or has a partly typed command; wait for an empty prompt"
                    .to_owned(),
            );
        }
        let mut text = String::new();
        for (index, line) in lines.iter().enumerate() {
            text.push_str(line);
            if run || index + 1 < lines.len() {
                text.push('\n');
            }
        }
        if let Some(pane) = self.tabs.pane_mut(pane_id) {
            pane.backend
                .process_command(BackendCommand::Write(text.into_bytes()));
        }
        if run {
            if let Some(line) = lines.first() {
                self.tabs.start_chat_task(pane_id, line.clone());
            }
        }
        Ok(())
    }

    pub(super) fn start_workflow_fill(&mut self, name: &str, ctx: &egui::Context) {
        self.workflows = workflows::load_all();
        let Some(workflow) = self
            .workflows
            .iter()
            .find(|workflow| workflow.name == name)
            .cloned()
        else {
            self.chat.error = Some(format!("Workflow not found: {name}"));
            self.chat.input.clear();
            ctx.request_repaint();
            return;
        };
        self.chat.input.clear();
        if workflow.placeholders().is_empty() {
            self.chat.pending_workflow = None;
            self.clear_inline_agent_output();
            self.open_workflow_preview(workflow, None, ctx);
            return;
        }
        let prompt = workflow.fill_prompt();
        self.chat.pending_workflow = Some(workflow);
        self.chat.input = prompt;
        let focus_composer = self.tabs.chat_open();
        self.send_chat(ctx, focus_composer);
        if self.chat.rx.is_none() {
            self.chat.pending_workflow = None;
        }
    }

    fn clear_inline_agent_output(&mut self) {
        if self.inline_agent_open {
            self.agent_output_committed = true;
            self.inline_agent_open = false;
            self.agent_conversation = false;
            self.agent_pane = None;
        }
    }

    pub(super) fn finish_workflow_fill(&mut self, ctx: &egui::Context) {
        let Some(workflow) = self.chat.pending_workflow.take() else {
            return;
        };
        // A failed request leaves no new assistant reply, so never fall back to
        // a stale answer from an earlier turn.
        if self.chat.error.is_some() {
            ctx.request_repaint();
            return;
        }
        // The answer must be the assistant reply for this turn. A tool-only or
        // empty turn has no such reply, and an older message would be stale.
        let Some(answer) = self
            .chat
            .messages
            .last()
            .filter(|message| message.role == crate::llm::Role::Assistant)
            .map(|message| message.content.clone())
        else {
            self.chat.error = Some("The assistant returned no workflow parameters".to_owned());
            ctx.request_repaint();
            return;
        };
        let values = match workflows::parse_param_values(&answer, &workflow) {
            Ok(values) => values,
            Err(err) => {
                self.chat.error = Some(format!("Could not fill workflow parameters: {err}"));
                ctx.request_repaint();
                return;
            }
        };
        // The assistant response is data for the preview, not something to
        // replay into the terminal scrollback.
        self.clear_inline_agent_output();
        self.open_workflow_preview(workflow, Some(values), ctx);
    }
}

fn preview_param_names(workflow: &Workflow) -> Vec<String> {
    let mut names = workflow
        .params
        .iter()
        .map(|param| param.name.clone())
        .collect::<Vec<_>>();
    for name in workflow.placeholders() {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

fn workflow_line(step: &WorkflowStep, values: &BTreeMap<String, String>) -> Result<String, String> {
    let cwd = workflows::render(&step.cwd, values);
    let cwd = cwd.trim();
    let cmd = workflows::render(&step.cmd, values);
    if cmd.trim().is_empty() {
        return Err("The workflow step is empty".to_owned());
    }
    if cmd.contains(['\n', '\r']) {
        return Err("Workflow steps must be a single line".to_owned());
    }
    let mut line = String::new();
    if !cwd.is_empty() && cwd != "." {
        let home = std::env::var("HOME").ok();
        let cwd = expand_home(cwd, home.as_deref()).unwrap_or_else(|| cwd.to_owned());
        line.push_str("(cd -- ");
        line.push_str(&shell_quote(Path::new(&cwd)));
        line.push_str(" && ");
        line.push_str(&cmd);
        line.push(')');
    } else {
        line.push_str(&cmd);
    }
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::WorkflowParam;

    fn step(cmd: &str, cwd: &str) -> WorkflowStep {
        WorkflowStep {
            cmd: cmd.to_owned(),
            cwd: cwd.to_owned(),
            confirm: true,
        }
    }

    #[test]
    fn workflow_lines_render_params_and_cwd() {
        let values = BTreeMap::from([("branch".to_owned(), "feature/x".to_owned())]);
        let line = workflow_line(&step("git push origin {{branch}}", "."), &values).unwrap();
        assert_eq!(line, "git push origin feature/x");

        let line = workflow_line(&step("cargo test", "crates/core"), &values).unwrap();
        assert_eq!(line, "(cd -- 'crates/core' && cargo test)");
    }

    #[test]
    fn parameter_names_keep_workflow_order_then_placeholders() {
        let workflow = Workflow {
            name: "test".to_owned(),
            description: String::new(),
            params: vec![WorkflowParam {
                name: "issue".to_owned(),
                ..WorkflowParam::default()
            }],
            steps: vec![step("echo {{branch}} {{issue}}", ".")],
        };
        assert_eq!(preview_param_names(&workflow), vec!["issue", "branch"]);
    }
}
