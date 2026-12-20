use super::chat::{chat_composer_id, ChatState};
use super::tools_turn::{permission_is_exec, permission_rows, PermissionDecision};
use super::App;
use crate::chat_view;
use crate::exec::{self, ExecDecision, ExecPolicy};
use crate::llm::{ChatMessage, Role};
use crate::theme::Theme;
use crate::tools::requires_fresh_approval;

impl App {
    /// Selectable labels emit `TextSelectionSettled` when the user finishes a
    /// drag; the vendored terminal reuses the same command. Copy its text once
    /// here and show a short confirmation.
    pub(super) fn take_copy_commands(&mut self, ctx: &egui::Context) {
        let commands = ctx.output_mut(|output| std::mem::take(&mut output.commands));
        for command in commands {
            if let egui::OutputCommand::TextSelectionSettled(text) = command {
                if text.trim().is_empty() {
                    continue;
                }
                ctx.copy_text(text);
                self.copy_toast = Some(std::time::Instant::now());
                ctx.request_repaint();
            }
        }
    }

    pub(super) fn show_copy_toast(&mut self, ctx: &egui::Context) {
        const TOAST_SECONDS: f64 = 2.0;
        let Some(at) = self.copy_toast else {
            return;
        };
        if at.elapsed().as_secs_f64() >= TOAST_SECONDS {
            self.copy_toast = None;
            ctx.request_repaint();
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
        egui::Area::new(egui::Id::unique("repterm-copy-toast"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-14.0, -14.0))
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(ui.visuals().widgets.noninteractive.bg_fill)
                    .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.label("Copied to clipboard");
                    });
            });
    }

    pub(super) fn show_permission(&mut self, ctx: &egui::Context) {
        let Some((request, tab_id, cwd)) = self.chat().and_then(|chat| {
            chat.turn.as_ref().and_then(|turn| {
                turn.permission
                    .clone()
                    .map(|request| (request, turn.tab_id, turn.cwd.display().to_string()))
            })
        }) else {
            return;
        };
        let is_exec = permission_is_exec(&request);
        let policy = ExecPolicy::from_config(&self.settings.exec_allowlist);
        let del = self.theme.del();
        let mut rows = permission_rows(&request, &policy);
        if is_exec {
            rows[1].1 = cwd;
        } else {
            rows[2].1 = cwd;
        }
        let preview = request.preview.as_ref();
        let sandbox_label = is_exec.then(|| self.sandbox_config().label());
        // Writes always prompt and `.git` needs a fresh decision, so a session
        // grant button would promise an effect it cannot have.
        let can_always_allow = is_exec
            || (!request.key.tool.is_write() && !requires_fresh_approval(&request.key.path));
        let mut decision = None;

        let layout = super::viewport::ModalLayout::new(ctx, 420.0);
        let modal = egui::Modal::new(egui::Id::unique("repterm-tool-permission")).show(ctx, |ui| {
            layout.begin(ui);
            layout.body(ui, "tool-permission-body", |ui| {
                ui.strong(if is_exec {
                    format!(
                        "Approve command (tab {}, {} of {})",
                        tab_id, request.index, request.total
                    )
                } else {
                    format!(
                        "Permission requested: {} (tab {}, {} of {})",
                        request.key.tool.as_str(),
                        tab_id,
                        request.index,
                        request.total
                    )
                });
                ui.add_space(6.0);
                for (label, value) in &rows {
                    super::viewport::field_row(ui, label, value);
                }
                if let Some(label) = &sandbox_label {
                    super::viewport::field_row(ui, "Sandbox", label);
                }
                if let Some(preview) = preview {
                    ui.separator();
                    ui.strong("Diff preview");
                    match preview {
                        Ok(text) => {
                            egui::ScrollArea::vertical()
                                .id_salt("tool-permission-diff")
                                .max_height(180.0)
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(text.as_str()).monospace(),
                                        )
                                        .wrap(),
                                    );
                                });
                        }
                        Err(err) => {
                            ui.colored_label(del, err);
                        }
                    }
                }
            });
            super::viewport::ModalLayout::footer(ui, |ui| {
                if ui
                    .button(if is_exec { "Run" } else { "Allow once" })
                    .clicked()
                {
                    decision = Some(PermissionDecision::AllowOnce);
                }
                if can_always_allow {
                    let hover = if is_exec {
                        "Always allow this command in this directory"
                    } else {
                        "Always allow this path"
                    };
                    let label = if is_exec {
                        "Always allow in this dir"
                    } else {
                        "Always allow this path"
                    };
                    if ui.button(label).on_hover_text(hover).clicked() {
                        decision = Some(PermissionDecision::AllowAlways);
                    }
                }
                if ui.button(if is_exec { "Deny" } else { "Reject" }).clicked() {
                    decision = Some(PermissionDecision::Deny);
                }
            });
        });

        if modal.backdrop_response.clicked() {
            decision = Some(PermissionDecision::Deny);
        }
        if let Some(decision) = decision {
            self.resolve_permission(decision, ctx);
        }
    }

    /// Approval card for a command started from an assistant code block. Unlike
    /// agent tool calls it has no tool round, so it is confirmed separately.
    pub(super) fn show_pending_exec(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.chat().and_then(|chat| chat.pending_exec.clone()) else {
            return;
        };
        let policy = ExecPolicy::from_config(&self.settings.exec_allowlist);
        let risk = policy.risk(&pending.command);
        let sandbox_label = self.sandbox_config().label();
        let mut decision = None;
        let layout = super::viewport::ModalLayout::new(ctx, 420.0);
        let modal = egui::Modal::new(egui::Id::unique("repterm-exec-confirm")).show(ctx, |ui| {
            layout.begin(ui);
            layout.body(ui, "exec-confirm-body", |ui| {
                ui.strong("Run command?");
                ui.add_space(6.0);
                let pane_label = self
                    .tabs
                    .tab_for_pane(pending.pane_id)
                    .and_then(|tab| self.tabs.title(tab))
                    .unwrap_or("terminal")
                    .to_owned();
                for (label, value) in [
                    ("Command", pending.command.clone()),
                    ("Directory", pending.cwd.display().to_string()),
                    ("Pane", pane_label),
                    ("Risk", risk.label().to_owned()),
                    (
                        "Reason",
                        exec::deny_reason(&pending.command)
                            .unwrap_or("requires confirmation")
                            .to_owned(),
                    ),
                    ("Sandbox", sandbox_label),
                ] {
                    super::viewport::field_row(ui, label, &value);
                }
            });
            super::viewport::ModalLayout::footer(ui, |ui| {
                if ui.button("Run").clicked() {
                    decision = Some(true);
                }
                if ui.button("Deny").clicked() {
                    decision = Some(false);
                }
            });
        });
        if modal.backdrop_response.clicked() {
            decision = Some(false);
        }
        if let Some(run) = decision {
            if let Some(chat) = self.chat_mut() {
                chat.pending_exec = None;
            }
            if run {
                if let Err(err) = self.start_code_block_exec(pending, ExecDecision::Approve, ctx) {
                    if let Some(chat) = self.chat_mut() {
                        chat.error = Some(err);
                    }
                    ctx.request_repaint();
                }
            } else {
                exec::audit(&pending.command, &pending.cwd, ExecDecision::Deny, risk);
                if let Some(chat) = self.chat_mut() {
                    chat.error = Some("Command denied".to_owned());
                }
                ctx.request_repaint();
            }
        }
    }

    pub(super) fn show_chat(&mut self, ui: &mut egui::Ui) {
        let Some(tab_id) = self.tabs.active() else {
            return;
        };
        let ctx = ui.ctx().clone();
        let ctx = &ctx;
        let progress = self
            .chat_for_tab(tab_id)
            .agent_progress(std::time::Instant::now(), self.settings.max_tool_rounds());
        let busy = progress.is_some();
        let theme = self.theme.clone();
        let code_font = egui::FontId::monospace(self.settings.font_size);
        let mut close = false;
        let mut open_settings = false;
        let mut submit = false;
        let mut cancel = false;
        let mut retry = false;
        let mut insert: Option<String> = None;
        let mut run: Option<String> = None;
        let composer_id = chat_composer_id();

        egui::Panel::top("chat_header")
            .min_size(34.0)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.strong("AI chat");
                    let (color, hint): (egui::Color32, String) =
                        if self.chat_for_tab(tab_id).error.is_some() {
                            (theme.del(), "● error".to_owned())
                        } else if let Some(progress) = &progress {
                            (theme.warn(), progress.compact())
                        } else if self.settings.api_key.trim().is_empty() {
                            (theme.warn(), "● no API key configured".to_owned())
                        } else {
                            (theme.add(), "● ready".to_owned())
                        };
                    ui.colored_label(color, hint);
                    let model = if self.settings.model.trim().is_empty() {
                        "no model configured"
                    } else {
                        self.settings.model.as_str()
                    };
                    ui.add(egui::Label::new(egui::RichText::new(model).weak()).truncate());
                    if ui.small_button("×").on_hover_text("Close chat").clicked() {
                        close = true;
                    }
                    if ui.small_button("Settings").clicked() {
                        open_settings = true;
                    }
                    ui.weak(if self.settings.include_terminal_context {
                        "Terminal included"
                    } else {
                        "Terminal excluded"
                    });
                });
            });

        egui::Panel::bottom("chat_composer").show(ui, |ui| {
            ui.add_space(4.0);
            if let Some(progress) = &progress {
                ui.label(
                    egui::RichText::new(progress.line())
                        .small()
                        .color(theme.warn()),
                );
            }
            if let Some(error) = &self.chat_for_tab(tab_id).error {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(theme.del(), "Error:");
                    ui.add(egui::Label::new(error).wrap());
                });
            }
            let composer_focused = ctx.memory(|m| m.has_focus(composer_id));
            if composer_focused && consume_plain_enter(ctx) && !busy {
                submit = true;
            }
            if composer_focused && !submit {
                handle_composer_history_keys(ctx, self.chat_for_tab_mut(tab_id), composer_id);
            }
            let composer = ui.add(
                egui::TextEdit::multiline(&mut self.chat_for_tab_mut(tab_id).input)
                    .id(composer_id)
                    .font(egui::TextStyle::Monospace)
                    .desired_rows(3)
                    .desired_width(f32::INFINITY)
                    .hint_text("Ask the agent or type !command"),
            );
            if self.chat_focus {
                composer.request_focus();
                self.chat_focus = false;
            }
            ui.horizontal_wrapped(|ui| {
                let can_send = !self.chat_for_tab(tab_id).input.trim().is_empty() && !busy;
                if ui
                    .add_enabled(can_send, egui::Button::new("Send"))
                    .clicked()
                {
                    submit = true;
                }
                if busy {
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                } else if self.chat_for_tab(tab_id).error.is_some() && ui.button("Retry").clicked()
                {
                    retry = true;
                }
                ui.weak("Enter sends · Shift+Enter newline · ↑/↓ sent messages");
            });
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ui, |ui| {
            let visuals = ui.visuals().clone();
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    ui.add_space(8.0);
                    let panel_width = ui.available_width().max(1.0);
                    let max_width = (panel_width * 0.7)
                        .max(120.0_f32.min(panel_width))
                        .min(panel_width);
                    for (index, message) in self.chat_for_tab(tab_id).messages.iter().enumerate() {
                        if message.role == Role::Tool {
                            let id = egui::Id::unique(("tool-result", index));
                            let expanded =
                                ui.memory(|m| m.data.get_temp::<bool>(id).unwrap_or(false));
                            ui.horizontal_wrapped(|ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(chat_view::tool_result_summary(
                                            &message.content,
                                        ))
                                        .monospace(),
                                    )
                                    .wrap()
                                    .selectable(true),
                                );
                                if ui.button(if expanded { "Hide" } else { "View" }).clicked() {
                                    ui.memory_mut(|m| m.data.insert_temp(id, !expanded));
                                }
                            });
                            if expanded {
                                bubble_frame(
                                    ui,
                                    visuals.widgets.noninteractive.weak_bg_fill,
                                    max_width,
                                    |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(message.content.as_str())
                                                    .monospace(),
                                            )
                                            .wrap()
                                            .selectable(true),
                                        );
                                    },
                                );
                            }
                        } else {
                            chat_bubble(ui, message, max_width, &visuals, &theme, &code_font);
                            if message.role == Role::Assistant {
                                for block in chat_view::code_blocks(&message.content) {
                                    ui.horizontal_wrapped(|ui| {
                                        if chat_view::is_single_line_command(&block)
                                            && ui.small_button("Execute").clicked()
                                        {
                                            run = Some(block.clone());
                                        }
                                        if ui.small_button("Insert into terminal").clicked() {
                                            insert = Some(block);
                                        }
                                    });
                                }
                            }
                        }
                        ui.add_space(6.0);
                    }
                    if !self.chat_for_tab(tab_id).partial.is_empty() {
                        let cursor = if blink(ui) { "▌" } else { "" };
                        let text = format!("{}{cursor}", self.chat_for_tab(tab_id).partial);
                        bubble_text(ui, &text, max_width, &visuals, &theme, &code_font);
                        ui.add_space(6.0);
                    }
                    if self.chat_for_tab(tab_id).cancelled {
                        ui.weak("(cancelled)");
                        ui.add_space(6.0);
                    }
                    if self.chat_for_tab(tab_id).messages.is_empty()
                        && self.chat_for_tab(tab_id).partial.is_empty()
                        && self.chat_for_tab(tab_id).error.is_none()
                    {
                        ui.add_space(24.0);
                        ui.vertical_centered(|ui| {
                            ui.weak(
                                "Ask about the repo or type !command to run it in the terminal.",
                            );
                        });
                    }
                });
        });

        let had_insert = insert.is_some() || run.is_some();
        if let Some(block) = run {
            if self.settings.agent_exec {
                self.run_after_policy(&block, ctx);
            } else if let Some(reason) = exec::deny_reason(&block) {
                // The denylist still applies when execute mode is off. Multi-line
                // snippets stay on the manual path; command_error is only for
                // the injected wrapper.
                self.chat_for_tab_mut(tab_id).error = Some(format!("Command blocked: {reason}"));
                ctx.request_repaint();
            } else {
                self.run_bang(&block, ctx);
            }
        } else if let Some(block) = insert {
            self.insert_command(&block, ctx);
        }
        if cancel {
            self.cancel_chat(ctx);
        }
        if retry {
            self.retry_chat(ctx);
        }
        if submit {
            self.submit_chat(ctx);
        }
        if close {
            self.close_chat(ctx);
        }
        if open_settings {
            self.open_settings(ctx);
        } else if self.tabs.chat_open()
            && !had_insert
            && !close
            && !ctx.memory(|m| m.has_focus(composer_id))
        {
            self.chat_focus = true;
        }
    }
}

fn blink(ui: &egui::Ui) -> bool {
    (ui.input(|input| input.time) * 2.0).fract() < 0.5
}

fn consume_plain_enter(ctx: &egui::Context) -> bool {
    let mut consumed = false;
    ctx.input_mut(|input| {
        let position = input.events.iter().position(|event| {
            matches!(
                event,
                egui::Event::Key {
                    key: egui::Key::Enter,
                    pressed: true,
                    modifiers,
                    ..
                } if !modifiers.shift && !modifiers.ctrl && !modifiers.command && !modifiers.alt
            )
        });
        if let Some(position) = position {
            input.events.remove(position);
            consumed = true;
        }
    });
    consumed
}

fn consume_plain_key(ctx: &egui::Context, key: egui::Key) -> bool {
    let mut consumed = false;
    ctx.input_mut(|input| {
        input.events.retain(|event| {
            let matches = matches!(
                event,
                egui::Event::Key {
                    key: pressed_key,
                    pressed: true,
                    modifiers,
                    ..
                } if *pressed_key == key && modifiers.is_none()
            );
            consumed |= matches;
            !matches
        });
    });
    consumed
}

fn handle_composer_history_keys(ctx: &egui::Context, chat: &mut ChatState, id: egui::Id) {
    let cursor = egui::TextEdit::load_state(ctx, id)
        .and_then(|state| state.cursor.char_range())
        .map(|range| range.primary.index.0)
        .unwrap_or_else(|| chat.input.chars().count());
    let line = input_cursor_line(&chat.input, cursor);
    let last_line = chat.input.chars().filter(|ch| *ch == '\n').count();
    if line == 0
        && chat
            .messages
            .iter()
            .any(|message| message.role == Role::User)
        && consume_plain_key(ctx, egui::Key::ArrowUp)
    {
        let sent = sent_messages(chat);
        let ChatState {
            input,
            composer_history,
            ..
        } = chat;
        if composer_history.previous(input, &sent) {
            set_composer_cursor_end(ctx, id, input);
        }
        return;
    }
    if line == last_line
        && chat.composer_history.is_navigating()
        && consume_plain_key(ctx, egui::Key::ArrowDown)
    {
        let sent = sent_messages(chat);
        let ChatState {
            input,
            composer_history,
            ..
        } = chat;
        if composer_history.next(input, &sent) {
            set_composer_cursor_end(ctx, id, input);
        }
    }
}

fn sent_messages(chat: &ChatState) -> Vec<String> {
    chat.messages
        .iter()
        .filter(|message| message.role == Role::User)
        .map(|message| message.content.clone())
        .collect()
}

fn input_cursor_line(input: &str, char_index: usize) -> usize {
    input
        .chars()
        .take(char_index)
        .filter(|ch| *ch == '\n')
        .count()
}

fn set_composer_cursor_end(ctx: &egui::Context, id: egui::Id, input: &str) {
    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    let cursor = egui::text::CCursor::end_of_str(input);
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::one(cursor)));
    egui::TextEdit::store_state(ctx, id, state);
}
fn user_layout(
    text: &str,
    code_font: &egui::FontId,
    color: egui::Color32,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    job.append(
        text,
        0.0,
        egui::TextFormat {
            font_id: code_font.clone(),
            color,
            ..Default::default()
        },
    );
    job
}

fn bubble_frame(
    ui: &mut egui::Ui,
    fill: egui::Color32,
    max_width: f32,
    add: impl FnOnce(&mut egui::Ui),
) {
    egui::Frame::NONE
        .fill(fill)
        .corner_radius(10.0)
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            // Account for the horizontal inner margins so the framed bubble
            // never grows wider than its requested outer width.
            ui.set_max_width((max_width - 24.0).max(1.0));
            add(ui);
        });
}

fn chat_bubble(
    ui: &mut egui::Ui,
    message: &ChatMessage,
    max_width: f32,
    visuals: &egui::Visuals,
    theme: &Theme,
    code_font: &egui::FontId,
) {
    let wrap_width = (max_width - 24.0).max(1.0);
    if message.role == Role::User {
        let mut job = user_layout(&message.content, code_font, theme.on_accent());
        job.wrap.max_width = wrap_width;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
            bubble_frame(ui, theme.accent(), max_width, |ui| {
                ui.add(egui::Label::new(job).wrap().selectable(true));
            });
        });
    } else {
        let mut job = chat_view::markdown_layout_with_font(&message.content, visuals, code_font);
        job.wrap.max_width = wrap_width;
        bubble_frame(
            ui,
            visuals.widgets.noninteractive.weak_bg_fill,
            max_width,
            |ui| {
                ui.add(egui::Label::new(job).wrap().selectable(true));
            },
        );
    }
}

fn bubble_text(
    ui: &mut egui::Ui,
    text: &str,
    max_width: f32,
    visuals: &egui::Visuals,
    _theme: &Theme,
    code_font: &egui::FontId,
) {
    let mut job = chat_view::markdown_layout_with_font(text, visuals, code_font);
    job.wrap.max_width = (max_width - 24.0).max(1.0);
    bubble_frame(
        ui,
        visuals.widgets.noninteractive.weak_bg_fill,
        max_width,
        |ui| {
            ui.add(egui::Label::new(job).wrap().selectable(true));
        },
    );
}
