use super::{ContainerState, PanelEvents, PendingAction, PendingRun};
use crate::containers::{self, ContainerAction};
use crate::theme::Theme;

pub(super) fn show(
    ui: &mut egui::Ui,
    state: &mut ContainerState,
    theme: &Theme,
    events: &mut PanelEvents,
) {
    if state.available_clis.is_empty() {
        ui.colored_label(theme.warn(), "Docker and Podman were not found in PATH.");
        ui.weak(
            "Install Docker or Podman, make sure its CLI is on PATH, then choose Refresh. The Kubernetes tab is independent and still works with kubectl.",
        );
        return;
    }
    let cli = state.selected_cli.unwrap_or(state.available_clis[0]);
    ui.horizontal_wrapped(|ui| {
        ui.label("Runtime");
        egui::ComboBox::from_id_salt("container-runtime")
            .selected_text(cli.label())
            .show_ui(ui, |ui| {
                for option in &state.available_clis {
                    let response =
                        ui.selectable_value(&mut state.selected_cli, Some(*option), option.label());
                    if response.changed() && *option != cli {
                        events.runtime_changed = true;
                    }
                }
            });
        ui.weak("Read-only listing; mutating and exec actions ask first.");
        if state.containers_loading {
            ui.spinner();
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.label("Filter");
        let width = ui.available_width().min(280.0);
        ui.add(
            egui::TextEdit::singleline(&mut state.container_filter)
                .hint_text("id, name, image, state or port")
                .desired_width(width),
        );
    });
    let selected = state.selected_container.as_deref().and_then(|target| {
        state
            .containers
            .iter()
            .find(|item| item.target() == target)
            .cloned()
    });
    if let Some(container) = selected {
        let target = container.target().to_owned();
        let target_valid = containers::valid_container_target(&target);
        let target_label = format!("{} (id {})", container.name, short_id(&container.id));
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!("Selected: {}", container.name));
            ui.monospace(format!(
                "id {} · state {} · {}",
                short_id(&container.id),
                container.state,
                container.status
            ));
            ui.weak(format!(
                "image {} · ports {}",
                container.image,
                ports_label(&container.ports)
            ));
        });
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(target_valid, egui::Button::new("Exec shell"))
                .on_hover_text("Opens an interactive shell in a new tab after confirmation")
                .clicked()
            {
                if let Some(spec) = containers::container_exec_command(cli, &target) {
                    events.pending = Some(PendingAction {
                        spec,
                        label: format!("Open shell in container {}", container.name),
                        target: target_label.clone(),
                        effect: "Opens an interactive shell in a new repterm tab.".to_owned(),
                        run: PendingRun::OpenTab {
                            title: format!("container: {}", container.name),
                        },
                    });
                }
            }
            if ui
                .add_enabled(target_valid, egui::Button::new("Logs"))
                .on_hover_text("Opens streaming logs in a new repterm tab")
                .clicked()
            {
                if let Some(spec) = containers::container_logs_command(cli, &target) {
                    events.open_tab = Some((format!("logs: {}", container.name), spec.display()));
                }
            }
            for action in [
                ContainerAction::Start,
                ContainerAction::Stop,
                ContainerAction::Restart,
                ContainerAction::Remove,
            ] {
                if ui
                    .add_enabled(target_valid, egui::Button::new(action.label()))
                    .on_hover_text("Asks for confirmation first")
                    .clicked()
                {
                    if let Some(spec) = containers::container_action_command(cli, action, &target) {
                        events.pending = Some(PendingAction {
                            spec,
                            label: format!("{} container {}", action.label(), container.name),
                            target: target_label.clone(),
                            effect: action.effect().to_owned(),
                            run: PendingRun::MutateContainer,
                        });
                    }
                }
            }
        });
    } else {
        ui.weak("Select a container to inspect or act on it.");
    }
    ui.separator();
    if let Some(err) = &state.containers_error {
        ui.colored_label(theme.del(), err);
    }
    let filtered = containers::filter_containers(&state.containers, &state.container_filter);
    if state.containers_loading && state.containers.is_empty() {
        ui.weak("Loading containers…");
    } else if filtered.is_empty() {
        ui.weak(if state.containers.is_empty() {
            format!("No containers reported by {}.", cli.label())
        } else {
            "No containers match the filter.".to_owned()
        });
    } else {
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.weak("ID            NAME                  STATE       STATUS              PORTS                   IMAGE");
        });
        egui::ScrollArea::both()
            .id_salt("container-list")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for container in filtered {
                    let selected = state.selected_container.as_deref() == Some(container.target());
                    let label = format!(
                        "{:<12}  {:<20}  {:<10}  {:<18}  {:<22}  {}",
                        short_id(&container.id),
                        container.name,
                        container.state,
                        container.status,
                        ports_label(&container.ports),
                        container.image
                    );
                    let response =
                        ui.selectable_label(selected, egui::RichText::new(label).monospace());
                    if response.clicked() {
                        state.selected_container = Some(container.target().to_owned());
                    }
                    response.on_hover_text(format!(
                        "id {} · name {} · state {} · status {} · ports {} · image {}",
                        container.id,
                        container.name,
                        container.state,
                        container.status,
                        ports_label(&container.ports),
                        container.image
                    ));
                }
            });
    }
}

fn short_id(id: &str) -> String {
    id.chars().take(12).collect()
}

fn ports_label(ports: &str) -> &str {
    let ports = ports.trim();
    if ports.is_empty() {
        "(none)"
    } else {
        ports
    }
}
