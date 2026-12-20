use super::App;
use crate::gitinfo::open_url;
use crate::ports::{self, ListeningPort, PaneRef, PortId, PortScan};
use crate::procs::{CommandOutput, CommandSpec};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

const PORT_REFRESH: Duration = Duration::from_secs(3);
const MAX_MESSAGE_CHARS: usize = 4000;

#[derive(Clone)]
struct PendingTermination {
    spec: CommandSpec,
    target: String,
    socket: String,
}

enum PortsResult {
    Scan(Result<PortScan, String>),
    Action {
        command: String,
        result: Result<CommandOutput, String>,
    },
}

pub(super) struct PortsState {
    pub(super) open: bool,
    ports: Vec<ListeningPort>,
    warnings: Vec<String>,
    tool: Option<String>,
    error: Option<String>,
    loading: bool,
    last_refresh: Option<Instant>,
    filter: String,
    selected: Option<PortId>,
    pending: Option<PendingTermination>,
    message: Option<String>,
    tx: Sender<PortsResult>,
    rx: Receiver<PortsResult>,
}

impl PortsState {
    pub(super) fn new() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self {
            open: false,
            ports: Vec::new(),
            warnings: Vec::new(),
            tool: None,
            error: None,
            loading: false,
            last_refresh: None,
            filter: String::new(),
            selected: None,
            pending: None,
            message: None,
            tx,
            rx,
        }
    }
}

impl App {
    pub(super) fn open_ports_panel(&mut self, ctx: &egui::Context) {
        #[cfg(not(target_os = "linux"))]
        {
            self.ports.open = true;
            self.ports.error =
                Some("The listening ports panel is available only on Linux.".to_owned());
            ctx.request_repaint();
            return;
        }
        self.palette.open = false;
        self.picker = None;
        self.history.palette.open = false;
        self.system.open = false;
        self.containers.open = false;
        self.command_explain.open = false;
        if self.search.open {
            self.search.close();
        }
        self.ports.open = true;
        if self.ports.ports.is_empty() && !self.ports.loading {
            self.refresh_ports(ctx);
        }
        ctx.request_repaint();
    }

    fn spawn_ports<F>(&self, ctx: &egui::Context, task: F) -> Result<(), crate::jobs::JobError>
    where
        F: FnOnce() -> PortsResult + Send + 'static,
    {
        let tx = self.ports.tx.clone();
        let repaint_ctx = ctx.clone();
        self.jobs
            .submit(move |_| {
                let _ = tx.send(task());
                repaint_ctx.request_repaint();
            })
            .map(|_| ())
    }

    fn refresh_ports(&mut self, ctx: &egui::Context) {
        if !cfg!(target_os = "linux") {
            let _ = ctx;
            return;
        }
        if self.ports.loading {
            return;
        }
        self.ports.loading = true;
        self.ports.error = None;
        self.ports.last_refresh = Some(Instant::now());
        if let Err(err) = self.spawn_ports(ctx, || PortsResult::Scan(ports::scan_listening_ports()))
        {
            log::warn!("port scan not queued: {err}");
            self.ports.loading = false;
            self.ports.error = Some(err.to_string());
        }
    }

    pub(super) fn poll_ports(&mut self, ctx: &egui::Context) {
        let results: Vec<PortsResult> =
            std::iter::from_fn(|| self.ports.rx.try_recv().ok()).collect();
        for result in results {
            match result {
                PortsResult::Scan(result) => {
                    self.ports.loading = false;
                    match result {
                        Ok(scan) => {
                            let selected_exists =
                                self.ports.selected.as_ref().is_some_and(|selected| {
                                    scan.ports.iter().any(|port| port.id() == *selected)
                                });
                            if !selected_exists {
                                self.ports.selected = None;
                            }
                            self.ports.ports = scan.ports;
                            self.ports.warnings = scan.warnings;
                            self.ports.tool = Some(scan.tool);
                            self.ports.error = None;
                        }
                        Err(err) => {
                            self.ports.error = Some(err);
                            self.ports.warnings.clear();
                            self.ports.ports.clear();
                            self.ports.selected = None;
                        }
                    }
                }
                PortsResult::Action { command, result } => {
                    let message = match result {
                        Ok(output) => {
                            let mut text = format!("Ran `{command}`");
                            if !output.success {
                                text.push_str(" (command reported failure)");
                            }
                            if !output.text.trim().is_empty() {
                                text.push('\n');
                                text.push_str(output.text.trim());
                            }
                            text
                        }
                        Err(err) => format!("`{command}` failed: {err}"),
                    };
                    self.ports.message = Some(clip_message(message));
                    self.refresh_ports(ctx);
                }
            }
        }

        if cfg!(target_os = "linux") && self.ports.open && super::window_active(ctx) {
            let due = self
                .ports
                .last_refresh
                .map(|at| at.elapsed() >= PORT_REFRESH)
                .unwrap_or(true);
            if due {
                self.refresh_ports(ctx);
            }
            ctx.request_repaint_after(PORT_REFRESH);
        }
    }

    fn run_termination(&mut self, pending: PendingTermination, ctx: &egui::Context) {
        let command = pending.spec.display();
        self.ports.message = Some(format!("Running `{command}`…"));
        let error_command = command.clone();
        if let Err(err) = self.spawn_ports(ctx, move || PortsResult::Action {
            command,
            result: pending.spec.output(),
        }) {
            log::warn!("port action not queued: {err}");
            self.ports.message = Some(format!("Could not run `{error_command}`: {err}"));
        }
    }

    fn pane_refs(&self) -> Vec<PaneRef> {
        let mut refs = Vec::new();
        for (tab_index, id) in self.tabs.ids().into_iter().enumerate() {
            let Some(tab) = self.tabs.tab(id) else {
                continue;
            };
            for pane in &tab.panes {
                refs.push(PaneRef {
                    pane_id: pane.backend.id,
                    label: format!("Tab {} · {}", tab_index + 1, pane.title),
                    cwd: pane
                        .cwd
                        .as_ref()
                        .map(|path| path.to_string_lossy().into_owned()),
                });
            }
        }
        refs
    }

    pub(super) fn show_ports_panel(&mut self, ctx: &egui::Context) {
        if !self.ports.open {
            return;
        }
        let theme = self.theme.clone();
        let panes = self.pane_refs();
        let window_active = super::window_active(ctx);
        let mut open = true;
        let mut refresh = false;
        let mut clear_message = false;
        let mut open_url_request = None;
        let mut pending = None;

        {
            let state = &mut self.ports;
            super::viewport::fit_window(
                egui::Window::new("Listening ports")
                    .id(egui::Id::unique("repterm-ports-panel"))
                    .open(&mut open)
                    .resizable(true),
                ctx,
                [900.0, 560.0],
                [620.0, 220.0],
            )
                .show(ctx, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Refresh").clicked() {
                            refresh = true;
                        }
                        if window_active && state.loading {
                            ui.spinner();
                        }
                        if let Some(tool) = state.tool.as_deref() {
                            ui.weak(format!("via {tool}"));
                        }
                        if let Some(error) = state.error.as_deref() {
                            if error.contains("only on Linux") {
                                ui.colored_label(theme.del(), error);
                            }
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Filter");
                        let width = ui.available_width().min(300.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut state.filter)
                                .hint_text("port, address, protocol, process or directory")
                                .desired_width(width),
                        );
                    });
                    ui.separator();

                    let selected = state.selected.as_ref().and_then(|key| {
                        state
                            .ports
                            .iter()
                            .find(|port| port.id() == *key)
                            .cloned()
                    });
                    ui.horizontal_wrapped(|ui| {
                        if let Some(port) = &selected {
                            ui.strong(format!(
                                "{} {}",
                                port.protocol.as_str(),
                                port.endpoint()
                            ));
                            match (&port.process, port.pid) {
                                (Some(name), Some(pid)) => {
                                    ui.weak(format!("{name} · PID {pid}"));
                                }
                                (None, Some(pid)) => {
                                    ui.weak(format!("unknown process · PID {pid}"));
                                }
                                _ => {
                                    ui.weak("unknown process");
                                }
                            }
                            if let Some(pane) = ports::associated_pane(port, &panes) {
                                ui.weak(format!("Pane/project: {}", pane.label));
                            }
                            let url = ports::local_url(port);
                            if ui
                                .add_enabled(url.is_some(), egui::Button::new("Open URL"))
                                .on_hover_text(match &url {
                                    Some(url) => format!("Opens {url} in the default browser"),
                                    None => {
                                        "Only TCP listeners with a valid local address can open a URL"
                                            .to_owned()
                                    }
                                })
                                .clicked()
                            {
                                open_url_request = url;
                            }
                            let pid = port.pid;
                            let can_terminate =
                                pid.and_then(ports::terminate_command).is_some();
                            if ui
                                .add_enabled(
                                    can_terminate,
                                    egui::Button::new("Terminate process (SIGTERM)"),
                                )
                                .on_hover_text("Asks for confirmation and shows the exact target")
                                .clicked()
                            {
                                if let Some(spec) = pid.and_then(ports::terminate_command) {
                                    let pid = pid.unwrap_or_default();
                                    let process =
                                        port.process.as_deref().unwrap_or("unknown process");
                                    pending = Some(PendingTermination {
                                        spec,
                                        target: format!("{process} (PID {pid})"),
                                        socket: format!(
                                            "{} {}",
                                            port.protocol.as_str(),
                                            port.endpoint()
                                        ),
                                    });
                                }
                            }
                            if !can_terminate {
                                ui.weak(if pid.is_some() {
                                    "Init is protected"
                                } else {
                                    "Process owner is unknown; termination needs process visibility."
                                });
                            }
                        } else {
                            ui.weak("Select a listening socket to open its URL or terminate its process.");
                        }
                    });
                    ui.separator();

                    if let Some(err) = &state.error {
                        ui.colored_label(theme.del(), err);
                    }
                    for warning in &state.warnings {
                        ui.colored_label(theme.warn(), warning);
                    }
                    if let Some(message) = &state.message {
                        ui.horizontal(|ui| {
                            ui.strong("Last action");
                            if ui.small_button("Dismiss").clicked() {
                                clear_message = true;
                            }
                        });
                        egui::ScrollArea::vertical()
                            .id_salt("ports-message")
                            .max_height(70.0)
                            .show(ui, |ui| {
                                ui.monospace(message);
                            });
                        ui.separator();
                    }

                    let filtered = ports::filter_ports(&state.ports, &state.filter);
                    if state.loading && state.ports.is_empty() {
                        ui.weak("Loading listening ports…");
                    } else if filtered.is_empty() {
                        ui.weak(if state.ports.is_empty() {
                            "No listening TCP or UDP sockets reported."
                        } else {
                            "No listening sockets match the filter."
                        });
                    } else {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(
                                    "PROTO ADDRESS                         PORT  PROCESS            PID      PANE / PROJECT",
                                )
                                .weak()
                                .small(),
                            )
                            .truncate(),
                        );
                        egui::ScrollArea::both()
                            .id_salt("ports-list")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                for port in filtered {
                                    let key = port.id();
                                    let pane = ports::associated_pane(&port, &panes);
                                    let pane_text = pane
                                        .map(PaneRef::display)
                                        .unwrap_or_else(|| "—".to_owned());
                                    let label = format!(
                                        "{:<5} {:<29} {:>5}  {:<18} {:>7}  {}",
                                        port.protocol.as_str(),
                                        port.address,
                                        port.port,
                                        port.process.as_deref().unwrap_or("unknown"),
                                        port.pid
                                            .map(|pid| pid.to_string())
                                            .unwrap_or_else(|| "—".to_owned()),
                                        pane_text
                                    );
                                    let selected = state.selected.as_ref() == Some(&key);
                                    let response = ui.selectable_label(
                                        selected,
                                        egui::RichText::new(label).monospace(),
                                    );
                                    if response.clicked() {
                                        state.selected = Some(key);
                                    }
                                    let mut hover = format!(
                                        "{} {}\nProcess: {}\nPID: {}",
                                        port.protocol.as_str(),
                                        port.endpoint(),
                                        port.process.as_deref().unwrap_or("unknown"),
                                        port.pid
                                            .map(|pid| pid.to_string())
                                            .unwrap_or_else(|| "unknown".to_owned())
                                    );
                                    if let Some(cwd) = port.cwd.as_deref() {
                                        hover.push_str(&format!("\nProcess directory: {cwd}"));
                                    }
                                    if let Some(pane) = pane {
                                        hover.push_str(&format!("\nPane: {}", pane.label));
                                        if let Some(cwd) = pane.cwd.as_deref() {
                                            hover.push_str(&format!("\nProject: {cwd}"));
                                        }
                                    }
                                    response.on_hover_text(hover);
                                }
                            });
                    }
                });
        }

        self.ports.open = open;
        if clear_message {
            self.ports.message = None;
        }
        if let Some(pending) = pending {
            self.ports.pending = Some(pending);
        }
        if let Some(url) = open_url_request {
            self.ports.message = Some(if open_url(&url) {
                format!("Opened {url}")
            } else {
                format!("Could not open {url} with the system browser opener")
            });
        }
        if refresh {
            self.refresh_ports(ctx);
        }
        if !self.ports.open {
            return;
        }

        let pending_before = self.ports.pending.is_some();
        let mut run_action = None;
        if let Some(pending) = self.ports.pending.clone() {
            let mut confirm = false;
            let mut cancel = false;
            let layout = super::viewport::ModalLayout::new(ctx, 480.0);
            let modal =
                egui::Modal::new(egui::Id::unique("repterm-ports-terminate")).show(ctx, |ui| {
                    layout.begin(ui);
                    layout.body(ui, "ports-terminate-body", |ui| {
                        ui.strong("Confirm terminate process");
                        ui.add_space(6.0);
                        for (label, value) in [
                            ("Target", pending.target.clone()),
                            ("Socket", pending.socket.clone()),
                            ("Command", pending.spec.display()),
                            (
                                "Effect",
                                "Sends SIGTERM to the running process that owns this socket."
                                    .to_owned(),
                            ),
                        ] {
                            super::viewport::field_row(ui, label, &value);
                        }
                    });
                    super::viewport::ModalLayout::footer(ui, |ui| {
                        if ui.button("Terminate").clicked() {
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
                self.ports.pending = None;
                run_action = Some(pending);
            } else if cancel {
                self.ports.pending = None;
            }
        }

        if let Some(action) = run_action {
            self.run_termination(action, ctx);
        } else if !pending_before
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.ports.open = false;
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
