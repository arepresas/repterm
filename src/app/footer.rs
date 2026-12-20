use super::titles::clip_title;
use super::App;
use crate::gitinfo::abbreviate_home;

pub(super) const FOOTER_HEIGHT: f32 = 24.0;
/// The footer is hidden below this width so its labels do not crowd the PTY.
pub(super) const FOOTER_MIN_WIDTH: f32 = 700.0;

impl App {
    /// Compact, non-interactive session summary. It only reads state and uses
    /// labels, so it never takes focus away from the PTY.
    pub(super) fn show_footer(&self, ui: &mut egui::Ui) {
        let home = std::env::var("HOME").ok();
        let remote = self
            .tabs
            .active()
            .and_then(|id| self.tabs.tab_remote_cwd(id));
        let cwd = if let Some((host, cwd)) = &remote {
            cwd.as_ref()
                .map(|cwd| format!("{host}:{cwd}"))
                .unwrap_or_else(|| host.clone())
        } else {
            self.active_cwd()
                .map(|path| abbreviate_home(&path, home.as_deref()))
                .unwrap_or_else(|| "no directory".to_owned())
        };
        let shell = if remote.is_some() {
            "ssh".to_owned()
        } else {
            let shell = crate::shell::resolve_shell(std::env::var("SHELL").ok().as_deref());
            crate::shell::shell_name(&shell).to_owned()
        };
        let ids = self.tabs.ids();
        let tab = self
            .tabs
            .active()
            .and_then(|id| {
                let index = ids.iter().position(|candidate| *candidate == id)?;
                let title = self.tabs.title(id).unwrap_or("shell");
                let mut label = format!("tab {}/{}", index + 1, ids.len());
                if let Some((pane, count)) = self.tabs.pane_position() {
                    label.push_str(&format!(" pane {pane}/{count}"));
                }
                label.push(' ');
                label.push_str(&clip_title(title, 16));
                Some(label)
            })
            .unwrap_or_else(|| "no tab".to_owned());
        let environment = self.project_env_footer_label();
        let broadcast = self.tabs.broadcast_active().then_some("BROADCAST");
        let recording = self.recording_indicator();
        let agent = self
            .chat()
            .and_then(|chat| {
                chat.agent_progress(std::time::Instant::now(), self.settings.max_tool_rounds())
            })
            .map(|progress| format!("AI {}", progress.compact()));
        let model = self.tabs.chat_open().then(|| {
            if self.settings.model.trim().is_empty() {
                "AI no model".to_owned()
            } else {
                format!("AI {}", self.settings.model)
            }
        });
        let cpu = self.stats.cpu_label();
        let ram = self.stats.ram_label();
        let clock = self.stats.clock.clone();
        let cwd = clip_title(&cwd, 28);

        egui::Panel::bottom("session_footer")
            .exact_size(FOOTER_HEIGHT)
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    footer_text(ui, &cwd);
                    footer_text(ui, &shell);
                    if let Some(environment) = &environment {
                        footer_text(ui, &clip_title(environment, 28));
                    }
                    footer_text(ui, &tab);
                    footer_text(ui, &cpu);
                    footer_text(ui, &ram);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        footer_text(ui, "Ctrl+T new  Ctrl+W close  Ctrl+D pane");
                        footer_text(ui, &clock);
                        if let Some(model) = &model {
                            footer_text(ui, model);
                        }
                        if let Some(agent) = &agent {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(agent).small().color(self.theme.warn()),
                                )
                                .wrap_mode(egui::TextWrapMode::Truncate),
                            );
                        }
                        if let Some(broadcast) = broadcast {
                            footer_text(ui, broadcast);
                        }
                        if let Some(recording) = &recording {
                            footer_text(ui, recording);
                        }
                    });
                });
            });
        if super::window_active(ui.ctx()) {
            ui.ctx()
                .request_repaint_after(crate::session::SAMPLE_INTERVAL);
        }
    }
}

fn footer_text(ui: &mut egui::Ui, text: &str) {
    ui.add(
        egui::Label::new(egui::RichText::new(text).small().weak())
            .wrap_mode(egui::TextWrapMode::Truncate),
    );
}
