use super::App;

#[derive(Default)]
pub(super) struct PaletteState {
    pub(super) open: bool,
    query: String,
    focus: bool,
}

impl App {
    pub(super) fn open_palette(&mut self, ctx: &egui::Context) {
        if self.crash_snapshot.is_some()
            || self.chat.rx.is_some()
            || self.chat.turn.is_some()
            || self.inline_agent_open
            || self.agent_conversation
        {
            return;
        }
        if self.search.open {
            self.search.close();
        }
        self.picker = None;
        self.history.palette.open = false;
        self.palette.open = true;
        self.palette.query.clear();
        self.palette.focus = true;
        ctx.request_repaint();
    }

    /// `Ctrl+Shift+P` opens this small palette. Existing workspaces are listed
    /// for switching; a new name creates an empty workspace on selection.
    pub(super) fn show_palette(&mut self, ctx: &egui::Context) {
        if !self.palette.open {
            return;
        }
        if self.crash_snapshot.is_some() {
            self.palette.open = false;
            return;
        }
        let (escape, enter) = ctx.input_mut(|input| {
            (
                input.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
                input.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
            )
        });
        if escape {
            self.palette.open = false;
            return;
        }

        let current = self.workspace.clone();
        let mut names: Vec<String> = self.session.workspaces.keys().cloned().collect();
        names.sort();
        let query = self.palette.query.trim().to_lowercase();
        let matches: Vec<String> = names
            .iter()
            .filter(|name| query.is_empty() || name.to_lowercase().contains(&query))
            .cloned()
            .collect();
        let mut switch = None;

        egui::Window::new("Command palette")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 56.0])
            .fixed_size([360.0, 280.0])
            .show(ctx, |ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.palette.query)
                        .hint_text("Switch or create a workspace…")
                        .desired_width(f32::INFINITY),
                );
                if self.palette.focus {
                    edit.request_focus();
                    self.palette.focus = false;
                }
                ui.separator();
                ui.label("Workspaces");
                if matches.is_empty() {
                    ui.weak("No matching workspace");
                }
                for name in &matches {
                    let label = if *name == current {
                        format!("✓ {name}")
                    } else {
                        name.clone()
                    };
                    if ui.selectable_label(*name == current, label).clicked() {
                        switch = Some(name.clone());
                    }
                }
                let typed = self.palette.query.trim();
                if !typed.is_empty()
                    && !names.iter().any(|name| name == typed)
                    && ui.button(format!("Create workspace \"{typed}\"")).clicked()
                {
                    switch = Some(typed.to_owned());
                }
            });

        if enter {
            let typed = self.palette.query.trim();
            switch = matches
                .iter()
                .find(|name| name.as_str() == typed)
                .cloned()
                .or_else(|| (matches.len() == 1).then(|| matches[0].clone()))
                .or_else(|| (!typed.is_empty()).then(|| typed.to_owned()));
        }
        if let Some(name) = switch {
            if crate::persistence::valid_workspace_name(&name).is_some()
                && self.switch_workspace(ctx, &name)
            {
                self.palette.open = false;
            }
        }
    }
}
