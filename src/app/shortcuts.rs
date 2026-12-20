use super::agent_pane_is_active;
use super::history_palette::Ghost;
use super::keymap::{clipboard_shortcut_events, is_clipboard_paste_shortcut, read_clipboard};
use super::tools_turn::PermissionDecision;
use super::user_input_event;
use super::App;

pub(super) struct PreKey {
    pub(super) prompt: Option<(u64, bool)>,
    pub(super) ctrl_k_at_prompt: bool,
}

pub(super) struct TerminalShortcuts {
    pub(super) ghost: Option<Ghost>,
    pub(super) exit_agent: bool,
    pub(super) close_window: bool,
}

impl App {
    pub(super) fn palette_available(&self) -> bool {
        let (reply_pending, turn_pending) = self.chat().map_or((false, false), |chat| {
            (chat.rx.is_some(), chat.turn.is_some())
        });
        palette_available(
            self.crash_snapshot.is_some(),
            reply_pending,
            turn_pending,
            self.inline_agent_open,
            self.agent_conversation,
            self.settings_open,
        )
    }

    pub(super) fn capture_pre_key_prompt(&mut self, ctx: &egui::Context) -> PreKey {
        // Capture the shell prompt state only when a palette shortcut is
        // actually pressed. `pane_at_prompt` clones the terminal grid, so it
        // must not run every frame. This happens before the invalidation below
        // marks the pane busy for the same key press, so opening the palette
        // does not itself make the shell look dirty.
        let ctrl_k_pressed = ctx.input(|i| {
            i.modifiers.command
                && !i.modifiers.shift
                && !i.modifiers.alt
                && i.key_pressed(egui::Key::K)
        });
        let ctrl_shift_p_pressed =
            ctx.input(|i| i.modifiers.command && i.modifiers.shift && i.key_pressed(egui::Key::P));
        let pre_key_prompt = if ctrl_k_pressed || ctrl_shift_p_pressed {
            self.tabs.active_pane_id().map(|id| {
                let at_prompt = self.tabs.pane_at_prompt(id);
                (id, at_prompt)
            })
        } else {
            None
        };
        let ctrl_k_at_prompt =
            ctrl_k_pressed && pre_key_prompt.is_some_and(|(_, at_prompt)| at_prompt);
        PreKey {
            prompt: pre_key_prompt,
            ctrl_k_at_prompt,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_palette_shortcut(
        &mut self,
        ctx: &egui::Context,
        pre_key: &PreKey,
        search_open: bool,
        permission_pending: bool,
        pending_close: bool,
        workflow_preview_open: bool,
        ssh_picker_open: bool,
        project_env_open: bool,
        system_open: bool,
    ) {
        if !self.settings_open
            && !permission_pending
            && !pending_close
            && !workflow_preview_open
            && !ssh_picker_open
            && !project_env_open
            && !system_open
        {
            // Keep Ctrl+Shift+P as the always-on palette shortcut. Only claim
            // Ctrl+K at an empty shell prompt (or while the palette is open)
            // so readline/TUI Ctrl+K keep editing instead of opening the UI.
            // The shifted binding is checked first because consume_key ignores
            // extra Shift/Alt modifiers.
            let palette_open = self.palette.open;
            let ctrl_k_allowed = ctrl_k_shortcut_allowed(
                palette_open,
                self.palette_available(),
                pre_key.ctrl_k_at_prompt,
                self.tabs.chat_open(),
                search_open,
                self.picker.is_some() || ssh_picker_open,
                self.history.palette.open,
            );
            let typed = if ctx.input_mut(|i| {
                i.consume_key(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::P,
                )
            }) {
                Some("p")
            } else if ctrl_k_allowed
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::K))
            {
                Some("k")
            } else {
                None
            };
            if let Some(typed) = typed {
                ctx.input_mut(|input| {
                    input.events.retain(|event| {
                        !matches!(
                            event,
                            egui::Event::Text(text)
                                if text.eq_ignore_ascii_case(typed)
                        )
                    });
                });
                if self.palette.open {
                    self.palette.open = false;
                } else {
                    self.open_palette(ctx, pre_key.prompt);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_terminal_shortcuts(
        &mut self,
        ctx: &egui::Context,
        terminal_focused: bool,
        pending_exec: bool,
        permission_pending: bool,
        pending_close: bool,
        workflow_preview_open: bool,
        ssh_picker_open: bool,
        project_env_open: bool,
        system_open: bool,
    ) -> TerminalShortcuts {
        if self.pending_command_preview.is_some() {
            return TerminalShortcuts {
                ghost: None,
                exit_agent: false,
                close_window: false,
            };
        }
        let ghost = self.handle_history_keys(ctx, terminal_focused);
        let needs_clipboard = ctx.input(|input| {
            input.events.iter().any(is_clipboard_paste_shortcut)
                && !input
                    .events
                    .iter()
                    .any(|event| matches!(event, egui::Event::Paste(_)))
        });
        let clipboard_text = if needs_clipboard {
            match read_clipboard() {
                Ok(text) => Some(text),
                Err(err) => {
                    log::warn!("clipboard read failed: {err}");
                    None
                }
            }
        } else {
            None
        };
        ctx.input_mut(|input| {
            input.events = clipboard_shortcut_events(
                std::mem::take(&mut input.events),
                terminal_focused,
                clipboard_text,
            );
        });
        if terminal_focused && user_input_event(ctx) {
            if let Some(pane_id) = self.tabs.active_pane_id() {
                self.tabs.note_user_input(pane_id);
            }
        }

        // Check the shifted binding before the pane prefix: egui's consume_key
        // also matches Ctrl+D when Shift is held.
        if terminal_focused
            && ctx.input_mut(|input| {
                input.consume_key(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::D,
                )
            })
        {
            ctx.input_mut(|input| {
                input.events.retain(|event| {
                    !matches!(event, egui::Event::Text(text) if text.eq_ignore_ascii_case("d"))
                });
            });
            self.problems.toggle();
            ctx.request_repaint();
        }
        if !terminal_focused {
            self.pane_prefix = false;
        }
        if terminal_focused
            && !self.pane_prefix
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::D))
        {
            self.pane_prefix = true;
        } else if self.pane_prefix {
            self.pane_prefix = false;
            self.handle_pane_prefix(ctx);
        }

        let mut exit_agent = false;
        if (self.inline_agent_open || self.agent_conversation)
            && agent_pane_is_active(self.tabs.active_pane_id(), self.agent_pane)
            && !self.tabs.chat_open()
            && !self.settings_open
            && !self.palette.open
            && !workflow_preview_open
            && !ssh_picker_open
            && !project_env_open
            && !system_open
            && !permission_pending
            && !pending_close
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            exit_agent = true;
            if self.chat().is_some_and(|chat| {
                chat.rx.is_some()
                    || chat.turn.is_some()
                    || chat.running_exec.is_some()
                    || chat.pending_exec.is_some()
            }) {
                self.cancel_chat(ctx);
            }
            self.commit_agent_output();
            self.agent_conversation = false;
            self.inline_agent_open = false;
            self.agent_pane = None;
            ctx.request_repaint();
        }

        if terminal_focused
            && self.tabs.broadcast_active()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.tabs.set_broadcast(false);
        }

        if pending_exec {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                self.deny_pending_exec(ctx);
            }
        } else if permission_pending {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                self.resolve_permission(PermissionDecision::Deny, ctx);
            }
        } else if self.tabs.chat_open()
            && !self.settings_open
            && !self.palette.open
            && !self.history.palette.open
            && !workflow_preview_open
            && !ssh_picker_open
            && !project_env_open
            && !system_open
            && !pending_close
            && self.chat().is_some_and(|chat| {
                chat.rx.is_some() || chat.turn.is_some() || chat.running_exec.is_some()
            })
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.cancel_chat(ctx);
        } else if !self.settings_open
            && !self.palette.open
            && !self.history.palette.open
            && !workflow_preview_open
            && !ssh_picker_open
            && !project_env_open
            && !system_open
            && !pending_close
        {
            if ctx.input_mut(|i| {
                i.consume_key(
                    egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
                    egui::Key::Enter,
                )
            }) {
                self.toggle_chat(ctx);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::T)) {
                self.add_tab(ctx);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::W)) {
                if let Some(id) = self.tabs.active() {
                    if self.close_tab_and_chat(ctx, id) {
                        return TerminalShortcuts {
                            ghost,
                            exit_agent,
                            close_window: true,
                        };
                    }
                }
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Delete)) {
                if let Some(id) = self.tabs.active() {
                    if self.close_tab_and_chat(ctx, id) {
                        return TerminalShortcuts {
                            ghost,
                            exit_agent,
                            close_window: true,
                        };
                    }
                }
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::PageUp)) {
                self.tabs.select_relative(-1);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::PageDown)) {
                self.tabs.select_relative(1);
            }
        }
        TerminalShortcuts {
            ghost,
            exit_agent,
            close_window: false,
        }
    }
}

/// States that take over the keyboard and also make `open_palette` a no-op.
fn palette_available(
    crash_snapshot: bool,
    chat_reply_pending: bool,
    chat_turn_pending: bool,
    inline_agent_open: bool,
    agent_conversation: bool,
    settings_open: bool,
) -> bool {
    !crash_snapshot
        && !chat_reply_pending
        && !chat_turn_pending
        && !inline_agent_open
        && !agent_conversation
        && !settings_open
}

/// `Ctrl+K` opens the palette only when the terminal owns the keyboard and the
/// shell shows an empty prompt. The open palette always accepts the shortcut
/// so the same key can close it.
fn ctrl_k_shortcut_allowed(
    palette_open: bool,
    palette_available: bool,
    at_prompt: bool,
    chat_open: bool,
    search_open: bool,
    picker_open: bool,
    history_open: bool,
) -> bool {
    palette_open
        || (palette_available
            && at_prompt
            && !chat_open
            && !search_open
            && !picker_open
            && !history_open)
}

#[cfg(test)]
mod tests;
