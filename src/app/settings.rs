use super::{App, DEL_COLOR, WARN_COLOR};
use crate::llm::LlmClient;
use crate::notifications;
use crate::settings::Settings;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct SettingsForm {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub reveal_key: bool,
}

impl SettingsForm {
    pub(super) fn from_settings(settings: &Settings) -> Self {
        Self {
            base_url: settings.base_url.clone(),
            api_key: settings.api_key.clone(),
            model: settings.model.clone(),
            reveal_key: false,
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

    pub(super) fn show_settings(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.settings_open = false;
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
        let mut action = SettingsAction::None;
        let save_error = self.settings_save_error.clone().unwrap_or_default();
        let models = self.model_list.clone();
        let loading = self.models_loading;
        let model_error = self.model_error.clone();

        egui::Window::new("Settings")
            .resizable(false)
            .default_size(egui::vec2(460.0, 340.0))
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
                    ui.colored_label(WARN_COLOR, "No models available")
                        .on_hover_text(err);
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
                if !save_error.is_empty() {
                    ui.colored_label(DEL_COLOR, &save_error);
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

        match action {
            SettingsAction::Refresh => self.load_models(ctx),
            SettingsAction::Cancel => self.settings_open = false,
            SettingsAction::Save => match self.settings_form.validate() {
                Err(message) => self.settings_save_error = Some(message.to_owned()),
                Ok(()) => {
                    let mut settings = self.settings_form.to_settings();
                    settings.include_terminal_context = self.settings_include_terminal;
                    settings.send_session_id = self.settings_send_session_id;
                    settings.selection_requires_shift = self.settings_selection_shift;
                    settings.show_footer = self.settings_show_footer;
                    settings.notify_threshold_secs = self.settings_notify_threshold;
                    settings.focus_on_notification_click = self.settings_focus_on_click;
                    match settings.save() {
                        Ok(()) => {
                            self.settings = settings;
                            self.settings_open = false;
                            self.settings_save_error = None;
                        }
                        Err(err) => self.settings_save_error = Some(err.to_string()),
                    }
                }
            },
            SettingsAction::None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SettingsForm;
    #[test]
    fn settings_form_requires_base_url_and_keeps_other_fields() {
        let mut form = SettingsForm {
            base_url: "".into(),
            api_key: "k".into(),
            model: "m".into(),
            reveal_key: false,
        };
        assert_eq!(form.validate(), Err("base_url required"));
        form.base_url = "http://localhost:4000/v1".into();
        assert_eq!(form.validate(), Ok(()));
        let settings = form.to_settings();
        assert_eq!(settings.api_key, "k");
        assert_eq!(settings.model, "m");
    }
}
