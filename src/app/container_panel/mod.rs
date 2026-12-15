use super::App;
use crate::containers::{ContainerCli, ContainerInfo, KubeTarget, PodInfo};
use crate::procs::{CommandOutput, CommandSpec};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

mod containers_tab;
mod control;
mod kube_tab;

const CONTAINER_REFRESH: Duration = Duration::from_secs(3);
const KUBE_REFRESH: Duration = Duration::from_secs(5);
const MAX_MESSAGE_CHARS: usize = 4000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContainerTab {
    Containers,
    Kubernetes,
}

impl ContainerTab {
    const ALL: [Self; 2] = [Self::Containers, Self::Kubernetes];

    fn label(self) -> &'static str {
        match self {
            Self::Containers => "Containers",
            Self::Kubernetes => "Kubernetes",
        }
    }
}

#[derive(Clone)]
enum PendingRun {
    MutateContainer,
    OpenTab { title: String },
}

#[derive(Clone)]
struct PendingAction {
    spec: CommandSpec,
    label: String,
    target: String,
    effect: String,
    run: PendingRun,
}

#[derive(Default)]
struct PanelEvents {
    detect_tooling: bool,
    refresh_containers: bool,
    refresh_kube: bool,
    runtime_changed: bool,
    clear_message: bool,
    pending: Option<PendingAction>,
    open_tab: Option<(String, String)>,
    select_pod: Option<String>,
}

enum ContainerResult {
    Containers {
        seq: u64,
        result: Result<Vec<ContainerInfo>, String>,
    },
    Kube {
        result: Result<(KubeTarget, Result<Vec<PodInfo>, String>), String>,
    },
    Action {
        command: String,
        target: String,
        result: Result<CommandOutput, String>,
    },
}

pub(super) struct ContainerState {
    pub(super) open: bool,
    unavailable: Option<String>,
    tab: ContainerTab,
    available_clis: Vec<ContainerCli>,
    selected_cli: Option<ContainerCli>,
    containers: Vec<ContainerInfo>,
    container_filter: String,
    containers_loading: bool,
    containers_error: Option<String>,
    selected_container: Option<String>,
    last_container_refresh: Option<Instant>,
    request_seq: u64,
    kube: Option<KubeTarget>,
    kube_checked: bool,
    kube_loading: bool,
    kube_error: Option<String>,
    pods: Vec<PodInfo>,
    pod_filter: String,
    pod_input: String,
    pods_error: Option<String>,
    last_kube_refresh: Option<Instant>,
    pending: Option<PendingAction>,
    message: Option<String>,
    tx: Sender<ContainerResult>,
    rx: Receiver<ContainerResult>,
}

impl ContainerState {
    pub(super) fn new() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self {
            open: false,
            unavailable: None,
            tab: ContainerTab::Containers,
            available_clis: Vec::new(),
            selected_cli: None,
            containers: Vec::new(),
            container_filter: String::new(),
            containers_loading: false,
            containers_error: None,
            selected_container: None,
            last_container_refresh: None,
            request_seq: 0,
            kube: None,
            kube_checked: false,
            kube_loading: false,
            kube_error: None,
            pods: Vec::new(),
            pod_filter: String::new(),
            pod_input: String::new(),
            pods_error: None,
            last_kube_refresh: None,
            pending: None,
            message: None,
            tx,
            rx,
        }
    }
}

impl App {
    pub(super) fn show_container_panel(&mut self, ctx: &egui::Context) {
        if !self.containers.open {
            return;
        }
        let theme = self.theme.clone();
        let mut open = true;
        let mut events = PanelEvents::default();

        {
            let state = &mut self.containers;
            egui::Window::new("Containers and Kubernetes")
                .id(egui::Id::unique("repterm-container-panel"))
                .open(&mut open)
                .default_size([820.0, 580.0])
                .min_width(600.0)
                .resizable(true)
                .show(ctx, |ui| {
                    if let Some(message) = &state.unavailable {
                        ui.colored_label(theme.warn(), message);
                        return;
                    }
                    ui.horizontal(|ui| {
                        for tab in ContainerTab::ALL {
                            if ui.selectable_label(state.tab == tab, tab.label()).clicked() {
                                state.tab = tab;
                                if tab == ContainerTab::Kubernetes
                                    && !state.kube_checked
                                    && !state.kube_loading
                                {
                                    events.refresh_kube = true;
                                }
                            }
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Refresh").clicked() {
                                match state.tab {
                                    ContainerTab::Containers => {
                                        events.detect_tooling = true;
                                        events.refresh_containers = true;
                                    }
                                    ContainerTab::Kubernetes => events.refresh_kube = true,
                                }
                            }
                        });
                    });
                    ui.separator();

                    match state.tab {
                        ContainerTab::Containers => {
                            containers_tab::show(ui, state, &theme, &mut events);
                        }
                        ContainerTab::Kubernetes => {
                            kube_tab::show(ui, state, &theme, &mut events);
                        }
                    }

                    if let Some(message) = &state.message {
                        ui.separator();
                        ui.horizontal(|ui| {
                            ui.strong("Last action");
                            if ui.small_button("Dismiss").clicked() {
                                events.clear_message = true;
                            }
                        });
                        egui::ScrollArea::vertical()
                            .id_salt("container-message")
                            .max_height(80.0)
                            .show(ui, |ui| {
                                ui.monospace(message);
                            });
                    }
                });
        }

        self.containers.open = open;
        if events.clear_message {
            self.containers.message = None;
        }
        if let Some(pod) = events.select_pod.take() {
            self.containers.pod_input = pod;
        }
        if events.detect_tooling {
            self.detect_tooling();
        }
        if events.runtime_changed {
            self.containers.request_seq = self.containers.request_seq.wrapping_add(1);
            self.containers.containers_loading = false;
            self.containers.last_container_refresh = None;
            self.containers.containers.clear();
            self.containers.selected_container = None;
            self.containers.containers_error = None;
            events.refresh_containers = true;
        }
        if let Some(pending) = events.pending.take() {
            self.containers.pending = Some(pending);
        }
        if let Some((title, command)) = events.open_tab.take() {
            self.open_container_tab(ctx, title, command);
        }
        if !self.containers.open {
            return;
        }
        if events.refresh_containers {
            self.refresh_containers(ctx);
        }
        if events.refresh_kube {
            self.refresh_kube(ctx);
        }

        let pending_before = self.containers.pending.is_some();
        let mut run_action = None;
        if let Some(pending) = self.containers.pending.clone() {
            let mut confirm = false;
            let mut cancel = false;
            let confirm_label = match pending.run {
                PendingRun::MutateContainer => "Run",
                PendingRun::OpenTab { .. } => "Open tab",
            };
            let modal =
                egui::Modal::new(egui::Id::unique("repterm-container-action")).show(ctx, |ui| {
                    ui.set_width(520.0);
                    ui.strong("Confirm container action");
                    ui.add_space(6.0);
                    for (label, value) in [
                        ("Action", pending.label.clone()),
                        ("Target", pending.target.clone()),
                        ("Command", pending.spec.display()),
                        ("Effect", pending.effect.clone()),
                    ] {
                        ui.horizontal(|ui| {
                            ui.strong(label);
                            ui.monospace(value);
                        });
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button(confirm_label).clicked() {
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
                self.containers.pending = None;
                run_action = Some(pending);
            } else if cancel {
                self.containers.pending = None;
            }
        }

        if let Some(action) = run_action {
            self.run_container_action(action, ctx);
        } else if !pending_before
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.containers.open = false;
        }
    }
}

fn clip_message(message: String) -> String {
    if message.chars().count() <= MAX_MESSAGE_CHARS {
        message
    } else {
        message.chars().take(MAX_MESSAGE_CHARS).collect()
    }
}
