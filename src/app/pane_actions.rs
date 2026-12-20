use super::keymap::close_pane;
use super::App;
use crate::tabs::SplitAxis;

impl App {
    pub(super) fn split_pane(&mut self, ctx: &egui::Context, axis: SplitAxis) {
        let cwd = self
            .active_cwd()
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_dir());
        if let Err(err) = self.tabs.split(ctx, axis, cwd, self.prompt_hooks_enabled()) {
            log::error!("failed to split pane: {err}");
        }
        self.append_live_session_notices();
    }

    pub(super) fn close_active_pane(&mut self, ctx: &egui::Context) {
        if let Some(id) = self.tabs.active_pane_id() {
            if self.tabs.pane_running(id) {
                self.pending_close_pane = Some(id);
            } else {
                close_pane(ctx, &mut self.tabs, id);
            }
        }
    }

    pub(super) fn show_close_pane_confirm(&mut self, ctx: &egui::Context) {
        let Some(id) = self.pending_close_pane else {
            return;
        };
        let title = self.tabs.pane_title(id).unwrap_or("shell").to_owned();
        let mut confirm = false;
        let mut cancel = false;
        let layout = super::viewport::ModalLayout::new(ctx, 380.0);
        let modal = egui::Modal::new(egui::Id::unique("repterm-close-pane")).show(ctx, |ui| {
            layout.begin(ui);
            layout.body(ui, "close-pane-body", |ui| {
                ui.strong("Close pane with a running process?");
                ui.add_space(6.0);
                ui.label(format!(
                    "A process is still running in “{title}”. Closing the pane will end it."
                ));
            });
            super::viewport::ModalLayout::footer(ui, |ui| {
                if ui.button("Close pane").clicked() {
                    confirm = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        if modal.backdrop_response.clicked()
            || ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            cancel = true;
        }
        if confirm {
            self.pending_close_pane = None;
            close_pane(ctx, &mut self.tabs, id);
        } else if cancel {
            self.pending_close_pane = None;
        }
    }

    pub(super) fn handle_pane_prefix(&mut self, ctx: &egui::Context) {
        let none = egui::Modifiers::NONE;
        let key = ctx.input_mut(|input| {
            let key = [
                egui::Key::V,
                egui::Key::H,
                egui::Key::X,
                egui::Key::B,
                egui::Key::ArrowLeft,
                egui::Key::ArrowUp,
                egui::Key::ArrowRight,
                egui::Key::ArrowDown,
                egui::Key::Escape,
            ]
            .into_iter()
            .find(|key| input.consume_key(none, *key))?;
            let text = match key {
                egui::Key::V => Some("v"),
                egui::Key::H => Some("h"),
                egui::Key::X => Some("x"),
                egui::Key::B => Some("b"),
                _ => None,
            };
            if let Some(text) = text {
                if let Some(index) = input.events.iter().position(|event| {
                    matches!(event, egui::Event::Text(value) if value.eq_ignore_ascii_case(text))
                }) {
                    input.events.remove(index);
                }
            }
            Some(key)
        });
        match key {
            Some(egui::Key::V) => self.split_pane(ctx, SplitAxis::Vertical),
            Some(egui::Key::H) => self.split_pane(ctx, SplitAxis::Horizontal),
            Some(egui::Key::X) => self.close_active_pane(ctx),
            Some(egui::Key::B) => {
                self.tabs.toggle_broadcast();
            }
            Some(egui::Key::ArrowLeft | egui::Key::ArrowUp) => {
                self.tabs.select_pane_relative(-1);
            }
            Some(egui::Key::ArrowRight | egui::Key::ArrowDown) => {
                self.tabs.select_pane_relative(1);
            }
            _ => {}
        }
    }
}
