use super::App;
use crate::llm::LlmClient;
use crate::notifications;
use crate::settings::{CursorStyle, Settings};
use crate::theme;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct SettingsForm {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub reveal_key: bool,
    pub theme: String,
    pub font_family: String,
    pub font_size: f32,
    pub ligatures: bool,
    pub line_height: f32,
    pub opacity: f32,
    pub cursor_style: CursorStyle,
    pub cursor_blink: bool,
    pub links_enabled: bool,
    pub editor_command: String,
    pub remember_session: bool,
    pub ssh_marker_channel: bool,
    pub history_suggestions: bool,
    pub terminal_images: bool,
    pub live_sessions: bool,
    pub command_preview: bool,
    pub palette_history: Vec<String>,
    pub include_terminal_context: bool,
    pub send_session_id: bool,
    pub selection_requires_shift: bool,
    pub show_footer: bool,
    pub notify_threshold_secs: Option<u64>,
    pub focus_on_notification_click: bool,
    pub agent_exec: bool,
    pub exec_allowlist: String,
    pub agent_sandbox: bool,
    pub agent_sandbox_network: bool,
    pub agent_sandbox_env: String,
    pub agent_max_rounds: u8,
    pub save_error: Option<String>,
}

impl SettingsForm {
    pub(super) fn from_settings(settings: &Settings) -> Self {
        Self {
            base_url: settings.base_url.clone(),
            api_key: settings.api_key.clone(),
            model: settings.model.clone(),
            reveal_key: false,
            theme: settings.theme.clone(),
            font_family: settings.font_family.clone(),
            font_size: settings.font_size,
            ligatures: settings.ligatures,
            line_height: settings.line_height,
            opacity: settings.opacity,
            cursor_style: settings.cursor_style,
            cursor_blink: settings.cursor_blink,
            links_enabled: settings.links_enabled,
            editor_command: settings.editor_command.clone(),
            remember_session: settings.remember_session,
            ssh_marker_channel: settings.ssh_marker_channel,
            history_suggestions: settings.history_suggestions,
            terminal_images: settings.terminal_images,
            live_sessions: settings.live_sessions,
            command_preview: settings.command_preview,
            palette_history: settings.palette_history.clone(),
            include_terminal_context: settings.include_terminal_context,
            send_session_id: settings.send_session_id,
            selection_requires_shift: settings.selection_requires_shift,
            show_footer: settings.show_footer,
            notify_threshold_secs: settings.notify_threshold_secs,
            focus_on_notification_click: settings.focus_on_notification_click,
            agent_exec: settings.agent_exec,
            exec_allowlist: settings.exec_allowlist.join("\n"),
            agent_sandbox: settings.agent_sandbox,
            agent_sandbox_network: settings.agent_sandbox_network,
            agent_sandbox_env: settings.agent_sandbox_env.join("\n"),
            // Normalize persisted values so the combo box matches the rounds
            // actually used by max_tool_rounds().
            agent_max_rounds: match settings.agent_max_rounds {
                4 | 16 => settings.agent_max_rounds,
                _ => 8,
            },
            save_error: None,
        }
    }

    fn validate(&self) -> Result<(), &'static str> {
        if self.base_url.trim().is_empty() {
            Err("base_url required")
        } else {
            Ok(())
        }
    }

    fn to_settings(&self) -> Settings {
        Settings {
            base_url: self.base_url.trim().to_owned(),
            api_key: self.api_key.clone(),
            model: self.model.trim().to_owned(),
            include_terminal_context: self.include_terminal_context,
            send_session_id: self.send_session_id,
            selection_requires_shift: self.selection_requires_shift,
            show_footer: self.show_footer,
            notify_threshold_secs: self.notify_threshold_secs,
            focus_on_notification_click: self.focus_on_notification_click,
            theme: self.theme.clone(),
            font_family: self.font_family.clone(),
            font_size: self.font_size,
            ligatures: self.ligatures,
            line_height: self.line_height,
            opacity: self.opacity,
            cursor_style: self.cursor_style,
            cursor_blink: self.cursor_blink,
            links_enabled: self.links_enabled,
            editor_command: self.editor_command.clone(),
            remember_session: self.remember_session,
            ssh_marker_channel: self.ssh_marker_channel,
            history_suggestions: self.history_suggestions,
            terminal_images: self.terminal_images,
            live_sessions: self.live_sessions,
            command_preview: self.command_preview,
            palette_history: self.palette_history.clone(),
            agent_exec: self.agent_exec,
            exec_allowlist: self
                .exec_allowlist
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect(),
            agent_sandbox: self.agent_sandbox,
            agent_sandbox_network: self.agent_sandbox_network,
            agent_sandbox_env: self
                .agent_sandbox_env
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect(),
            agent_max_rounds: self.agent_max_rounds,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsAction {
    None,
    Save,
    Cancel,
    Refresh,
}

fn settings_window<R, F>(
    ctx: &egui::Context,
    open: &mut bool,
    add_body: impl FnOnce(&mut egui::Ui) -> R,
    add_footer: impl FnOnce(&mut egui::Ui) -> F,
) -> Option<egui::InnerResponse<Option<(R, F)>>> {
    super::viewport::fit_window(
        egui::Window::new("Settings").resizable(true),
        ctx,
        [560.0, 680.0],
        [16.0, 16.0],
    )
    .open(open)
    .show(ctx, |ui| {
        let footer = egui::Panel::bottom("settings-footer")
            .frame(egui::Frame::NONE)
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.add_space(4.0);
                ui.separator();
                let result = add_footer(ui);
                ui.add_space(2.0);
                result
            })
            .inner;
        let body = egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, add_body)
                    .inner
            })
            .inner;
        (body, footer)
    })
}

impl App {
    pub(super) fn open_settings(&mut self, ctx: &egui::Context) {
        self.picker = None;
        self.ssh_picker = None;
        self.palette.open = false;
        self.history.palette.open = false;
        if self.settings_snapshot.is_none() {
            self.settings_snapshot = Some(self.settings.clone());
        }
        self.themes = theme::load_all();
        self.settings_form = SettingsForm::from_settings(&self.settings);
        self.settings_open = true;
        self.load_models(ctx);
    }

    fn load_models(&mut self, ctx: &egui::Context) {
        self.cancel_model_load();
        let mut client = LlmClient {
            base_url: self.settings_form.base_url.clone(),
            api_key: self.settings_form.api_key.clone(),
            session_id: None,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        self.model_rx = Some(rx);
        self.model_list = None;
        self.model_error = None;
        self.models_loading = true;
        let submit = self.jobs.submit(move |cancel| {
            client.cancel = cancel.clone();
            if cancel.load(Ordering::SeqCst) {
                return;
            }
            let result = client.models();
            // A superseded discovery request must not deliver a stale list.
            if cancel.load(Ordering::SeqCst) {
                return;
            }
            let _ = tx.send(result);
        });
        match submit {
            Ok(handle) => self.model_cancel = Some(handle.flag()),
            Err(err) => {
                log::warn!("model discovery not queued: {err}");
                self.model_rx = None;
                self.model_cancel = None;
                self.models_loading = false;
                self.model_error = Some(err.to_string());
            }
        }
        ctx.request_repaint();
    }

    fn cancel_model_load(&mut self) {
        if let Some(cancel) = self.model_cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        self.model_rx = None;
        self.models_loading = false;
    }

    fn poll_models(&mut self, ctx: &egui::Context) {
        let mut results = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = self.model_rx.as_ref() {
            loop {
                match rx.try_recv() {
                    Ok(result) => results.push(result),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if !results.is_empty() || disconnected {
            self.model_rx = None;
            self.model_cancel = None;
            self.models_loading = false;
        }
        for result in results {
            match result {
                Ok(models) => {
                    self.model_list = Some(models);
                    self.model_error = None;
                }
                Err(err) => {
                    self.model_error = Some(err);
                    self.model_list = None;
                }
            }
            ctx.request_repaint();
        }
    }

    fn cancel_settings(&mut self) {
        self.cancel_model_load();
        if let Some(saved) = self.settings_snapshot.take() {
            self.settings = saved.clone();
            self.settings_form = SettingsForm::from_settings(&saved);
        }
        self.history.set_enabled(self.settings.history_suggestions);
        self.settings_open = false;
    }

    pub(super) fn show_settings(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.cancel_settings();
            return;
        }
        self.poll_models(ctx);

        let mut form = self.settings_form.clone();
        let mut clear_session = false;
        let mut body_action = SettingsAction::None;
        let mut footer_action = SettingsAction::None;
        let save_error = form.save_error.clone().unwrap_or_default();
        let models = self.model_list.clone();
        let loading = self.models_loading;
        let model_error = self.model_error.clone();
        let themes = self.themes.clone();
        let font_families = self.fonts.families().to_vec();
        let warn = self.theme.warn();
        let del = self.theme.del();

        let _ = settings_window(
            ctx,
            &mut self.settings_open,
            |ui| {
                ui.label("Base URL");
                ui.text_edit_singleline(&mut form.base_url);

                ui.horizontal(|ui| {
                    ui.label("API key");
                    let eye = if form.reveal_key { "🙈" } else { "👁" };
                    if ui
                        .button(eye)
                        .on_hover_text("Show or hide the API key")
                        .clicked()
                    {
                        form.reveal_key = !form.reveal_key;
                    }
                });
                egui::TextEdit::singleline(&mut form.api_key)
                    .password(!form.reveal_key)
                    .show(ui);

                ui.horizontal(|ui| {
                    ui.label("Model");
                    if ui
                        .small_button("↻")
                        .on_hover_text("Reload models")
                        .clicked()
                    {
                        body_action = SettingsAction::Refresh;
                    }
                });
                let selected = if form.model.is_empty() {
                    "manual".to_owned()
                } else {
                    form.model.clone()
                };
                egui::ComboBox::from_id_salt("llm-model")
                    .selected_text(selected)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(form.model.is_empty(), "manual")
                            .clicked()
                        {
                            form.model.clear();
                        }
                        if let Some(list) = &models {
                            for model in list {
                                if ui.selectable_label(form.model == *model, model).clicked() {
                                    form.model = model.clone();
                                }
                            }
                        }
                    });
                ui.text_edit_singleline(&mut form.model);
                if loading {
                    ui.weak("Loading models…");
                }
                if let Some(err) = &model_error {
                    ui.colored_label(warn, "No models available")
                        .on_hover_text(err);
                    if ui.small_button("Retry").clicked() {
                        body_action = SettingsAction::Refresh;
                    }
                }

                ui.checkbox(
                    &mut form.include_terminal_context,
                    "Include terminal context",
                );
                ui.weak("Includes the selection and latest lines. May contain secrets.");
                ui.checkbox(
                    &mut form.send_session_id,
                    "Include session ID in chat requests",
                );
                ui.weak("Sends a random per-session identifier. No user data, and never logged.");
                ui.checkbox(
                    &mut form.selection_requires_shift,
                    "Selection requires Shift",
                )
                    .on_hover_text(
                        "Drag with Shift to select. Plain drag goes to apps that capture the mouse (opencode, Herdr).",
                    );
                ui.checkbox(&mut form.agent_exec, "Agent execute mode")
                    .on_hover_text(
                        "Let the assistant propose one shell command at a time. Every command still needs approval unless it is in the allowlist.",
                    );
                ui.weak("Off by default. Commands run in an isolated ephemeral PTY; the denylist is always enforced.");
                ui.label("Command allowlist (one per line)");
                ui.add(
                    egui::TextEdit::multiline(&mut form.exec_allowlist)
                        .desired_rows(4)
                        .desired_width(f32::INFINITY)
                        .hint_text("ls\nmake test"),
                );
                ui.checkbox(&mut form.agent_sandbox, "Require kernel sandbox (Linux)")
                    .on_hover_text(
                        "Run agent commands inside Bubblewrap. Writes are limited to the active tab directory; home is hidden, the environment is cleared, and network is blocked unless allowed below. If Bubblewrap is unavailable the command does not run.",
                    );
                ui.weak(
                    "Uses bwrap from PATH. Unsupported on non-Linux hosts; required commands then fail closed.",
                );
                ui.add_enabled_ui(form.agent_sandbox, |ui| {
                    ui.checkbox(
                        &mut form.agent_sandbox_network,
                        "Allow network in the agent sandbox",
                    )
                    .on_hover_text(
                        "Off by default. Enabling this shares the host network namespace.",
                    );
                    ui.label("Sandbox environment passthrough (one name per line)");
                    ui.add(
                        egui::TextEdit::multiline(&mut form.agent_sandbox_env)
                            .desired_rows(2)
                            .desired_width(f32::INFINITY)
                            .hint_text("CARGO_HOME"),
                    );
                    ui.weak("Names that look like secrets or shell/loader hooks are ignored.");
                });
                ui.horizontal(|ui| {
                    ui.label("Max tool rounds");
                    egui::ComboBox::from_id_salt("agent-max-rounds")
                        .selected_text(form.agent_max_rounds.to_string())
                        .show_ui(ui, |ui| {
                            for rounds in [4u8, 8, 16] {
                                if ui
                                    .selectable_label(
                                        form.agent_max_rounds == rounds,
                                        rounds.to_string(),
                                    )
                                    .clicked()
                                {
                                    form.agent_max_rounds = rounds;
                                }
                            }
                        });
                });
                ui.checkbox(&mut form.show_footer, "Show session footer")
                    .on_hover_text(
                        "Shows directory, shell, tab, CPU/RAM, model and clock at the bottom.",
                    );
                ui.horizontal(|ui| {
                    ui.label("Notify on long tasks");
                    let selected = notifications::threshold_label(form.notify_threshold_secs);
                    egui::ComboBox::from_id_salt("notify-threshold")
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            for &(value, label) in notifications::THRESHOLD_CHOICES {
                                if ui
                                    .selectable_label(form.notify_threshold_secs == value, label)
                                    .clicked()
                                {
                                    form.notify_threshold_secs = value;
                                }
                            }
                        });
                });

                ui.weak(notifications::settings_note_for_current_platform());
                if notifications::DESKTOP_NOTIFICATIONS_SUPPORTED {
                    ui.checkbox(
                        &mut form.focus_on_notification_click,
                        "Focus terminal on notification click",
                    );
                } else {
                    ui.add_enabled(
                        false,
                        egui::Checkbox::new(
                            &mut form.focus_on_notification_click,
                            "Focus terminal on notification click",
                        ),
                    )
                    .on_disabled_hover_text("Desktop notifications are Linux-only on this build.");
                }

                ui.checkbox(&mut form.history_suggestions, "Local history suggestions")
                    .on_hover_text(
                        "Shows ghost text from the shell history file and opens fuzzy history search with Ctrl+R.",
                    );
                ui.weak(
                    "Reads zsh, bash or fish history locally. Never sent to the assistant unless you type !question.",
                );
                ui.checkbox(&mut form.command_preview, "Preview risky shell commands")
                    .on_hover_text(
                        "Before running rm, find -delete, git checkout/switch or git restore, show the exact targets and require confirmation.",
                    );
                ui.weak(
                    "Off by default. Advisory only; ambiguous expansion, quoting and dynamic shell input are refused instead of guessed.",
                );

                ui.checkbox(
                    &mut form.terminal_images,
                    "Kitty terminal images (experimental)",
                )
                .on_hover_text(
                    "Opt in to the Kitty graphics protocol for images and plots in terminal panes. Direct PNG/RGBA/RGB data is decoded with strict dimension and memory limits.",
                );
                ui.weak(
                    "Off by default. Only direct Kitty data is accepted; Sixel, file paths, animations and frames are rejected.",
                );

                ui.separator();
                ui.label("Session");
                ui.checkbox(&mut form.remember_session, "Remember session")
                    .on_hover_text(
                        "Autosaves tabs, panes and directories every 10 seconds and on exit. Command history is never saved.",
                    );
                ui.add_enabled(
                    form.remember_session,
                    egui::Checkbox::new(&mut form.live_sessions, "Live tmux sessions"),
                )
                    .on_hover_text(
                        "Runs local panes in a private tmux server so running processes survive restart and reattach when detached. Requires Remember session.",
                    );
                ui.weak(
                    "Off by default. Requires Remember session so persisted layouts can reattach; uses a per-user socket and repterm-owned session names.",
                );
                if ui
                    .button("Clear session")
                    .on_hover_text("Deletes all saved workspaces.")
                    .clicked()
                {
                    clear_session = true;
                }

                ui.separator();
                ui.label("SSH");
                ui.checkbox(
                    &mut form.ssh_marker_channel,
                    "Remote command markers for SSH tabs",
                )
                .on_hover_text(
                    "Opt-in command blocks, task state and directory tracking over the SSH PTY. Requires bash, zsh or fish on the remote host.",
                );
                ui.weak(
                    "Off by default. Authentication stays in your SSH config; repterm never stores passwords or private keys.",
                );

                ui.separator();
                ui.label("Clickable links");
                ui.checkbox(&mut form.links_enabled, "Enable Ctrl/Cmd+Click links")
                    .on_hover_text(
                        "Linkifies file:line locations, URLs and #issue references in scrollback. Hover shows the target.",
                    );
                ui.horizontal(|ui| {
                    ui.label("Editor command");
                    ui.text_edit_singleline(&mut form.editor_command)
                        .on_hover_text(
                            "Use {file}, {line} and {col}. Example: code --goto {file}:{line}:{col}. Empty uses $VISUAL/$EDITOR.",
                        );
                });
                ui.weak("Empty uses $VISUAL/$EDITOR, then code --goto, then the desktop opener.");

                ui.separator();
                ui.label("Appearance");
                ui.horizontal(|ui| {
                    ui.label("Theme");
                    egui::ComboBox::from_id_salt("theme")
                        .selected_text(&form.theme)
                        .show_ui(ui, |ui| {
                            for theme in &themes {
                                if ui
                                    .selectable_label(form.theme == theme.name, &theme.name)
                                    .clicked()
                                {
                                    form.theme = theme.name.clone();
                                }
                            }
                        });
                });
                ui.horizontal(|ui| {
                    ui.label("Font");
                    let selected = if form.font_family.is_empty() {
                        "System monospace"
                    } else {
                        form.font_family.as_str()
                    };
                    egui::ComboBox::from_id_salt("font-family")
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_label(form.font_family.is_empty(), "System monospace")
                                .clicked()
                            {
                                form.font_family.clear();
                            }
                            for family in &font_families {
                                if ui
                                    .selectable_label(form.font_family == *family, family)
                                    .clicked()
                                {
                                    form.font_family = family.clone();
                                }
                            }
                        });
                });
                ui.add(
                    egui::Slider::new(&mut form.font_size, 8.0..=32.0)
                        .step_by(0.5)
                        .text("Font size"),
                );
                ui.add(
                    egui::Slider::new(&mut form.line_height, 0.8..=2.0)
                        .step_by(0.05)
                        .text("Line height"),
                );
                ui.add(
                    egui::Slider::new(&mut form.opacity, 0.2..=1.0)
                        .step_by(0.05)
                        .text("Opacity"),
                );
                ui.checkbox(&mut form.ligatures, "Enable ligatures");
                ui.horizontal(|ui| {
                    ui.label("Cursor");
                    egui::ComboBox::from_id_salt("cursor-style")
                        .selected_text(form.cursor_style.label())
                        .show_ui(ui, |ui| {
                            for style in CursorStyle::all() {
                                if ui
                                    .selectable_label(form.cursor_style == style, style.label())
                                    .clicked()
                                {
                                    form.cursor_style = style;
                                }
                            }
                        });
                    ui.checkbox(&mut form.cursor_blink, "Blink");
                });

                ui.separator();
                ui.label("Preview");
                let preview = theme::find(&themes, &form.theme);
                let code_font = egui::FontId::monospace(form.font_size);
                egui::Frame::NONE
                    .fill(theme::with_alpha(preview.background(), form.opacity))
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new("$ echo \"theme preview\"")
                                .font(code_font)
                                .color(preview.foreground()),
                        );
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(" +12 ")
                                    .monospace()
                                    .color(preview.add()),
                            );
                            ui.label(egui::RichText::new(" -3 ").monospace().color(preview.del()));
                            ui.label(
                                egui::RichText::new(" warning ")
                                    .monospace()
                                    .color(preview.warn()),
                            );
                        });
                    });
            },
            |ui| {
                if !save_error.is_empty() {
                    ui.colored_label(del, &save_error);
                }
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        footer_action = SettingsAction::Save;
                    }
                    if ui.button("Cancel").clicked() {
                        footer_action = SettingsAction::Cancel;
                    }
                });
            },
        );
        let action = if footer_action == SettingsAction::None {
            body_action
        } else {
            footer_action
        };

        self.settings_form = form;
        self.settings_form.save_error = if save_error.is_empty() {
            None
        } else {
            Some(save_error)
        };
        if clear_session {
            // Release our lock, but keep the lock file itself so other
            // instances retain a stable inode to lock.
            self.instance_lock = None;
            match crate::persistence::clear() {
                Ok(()) => {
                    self.tabs.close_all_live_sessions();
                    // Only sweep workspaces this instance can lock; another
                    // live repterm instance may still be attached to the rest.
                    for (name, workspace) in &self.session.workspaces {
                        if name == &self.workspace
                            || crate::persistence::workspace_is_unlocked(name)
                        {
                            crate::tabs::kill_live_sessions_in_workspace(workspace);
                        }
                    }
                    if let Some(snapshot) = self.crash_snapshot.as_ref() {
                        for (name, workspace) in &snapshot.workspaces {
                            if name == &self.workspace
                                || crate::persistence::workspace_is_unlocked(name)
                            {
                                crate::tabs::kill_live_sessions_in_workspace(workspace);
                            }
                        }
                    }
                    self.session = crate::persistence::SessionState::default();
                    self.session.active_workspace = self.workspace.clone();
                    self.crash_snapshot = None;
                    self.restore_failed = false;
                    self.session_warning = None;
                    self.last_autosave = Some(std::time::Instant::now());
                    // Persist the opt-out immediately; Cancel must not
                    // re-enable autosave and recreate the file we just deleted.
                    self.settings_form.remember_session = false;
                    self.settings.remember_session = false;
                    if let Some(saved) = self.settings_snapshot.as_mut() {
                        saved.remember_session = false;
                    }
                    let mut to_save = self
                        .settings_snapshot
                        .clone()
                        .unwrap_or_else(|| self.settings.clone());
                    to_save.remember_session = false;
                    if let Err(err) = to_save.save() {
                        self.settings_form.save_error = Some(err.to_string());
                    }
                }
                Err(err) => self.settings_form.save_error = Some(err.to_string()),
            }
        }

        self.settings = self.settings_form.to_settings();
        self.history.set_enabled(self.settings.history_suggestions);
        self.tabs
            .set_live_sessions(self.settings.live_sessions && self.settings.remember_session);

        match action {
            SettingsAction::Refresh => self.load_models(ctx),
            SettingsAction::Cancel => self.cancel_settings(),
            SettingsAction::Save => match self.settings_form.validate() {
                Err(message) => self.settings_form.save_error = Some(message.to_owned()),
                Ok(()) => match self.settings.save() {
                    Ok(()) => {
                        let was_enabled = self
                            .settings_snapshot
                            .as_ref()
                            .is_some_and(|saved| saved.remember_session);
                        if was_enabled && !self.settings.remember_session {
                            self.write_session(true);
                            self.crash_snapshot = None;
                            self.restore_failed = false;
                            self.instance_lock = None;
                        }
                        self.settings_snapshot = None;
                        self.settings_open = false;
                        self.cancel_model_load();
                        self.settings_form.save_error = None;
                        // Existing panes keep running without prompt hooks; writing
                        // the hook setup to their PTY could corrupt a foreground
                        // process's stdin. New tabs get hooks at spawn instead.
                    }
                    Err(err) => self.settings_form.save_error = Some(err.to_string()),
                },
            },
            SettingsAction::None => {}
        }

        if !self.settings_open && action != SettingsAction::Save {
            self.cancel_settings();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SettingsForm;
    use crate::settings::CursorStyle;
    #[test]
    fn settings_form_requires_base_url_and_keeps_other_fields() {
        let mut form = SettingsForm {
            base_url: "".into(),
            api_key: "k".into(),
            model: "m".into(),
            reveal_key: false,
            theme: "Dark".into(),
            font_family: String::new(),
            font_size: 14.0,
            ligatures: false,
            line_height: 1.0,
            opacity: 1.0,
            cursor_style: CursorStyle::Block,
            cursor_blink: true,
            links_enabled: true,
            editor_command: String::new(),
            remember_session: true,
            ssh_marker_channel: true,
            history_suggestions: false,
            terminal_images: true,
            live_sessions: true,
            command_preview: true,
            palette_history: vec!["command.new-tab".into()],
            include_terminal_context: false,
            send_session_id: true,
            selection_requires_shift: true,
            show_footer: false,
            notify_threshold_secs: None,
            focus_on_notification_click: false,
            agent_exec: true,
            exec_allowlist: "ls\nmake test\n".into(),
            agent_sandbox: true,
            agent_sandbox_network: true,
            agent_sandbox_env: "CARGO_HOME\n".into(),
            agent_max_rounds: 16,
            save_error: None,
        };
        assert_eq!(form.validate(), Err("base_url required"));
        form.base_url = "http://localhost:4000/v1".into();
        assert_eq!(form.validate(), Ok(()));
        let settings = form.to_settings();
        assert_eq!(settings.api_key, "k");
        assert_eq!(settings.model, "m");
        assert!(settings.agent_exec);
        assert!(settings.agent_sandbox);
        assert!(settings.agent_sandbox_network);
        assert_eq!(settings.agent_sandbox_env, vec!["CARGO_HOME".to_owned()]);
        assert_eq!(settings.agent_max_rounds, 16);
        assert!(!settings.history_suggestions);
        assert!(settings.terminal_images);
        assert!(settings.live_sessions);
        assert!(settings.command_preview);
        assert_eq!(settings.palette_history, vec!["command.new-tab".to_owned()]);
        assert!(!settings.include_terminal_context);
        assert!(settings.send_session_id);
        assert!(settings.selection_requires_shift);
        assert!(!settings.show_footer);
        assert_eq!(settings.notify_threshold_secs, None);
        assert!(!settings.focus_on_notification_click);
        assert_eq!(
            settings.exec_allowlist,
            vec!["ls".to_owned(), "make test".to_owned()]
        );
    }

    #[test]
    fn settings_form_round_trips_form_only_fields() {
        let settings = crate::settings::Settings {
            include_terminal_context: false,
            send_session_id: true,
            selection_requires_shift: true,
            show_footer: false,
            notify_threshold_secs: Some(30),
            focus_on_notification_click: false,
            ..Default::default()
        };
        let mut form = SettingsForm::from_settings(&settings);
        assert_eq!(form.save_error, None);
        assert!(!form.include_terminal_context);
        assert!(form.send_session_id);
        assert!(form.selection_requires_shift);
        assert!(!form.show_footer);
        assert_eq!(form.notify_threshold_secs, Some(30));
        assert!(!form.focus_on_notification_click);

        form.include_terminal_context = true;
        form.send_session_id = false;
        form.selection_requires_shift = false;
        form.show_footer = true;
        form.notify_threshold_secs = None;
        form.focus_on_notification_click = true;
        form.save_error = Some("not persisted".into());

        let updated = form.to_settings();
        assert!(updated.include_terminal_context);
        assert!(!updated.send_session_id);
        assert!(!updated.selection_requires_shift);
        assert!(updated.show_footer);
        assert_eq!(updated.notify_threshold_secs, None);
        assert!(updated.focus_on_notification_click);
        assert_eq!(SettingsForm::from_settings(&updated).save_error, None);
    }

    #[test]
    fn settings_form_normalizes_unknown_round_values() {
        for (raw, expected) in [(4, 4), (8, 8), (16, 16), (5, 8), (0, 8)] {
            let settings = crate::settings::Settings {
                agent_max_rounds: raw,
                ..Default::default()
            };
            assert_eq!(
                SettingsForm::from_settings(&settings).agent_max_rounds,
                expected
            );
        }
    }

    #[test]
    fn settings_window_fits_small_viewport_and_keeps_footer_inside() {
        let ctx = egui::Context::default();
        let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320.0, 240.0));
        let mut open = true;
        let mut window_rect = None;
        let mut footer_rect = None;

        for _ in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(viewport),
                ..Default::default()
            };
            let output = ctx.run_pass(input, |ctx| {
                let output = super::settings_window(
                    ctx,
                    &mut open,
                    |ui| {
                        for row in 0..80 {
                            ui.label(format!("Setting {row}"));
                        }
                    },
                    |ui| {
                        footer_rect = Some(ui.button("Save").rect);
                    },
                );
                let output = output.expect("settings window stays visible");
                window_rect = Some(output.response.rect);
            });
            output.drop_without_applying_deltas();
        }

        let window = window_rect.expect("window rect was recorded");
        let footer = footer_rect.expect("footer rect was recorded");
        assert!(
            viewport.contains_rect(window),
            "window {window:?} must fit inside viewport {viewport:?}"
        );
        assert!(
            window.contains_rect(footer),
            "footer button {footer:?} must stay inside window {window:?}"
        );
        assert!(
            window.height() <= viewport.height() - 16.0 + 0.5,
            "window height {} must respect the viewport margin",
            window.height()
        );
    }
}
