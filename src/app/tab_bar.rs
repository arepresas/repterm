use super::titles::clip_title;
use super::App;
use crate::notifications::TaskBadge;
use crate::theme::Theme;

const TAB_TITLE_CHARS: usize = 32;

impl App {
    pub(super) fn show_tab_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let now = std::time::Instant::now();
        let max_rounds = self.settings.max_tool_rounds();
        egui::Panel::top("tabs").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for id in self.tabs.ids() {
                    let title = clip_title(self.tabs.title(id).unwrap_or("shell"), TAB_TITLE_CHARS);
                    let agent_busy = self
                        .chats
                        .get(id)
                        .and_then(|chat| chat.agent_progress(now, max_rounds))
                        .map(|progress| super::chat::spinner_frame(progress.elapsed));
                    let tab = ui.selectable_label(
                        self.tabs.active() == Some(id),
                        tab_row(
                            ui,
                            &title,
                            self.tabs.badge(id),
                            self.tabs.tab_remote(id),
                            &self.theme,
                            agent_busy,
                        ),
                    );
                    if tab.clicked() {
                        self.tabs.set_active(id);
                    }
                    if tab.middle_clicked() {
                        self.close_tab_and_chat(ctx, id);
                    }
                    tab.surrender_focus();
                    if ui.small_button("×").clicked() {
                        self.close_tab_and_chat(ctx, id);
                    }
                }
                if ui.button("[+]").clicked() {
                    self.add_tab(ctx);
                }
                if self.tabs.broadcast_active() {
                    ui.label(
                        egui::RichText::new("BROADCAST")
                            .small()
                            .color(self.theme.warn()),
                    );
                }
                if let Some(recording) = self.recording_indicator() {
                    ui.label(
                        egui::RichText::new(recording)
                            .small()
                            .color(self.theme.warn()),
                    );
                }
            });
        });
    }
}

fn tab_row(
    ui: &egui::Ui,
    title: &str,
    badge: Option<TaskBadge>,
    remote: Option<&crate::ssh::RemoteSession>,
    theme: &Theme,
    agent_spinner: Option<&str>,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    if let Some(spinner) = agent_spinner {
        job.append(
            &format!("{spinner} AI "),
            0.0,
            text_format(ui, theme.warn()),
        );
    }
    if let Some(badge) = badge {
        let color = if badge.is_failure() {
            theme.del()
        } else {
            theme.add()
        };
        job.append("● ", 0.0, text_format(ui, color));
    }
    if let Some(remote) = remote {
        let color = if remote.connected {
            theme.accent()
        } else {
            theme.warn()
        };
        job.append(
            &format!("ssh {} ", remote.label()),
            0.0,
            text_format(ui, color),
        );
    }
    job.append(title, 0.0, text_format(ui, ui.visuals().text_color()));
    job
}

fn text_format(ui: &egui::Ui, color: egui::Color32) -> egui::TextFormat {
    egui::TextFormat {
        font_id: egui::TextStyle::Body.resolve(ui.style()),
        color,
        ..Default::default()
    }
}
