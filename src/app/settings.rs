use super::App;
use crate::llm::LlmClient;
use crate::notifications;
use crate::settings::{CursorStyle, Settings};
use crate::theme;
use std::sync::atomic::AtomicBool;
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
    pub history_suggestions: bool,
    pub palette_history: Vec<String>,
    pub agent_exec: bool,
    pub exec_allowlist: String,
    pub agent_max_rounds: u8,
    pub input_cost_per_million: f64,
    pub output_cost_per_million: f64,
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
            history_suggestions: settings.history_suggestions,
            palette_history: settings.palette_history.clone(),
            agent_exec: settings.agent_exec,
            exec_allowlist: settings.exec_allowlist.join("\n"),
            agent_max_rounds: settings.agent_max_rounds,
            input_cost_per_million: settings.input_cost_per_million,
            output_cost_per_million: settings.output_cost_per_million,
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
            include_terminal_context: true,
            send_session_id: false,
            selection_requires_shift: false,
            show_footer: true,
            notify_threshold_secs: Some(notifications::DEFAULT_THRESHOLD_SECS),
            focus_on_notification_click: true,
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
            history_suggestions: self.history_suggestions,
            palette_history: self.palette_history.clone(),
            agent_exec: self.agent_exec,
            exec_allowlist: self
                .exec_allowlist
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect(),
            agent_max_rounds: self.agent_max_rounds,
            input_cost_per_million: self.input_cost_per_million,
            output_cost_per_million: self.output_cost_per_million,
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

impl App {
    pub(super) fn open_settings(&mut self, ctx: &egui::Context) {
        self.picker = None;
        self.palette.open = false;
        self.history.palette.open = false;
        if self.settings_snapshot.is_none() {
            self.settings_snapshot = Some(self.settings.clone());
        }
        self.themes = theme::load_all();
        self.settings_form = SettingsForm::from_settings(&self.settings);
        self.settings_include_terminal = self.settings.include_terminal_context;
        self.settings_send_session_id = self.settings.send_session_id;
        self.settings_selection_shift = self.settings.selection_requires_shift;
        self.settings_show_footer = self.settings.show_footer;
        self.settings_notify_threshold = self.settings.notify_threshold_secs;
        self.settings_focus_on_click = self.settings.focus_on_notification_click;
        self.settings_save_error = None;
        self.settings_open = true;
        self.load_models(ctx);
    }

    fn load_models(&mut self, ctx: &egui::Context) {
        let client = LlmClient {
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
        std::thread::spawn(move || {
            let _ = tx.send(client.models());
        });
        ctx.request_repaint();
    }

    fn poll_models(&mut self, ctx: &egui::Context) {
        let results: Vec<_> = self
            .model_rx
            .as_ref()
            .map(|rx| {
                let mut pending = Vec::new();
                while let Ok(result) = rx.try_recv() {
                    pending.push(result);
                }
                pending
            })
            .unwrap_or_default();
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
            self.models_loading = false;
            ctx.request_repaint();
        }
    }

    fn cancel_settings(&mut self) {
        if let Some(saved) = self.settings_snapshot.take() {
            self.settings = saved.clone();
            self.settings_form = SettingsForm::from_settings(&saved);
            self.settings_include_terminal = saved.include_terminal_context;
            self.settings_send_session_id = saved.send_session_id;
            self.settings_selection_shift = saved.selection_requires_shift;
            self.settings_show_footer = saved.show_footer;
            self.settings_save_error = None;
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
        let mut include = self.settings_include_terminal;
        let mut send_session_id = self.settings_send_session_id;
        let mut selection_shift = self.settings_selection_shift;
        let mut show_footer = self.settings_show_footer;
        let mut notify_threshold = self.settings_notify_threshold;
        let mut focus_on_click = self.settings_focus_on_click;
        let mut clear_session = false;
        let mut action = SettingsAction::None;
        let save_error = self.settings_save_error.clone().unwrap_or_default();
        let models = self.model_list.clone();
        let loading = self.models_loading;
        let model_error = self.model_error.clone();
        let themes = self.themes.clone();
        let font_families = self.fonts.families().to_vec();
        let warn = self.theme.warn();
        let del = self.theme.del();

        egui::Window::new("Settings")
            .resizable(true)
            .default_size(egui::vec2(560.0, 680.0))
            .open(&mut self.settings_open)
            .show(ctx, |ui| {
                ui.label("Base URL");
                ui.text_edit_singleline(&mut form.base_url);

                ui.horizontal(|ui| {
                    ui.label("API key");
                    let eye = if form.reveal_key { "🙈" } else { "👁" };
                    if ui
                        .button(eye)
                        .on_hover_text("Mostrar u ocultar la clave")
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
                        action = SettingsAction::Refresh;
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
                    ui.colored_label(warn, "No models available").on_hover_text(err);
                    if ui.small_button("Retry").clicked() {
                        action = SettingsAction::Refresh;
                    }
                }

                ui.checkbox(&mut include, "Include terminal context");
                ui.weak("Includes the selection and latest lines. May contain secrets.");
                ui.checkbox(
                    &mut send_session_id,
                    "Include session ID in chat requests",
                );
                ui.weak(
                    "Sends a random per-session identifier. No user data, and never logged.",
                );
                ui.checkbox(&mut selection_shift, "Selection requires Shift")
                    .on_hover_text(
                        "Drag with Shift to select. Plain drag goes to apps that capture the mouse (opencode, Herdr).",
                    );
                ui.checkbox(&mut form.agent_exec, "Agent execute mode")
                    .on_hover_text(
                        "Let the assistant propose one shell command at a time. Every command still needs approval unless it is in the allowlist.",
                    );
                ui.weak("Off by default. Commands run in the visible tab PTY; the denylist is always enforced.");
                ui.label("Command allowlist (one per line)");
                ui.add(
                    egui::TextEdit::multiline(&mut form.exec_allowlist)
                        .desired_rows(4)
                        .desired_width(f32::INFINITY)
                        .hint_text("ls\nmake test"),
                );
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
                ui.horizontal(|ui| {
                    ui.label("Input $/1M tokens");
                    ui.add(
                        egui::DragValue::new(&mut form.input_cost_per_million)
                            .range(0.0..=10_000.0)
                            .speed(0.01)
                            .fixed_decimals(4),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("Output $/1M tokens");
                    ui.add(
                        egui::DragValue::new(&mut form.output_cost_per_million)
                            .range(0.0..=10_000.0)
                            .speed(0.01)
                            .fixed_decimals(4),
                    );
                });
                ui.weak("Token counts are estimated from the request and reply; cost uses these prices.");
                ui.checkbox(&mut show_footer, "Show session footer")
                    .on_hover_text("Shows directory, shell, tab, CPU/RAM, model and clock at the bottom.");
                ui.horizontal(|ui| {
                    ui.label("Notify on long tasks");
                    let selected = notifications::threshold_label(notify_threshold);
                    egui::ComboBox::from_id_salt("notify-threshold")
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            for &(value, label) in notifications::THRESHOLD_CHOICES {
                                if ui
                                    .selectable_label(notify_threshold == value, label)
                                    .clicked()
                                {
                                    notify_threshold = value;
                                }
                            }
                        });
                });

                ui.weak("Desktop notifications and tab badges for commands that finish in the background.");
                ui.checkbox(&mut focus_on_click, "Focus terminal on notification click");

                ui.checkbox(&mut form.history_suggestions, "Local history suggestions")
                    .on_hover_text(
                        "Shows ghost text from the shell history file and opens fuzzy history search with Ctrl+R.",
                    );
                ui.weak(
                    "Reads zsh, bash or fish history locally. Never sent to the assistant unless you type !question.",
                );

                ui.separator();
                ui.label("Session");
                ui.checkbox(&mut form.remember_session, "Remember session")
                    .on_hover_text(
                        "Autosaves tabs, panes and directories every 10 seconds and on exit. Command history is never saved.",
                    );
                if ui
                    .button("Clear session")
                    .on_hover_text("Deletes all saved workspaces.")
                    .clicked()
                {
                    clear_session = true;
                }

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
                            ui.label(
                                egui::RichText::new(" -3 ")
                                    .monospace()
                                    .color(preview.del()),
                            );
                            ui.label(
                                egui::RichText::new(" warning ")
                                    .monospace()
                                    .color(preview.warn()),
                            );
                        });
                    });

                if !save_error.is_empty() {
                    ui.colored_label(del, &save_error);
                }
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        action = SettingsAction::Save;
                    }
                    if ui.button("Cancel").clicked() {
                        action = SettingsAction::Cancel;
                    }
                });
            });

        self.settings_form = form;
        self.settings_include_terminal = include;
        self.settings_send_session_id = send_session_id;
        self.settings_selection_shift = selection_shift;
        self.settings_show_footer = show_footer;
        self.settings_notify_threshold = notify_threshold;
        self.settings_focus_on_click = focus_on_click;
        self.settings_save_error = if save_error.is_empty() {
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
                    self.session = crate::persistence::SessionState::default();
                    self.session.active_workspace = self.workspace.clone();
                    self.crash_snapshot = None;
                    self.restore_failed = false;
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
                        self.settings_save_error = Some(err.to_string());
                    }
                }
                Err(err) => self.settings_save_error = Some(err.to_string()),
            }
        }

        let mut preview = self.settings_form.to_settings();
        preview.include_terminal_context = self.settings_include_terminal;
        preview.send_session_id = self.settings_send_session_id;
        preview.selection_requires_shift = self.settings_selection_shift;
        preview.show_footer = self.settings_show_footer;
        preview.notify_threshold_secs = self.settings_notify_threshold;
        preview.focus_on_notification_click = self.settings_focus_on_click;
        self.settings = preview;
        self.history.set_enabled(self.settings.history_suggestions);

        match action {
            SettingsAction::Refresh => self.load_models(ctx),
            SettingsAction::Cancel => self.cancel_settings(),
            SettingsAction::Save => match self.settings_form.validate() {
                Err(message) => self.settings_save_error = Some(message.to_owned()),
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
                        self.settings_save_error = None;
                        self.settings_notify_threshold = self.settings.notify_threshold_secs;
                        self.settings_focus_on_click = self.settings.focus_on_notification_click;
                        // Existing panes keep running without prompt hooks; writing
                        // the hook setup to their PTY could corrupt a foreground
                        // process's stdin. New tabs get hooks at spawn instead.
                    }
                    Err(err) => self.settings_save_error = Some(err.to_string()),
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
            history_suggestions: false,
            palette_history: vec!["command.new-tab".into()],
            agent_exec: true,
            exec_allowlist: "ls\nmake test\n".into(),
            agent_max_rounds: 16,
            input_cost_per_million: 1.5,
            output_cost_per_million: 2.5,
        };
        assert_eq!(form.validate(), Err("base_url required"));
        form.base_url = "http://localhost:4000/v1".into();
        assert_eq!(form.validate(), Ok(()));
        let settings = form.to_settings();
        assert_eq!(settings.api_key, "k");
        assert_eq!(settings.model, "m");
        assert!(settings.agent_exec);
        assert_eq!(settings.agent_max_rounds, 16);
        assert_eq!(settings.input_cost_per_million, 1.5);
        assert_eq!(settings.output_cost_per_million, 2.5);
        assert!(!settings.history_suggestions);
        assert_eq!(settings.palette_history, vec!["command.new-tab".to_owned()]);
        assert_eq!(
            settings.exec_allowlist,
            vec!["ls".to_owned(), "make test".to_owned()]
        );
    }
}
