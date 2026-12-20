use super::App;
use crate::ssh::{self, SshHost};

pub(super) struct SshPickerState {
    hosts: Vec<SshHost>,
    visible: Vec<usize>,
    selected: usize,
    query: String,
    startup_command: String,
    marker_channel: bool,
    error: Option<String>,
}

impl SshPickerState {
    fn new(hosts: Vec<SshHost>, marker_channel: bool, error: Option<String>) -> Self {
        let mut state = Self {
            hosts,
            visible: Vec::new(),
            selected: 0,
            query: String::new(),
            startup_command: String::new(),
            marker_channel,
            error,
        };
        state.refresh_visible();
        state.sync_startup();
        state
    }

    fn refresh_visible(&mut self) {
        // Filtering must not overwrite a startup command the user edited for
        // the current host; only a genuine selection change resyncs it.
        let previous = self.current_host().map(|host| host.alias.clone());
        let query = self.query.trim().to_ascii_lowercase();
        self.visible = self
            .hosts
            .iter()
            .enumerate()
            .filter(|(_, host)| {
                query.is_empty()
                    || host.alias.to_ascii_lowercase().contains(&query)
                    || host.host_name.to_ascii_lowercase().contains(&query)
                    || host
                        .user
                        .as_deref()
                        .is_some_and(|user| user.to_ascii_lowercase().contains(&query))
            })
            .map(|(index, _)| index)
            .collect();
        self.selected = self.selected.min(self.visible.len().saturating_sub(1));
        if previous != self.current_host().map(|host| host.alias.clone()) {
            self.sync_startup();
        }
    }

    fn sync_startup(&mut self) {
        self.startup_command = self
            .current_host()
            .and_then(|host| host.remote_command.clone())
            .unwrap_or_default();
    }

    fn current_host(&self) -> Option<&SshHost> {
        let index = *self.visible.get(self.selected)?;
        self.hosts.get(index)
    }

    fn move_selection(&mut self, delta: isize) {
        if self.visible.is_empty() {
            return;
        }
        let previous = self.current_host().map(|host| host.alias.clone());
        let len = self.visible.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(len) as usize;
        if previous != self.current_host().map(|host| host.alias.clone()) {
            self.sync_startup();
        }
    }
}

impl App {
    pub(super) fn open_ssh_picker(&mut self, ctx: &egui::Context) {
        self.picker = None;
        self.palette.open = false;
        self.history.palette.open = false;
        if self.search.open {
            self.search.close();
        }
        let (hosts, error) = match ssh::load_config() {
            Ok(hosts) => (hosts, None),
            Err(err) => (
                Vec::new(),
                Some(format!(
                    "Could not read {}: {err}",
                    ssh::config_path().display()
                )),
            ),
        };
        self.ssh_picker = Some(SshPickerState::new(
            hosts,
            self.settings.ssh_marker_channel,
            error,
        ));
        ctx.request_repaint();
    }

    pub(super) fn show_ssh_picker(&mut self, ctx: &egui::Context) {
        let Some(mut state) = self.ssh_picker.take() else {
            return;
        };
        let mut cancel =
            ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let startup_focused = ctx.memory(|m| m.has_focus(egui::Id::unique("repterm-ssh-startup")));
        let (up, down, enter) = ctx.input_mut(|input| {
            (
                !startup_focused && input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                !startup_focused && input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                input.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
            )
        });
        if up {
            state.move_selection(-1);
        }
        if down {
            state.move_selection(1);
        }

        let mut connect = false;
        let mut clicked = None;
        let layout = super::viewport::ModalLayout::new(ctx, 560.0);
        let modal = egui::Modal::new(egui::Id::unique("repterm-ssh-picker")).show(ctx, |ui| {
            layout.begin(ui);
            layout.body(ui, "ssh-picker-body", |ui| {
                ui.heading("Connect to SSH host");
                ui.weak(format!(
                    "Concrete Host blocks from {}. Include and Host * defaults stay with OpenSSH; authentication stays in OpenSSH.",
                    ssh::config_path().display()
                ));
                ui.separator();

                let response = ui.add(
                    egui::TextEdit::singleline(&mut state.query)
                        .hint_text("Filter hosts")
                        .desired_width(f32::INFINITY),
                );
                if response.changed() {
                    state.refresh_visible();
                }

                if let Some(error) = &state.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                if state.hosts.is_empty() && state.error.is_none() {
                    ui.label("No concrete Host entries were found in your SSH config.");
                    ui.weak("Add a block such as `Host prod` with `HostName`, `User` and `Port`.");
                }

                if !state.visible.is_empty() {
                    ui.add_space(4.0);
                    egui::ScrollArea::vertical()
                        .id_salt("ssh-picker-hosts")
                        .max_height(230.0)
                        .show(ui, |ui| {
                            for (row, index) in state.visible.iter().enumerate() {
                                let host = &state.hosts[*index];
                                let selected = row == state.selected;
                                let label = format!("{}  {}", host.alias, host.label());
                                let response = ui.selectable_label(selected, label);
                                if response.clicked() {
                                    clicked = Some(row);
                                }
                                if response.double_clicked() {
                                    connect = true;
                                }
                                if let Some(identity) = &host.identity_file {
                                    ui.weak(format!("  identity: {identity}"));
                                }
                            }
                        });
                    if let Some(row) = clicked {
                        if row != state.selected {
                            state.selected = row;
                            state.sync_startup();
                        }
                    }
                }

                ui.separator();
                ui.label("Optional startup command");
                ui.add(
                    egui::TextEdit::singleline(&mut state.startup_command)
                        .id(egui::Id::unique("repterm-ssh-startup"))
                        .hint_text("Example: tmux attach")
                        .desired_width(f32::INFINITY),
                );
                ui.weak(
                    "Passed to the remote server after login. A startup command disables remote command markers.",
                );

                let has_startup = !state.startup_command.trim().is_empty();
                ui.add_enabled_ui(!has_startup, |ui| {
                    ui.checkbox(&mut state.marker_channel, "Remote command markers")
                        .on_hover_text(
                            "Command blocks, task state and directory tracking over the SSH PTY for this connection. Requires bash, zsh or fish remotely.",
                        );
                });
                if has_startup {
                    ui.weak("Remote markers are off while a startup command is set.");
                }

                if let Some(host) = state.current_host() {
                    ui.separator();
                    ui.weak(format!(
                        "Command: {}",
                        ssh::command_line(&host.alias, Some(&state.startup_command))
                    ));
                }
            });
            super::viewport::ModalLayout::footer(ui, |ui| {
                if ui.button("Connect").clicked() {
                    connect = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        if modal.backdrop_response.clicked() {
            cancel = true;
        }
        if enter && !state.visible.is_empty() {
            connect = true;
        }

        if cancel {
            ctx.request_repaint();
            return;
        }
        if connect {
            let Some(mut host) = state.current_host().cloned() else {
                state.error = Some("Select an SSH host first.".to_owned());
                self.ssh_picker = Some(state);
                return;
            };
            let startup = state.startup_command.trim();
            host.remote_command = (!startup.is_empty()).then(|| startup.to_owned());
            let marker_channel = state.marker_channel && host.remote_command.is_none();
            match self
                .tabs
                .add_ssh(ctx, &host, self.prompt_hooks_enabled(), marker_channel)
            {
                Ok(id) => {
                    self.chats.ensure(id);
                    ctx.request_repaint();
                    return;
                }
                Err(err) => {
                    state.error = Some(format!("Could not start SSH: {err}"));
                    self.ssh_picker = Some(state);
                    return;
                }
            }
        }
        self.ssh_picker = Some(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(alias: &str, remote_command: Option<&str>) -> SshHost {
        SshHost {
            alias: alias.to_owned(),
            host_name: format!("{alias}.example.com"),
            remote_command: remote_command.map(str::to_owned),
            ..SshHost::default()
        }
    }

    #[test]
    fn move_selection_preserves_edited_startup_when_selection_is_unchanged() {
        // With a single visible host, Up/Down wrap back to the same host and
        // must not discard a startup command the user just edited.
        let mut state = SshPickerState::new(vec![host("prod", Some("tmux"))], true, None);
        state.startup_command = "htop".to_owned();
        state.move_selection(1);
        assert_eq!(state.startup_command, "htop");
        state.move_selection(-1);
        assert_eq!(state.startup_command, "htop");
    }

    #[test]
    fn move_selection_syncs_startup_when_selection_changes() {
        let mut state = SshPickerState::new(
            vec![host("prod", Some("tmux")), host("dev", None)],
            true,
            None,
        );
        assert_eq!(state.startup_command, "tmux");
        state.move_selection(1);
        assert_eq!(state.startup_command, "");
        state.move_selection(-1);
        assert_eq!(state.startup_command, "tmux");
    }
}
