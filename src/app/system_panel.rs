use super::App;
use crate::procs::{self, CommandSpec, ProcessInfo, ServiceUnit, Signal, JOURNAL_PRIORITIES};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

const PROCESS_REFRESH: Duration = Duration::from_secs(3);
const MAX_MESSAGE_CHARS: usize = 4000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SystemTab {
    Processes,
    Services,
    Journal,
}

impl SystemTab {
    const ALL: [Self; 3] = [Self::Processes, Self::Services, Self::Journal];

    fn label(self) -> &'static str {
        match self {
            Self::Processes => "Processes",
            Self::Services => "Services",
            Self::Journal => "Journal",
        }
    }
}

#[derive(Clone)]
enum Refresh {
    Processes,
    Status(String),
}

#[derive(Clone)]
struct PendingAction {
    spec: CommandSpec,
    label: String,
    effect: String,
    refresh: Refresh,
}

enum OutputTarget {
    Status,
    Journal,
}

enum SystemResult {
    Processes(Result<Vec<ProcessInfo>, String>),
    Units(Result<Vec<ServiceUnit>, String>),
    Output {
        target: OutputTarget,
        result: Result<procs::CommandOutput, String>,
    },
    Action {
        command: String,
        result: Result<procs::CommandOutput, String>,
        refresh: Refresh,
    },
}

pub(super) struct SystemState {
    pub(super) open: bool,
    tab: SystemTab,
    process_filter: String,
    processes: Vec<ProcessInfo>,
    process_error: Option<String>,
    process_loading: bool,
    selected_pid: Option<u32>,
    last_refresh: Option<Instant>,
    units: Vec<ServiceUnit>,
    unit_filter: String,
    unit_input: String,
    units_loaded: bool,
    units_loading: bool,
    units_error: Option<String>,
    selected_unit: Option<String>,
    status: String,
    status_error: Option<String>,
    status_loading: bool,
    priority: String,
    since: String,
    journal_lines: usize,
    journal: String,
    journal_error: Option<String>,
    journal_loading: bool,
    pending: Option<PendingAction>,
    message: Option<String>,
    systemd: bool,
    tx: Sender<SystemResult>,
    rx: Receiver<SystemResult>,
}

impl SystemState {
    pub(super) fn new() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self {
            open: false,
            tab: SystemTab::Processes,
            process_filter: String::new(),
            processes: Vec::new(),
            process_error: None,
            process_loading: false,
            selected_pid: None,
            last_refresh: None,
            units: Vec::new(),
            unit_filter: String::new(),
            unit_input: String::new(),
            units_loaded: false,
            units_loading: false,
            units_error: None,
            selected_unit: None,
            status: String::new(),
            status_error: None,
            status_loading: false,
            priority: "info".to_owned(),
            since: "1 hour ago".to_owned(),
            journal_lines: 200,
            journal: String::new(),
            journal_error: None,
            journal_loading: false,
            pending: None,
            message: None,
            systemd: procs::systemd_available(),
            tx,
            rx,
        }
    }
}

impl App {
    pub(super) fn open_system_panel(&mut self, ctx: &egui::Context) {
        #[cfg(not(target_os = "linux"))]
        {
            self.system.open = false;
            self.system.tab = SystemTab::Processes;
            self.system.process_error =
                Some("The Linux process panel is available only on Linux.".to_owned());
            return;
        }
        self.palette.open = false;
        self.picker = None;
        self.history.palette.open = false;
        if self.search.open {
            self.search.close();
        }
        self.ports.open = false;
        self.containers.open = false;
        self.command_explain.open = false;
        self.system.open = true;
        self.system.systemd = procs::systemd_available();
        if self.system.processes.is_empty() && !self.system.process_loading {
            self.refresh_processes(ctx);
        }
        if self.system.tab == SystemTab::Services && !self.system.units_loaded {
            self.load_units(ctx);
        }
        ctx.request_repaint();
    }

    fn spawn_system<F>(&self, ctx: &egui::Context, task: F) -> Result<(), crate::jobs::JobError>
    where
        F: FnOnce() -> SystemResult + Send + 'static,
    {
        let tx = self.system.tx.clone();
        let repaint_ctx = ctx.clone();
        self.jobs
            .submit(move |_| {
                let _ = tx.send(task());
                repaint_ctx.request_repaint();
            })
            .map(|_| ())
    }

    fn refresh_processes(&mut self, ctx: &egui::Context) {
        if self.system.process_loading {
            return;
        }
        self.system.process_loading = true;
        self.system.process_error = None;
        self.system.last_refresh = Some(Instant::now());
        if let Err(err) =
            self.spawn_system(ctx, || SystemResult::Processes(procs::list_processes()))
        {
            log::warn!("process refresh not queued: {err}");
            self.system.process_loading = false;
            self.system.process_error = Some(err.to_string());
        }
    }

    fn load_units(&mut self, ctx: &egui::Context) {
        if !self.system.systemd {
            self.system.units_loaded = true;
            self.system.units_loading = false;
            return;
        }
        if self.system.units_loading {
            return;
        }
        self.system.units_loading = true;
        self.system.units_error = None;
        if let Err(err) =
            self.spawn_system(ctx, || SystemResult::Units(procs::list_service_units()))
        {
            log::warn!("unit load not queued: {err}");
            self.system.units_loading = false;
            self.system.units_error = Some(err.to_string());
        }
    }

    fn load_status(&mut self, ctx: &egui::Context, unit: &str) {
        if self.system.status_loading {
            return;
        }
        let Some(spec) = procs::service_status_command(unit) else {
            self.system.status_error = Some("Enter a valid systemd unit name".to_owned());
            return;
        };
        self.system.status_loading = true;
        self.system.status_error = None;
        self.system.status.clear();
        if let Err(err) = self.spawn_system(ctx, move || SystemResult::Output {
            target: OutputTarget::Status,
            result: spec.output(),
        }) {
            log::warn!("unit status not queued: {err}");
            self.system.status_loading = false;
            self.system.status_error = Some(err.to_string());
        }
    }

    fn load_journal(&mut self, ctx: &egui::Context) {
        if self.system.journal_loading {
            return;
        }
        let unit = self.system.unit_input.trim();
        if !unit.is_empty() && !procs::valid_unit(unit) {
            self.system.journal_error = Some("Enter a valid systemd unit name".to_owned());
            return;
        }
        if !self.system.since.trim().is_empty() && !procs::valid_since(&self.system.since) {
            self.system.journal_error =
                Some("Time filter contains unsupported characters".to_owned());
            return;
        }
        let Some(spec) = procs::journal_command(
            (!unit.is_empty()).then_some(unit),
            &self.system.priority,
            &self.system.since,
            self.system.journal_lines,
        ) else {
            self.system.journal_error = Some("Check the journal filters".to_owned());
            return;
        };
        self.system.journal_loading = true;
        self.system.journal_error = None;
        if let Err(err) = self.spawn_system(ctx, move || SystemResult::Output {
            target: OutputTarget::Journal,
            result: spec.output(),
        }) {
            log::warn!("journal load not queued: {err}");
            self.system.journal_loading = false;
            self.system.journal_error = Some(err.to_string());
        }
    }

    pub(super) fn poll_system(&mut self, ctx: &egui::Context) {
        let results: Vec<SystemResult> =
            std::iter::from_fn(|| self.system.rx.try_recv().ok()).collect();
        for result in results {
            match result {
                SystemResult::Processes(result) => {
                    self.system.process_loading = false;
                    match result {
                        Ok(processes) => {
                            if self
                                .system
                                .selected_pid
                                .is_some_and(|pid| !processes.iter().any(|p| p.pid == pid))
                            {
                                self.system.selected_pid = None;
                            }
                            self.system.processes = processes;
                            self.system.process_error = None;
                        }
                        Err(err) => self.system.process_error = Some(err),
                    }
                }
                SystemResult::Units(result) => {
                    self.system.units_loading = false;
                    self.system.units_loaded = true;
                    match result {
                        Ok(units) => {
                            if self
                                .system
                                .selected_unit
                                .as_ref()
                                .is_some_and(|name| !units.iter().any(|unit| &unit.name == name))
                            {
                                self.system.selected_unit = None;
                            }
                            self.system.units = units;
                            self.system.units_error = None;
                        }
                        Err(err) => self.system.units_error = Some(err),
                    }
                }
                SystemResult::Output { target, result } => match target {
                    OutputTarget::Status => {
                        self.system.status_loading = false;
                        match result {
                            Ok(output) => {
                                self.system.status = output.text;
                                self.system.status_error = None;
                            }
                            Err(err) => self.system.status_error = Some(err),
                        }
                    }
                    OutputTarget::Journal => {
                        self.system.journal_loading = false;
                        match result {
                            Ok(output) => {
                                self.system.journal = output.text;
                                self.system.journal_error = None;
                            }
                            Err(err) => self.system.journal_error = Some(err),
                        }
                    }
                },
                SystemResult::Action {
                    command,
                    result,
                    refresh,
                } => {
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
                    self.system.message = Some(clip_message(message));
                    match refresh {
                        Refresh::Processes => self.refresh_processes(ctx),
                        Refresh::Status(unit) => {
                            self.system.units_loaded = false;
                            self.load_units(ctx);
                            self.load_status(ctx, &unit);
                        }
                    }
                }
            }
        }

        if self.system.open && self.system.tab == SystemTab::Processes && super::window_active(ctx)
        {
            let due = self
                .system
                .last_refresh
                .map(|at| at.elapsed() >= PROCESS_REFRESH)
                .unwrap_or(true);
            if due {
                self.refresh_processes(ctx);
            }
            ctx.request_repaint_after(PROCESS_REFRESH);
        }
    }

    fn run_system_action(&mut self, action: PendingAction, ctx: &egui::Context) {
        let command = action.spec.display();
        self.system.message = Some(format!("Running `{command}`…"));
        let error_command = command.clone();
        if let Err(err) = self.spawn_system(ctx, move || SystemResult::Action {
            command,
            result: action.spec.output(),
            refresh: action.refresh,
        }) {
            log::warn!("system action not queued: {err}");
            self.system.message = Some(format!("Could not run `{error_command}`: {err}"));
        }
    }

    pub(super) fn show_system_panel(&mut self, ctx: &egui::Context) {
        if !self.system.open {
            return;
        }
        let theme = self.theme.clone();
        let window_active = super::window_active(ctx);
        let mut open = true;
        let mut refresh = false;
        let mut load_units = false;
        let mut load_status = None;
        let mut load_journal = false;
        let mut pending = None;
        let mut select_unit = None;
        let mut clear_message = false;

        {
            let system = &mut self.system;
            super::viewport::fit_window(
                egui::Window::new("Linux processes and services")
                    .id(egui::Id::unique("repterm-system-panel"))
                    .open(&mut open)
                    .resizable(true),
                ctx,
                [760.0, 540.0],
                [560.0, 220.0],
            )
                .show(ctx, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for tab in SystemTab::ALL {
                            if ui
                                .selectable_label(system.tab == tab, tab.label())
                                .clicked()
                            {
                                system.tab = tab;
                                if tab == SystemTab::Services && !system.units_loaded {
                                    load_units = true;
                                }
                            }
                        }
                        if ui.button("Refresh").clicked() {
                            match system.tab {
                                SystemTab::Processes => refresh = true,
                                SystemTab::Services => load_units = true,
                                SystemTab::Journal => load_journal = true,
                            }
                        }
                    });
                    ui.separator();

                    match system.tab {
                        SystemTab::Processes => {
                            ui.horizontal_wrapped(|ui| {
                                ui.label("Filter");
                                let width = ui.available_width().min(260.0);
                                ui.add(
                                    egui::TextEdit::singleline(&mut system.process_filter)
                                        .hint_text("pid, user, name or command")
                                        .desired_width(width),
                                );
                                if window_active && system.process_loading {
                                    ui.spinner();
                                }
                            });
                            ui.horizontal_wrapped(|ui| {
                                if let Some(pid) = system.selected_pid {
                                    if let Some(process) =
                                        system.processes.iter().find(|p| p.pid == pid)
                                    {
                                        ui.strong(format!("#{} {}", process.pid, process.name));
                                        ui.weak(format!(
                                            "CPU {:.1}% · MEM {:.1}% · {}",
                                            process.cpu, process.mem, process.state
                                        ));
                                        let protected = pid <= 1;
                                        if ui
                                            .add_enabled(
                                                !protected,
                                                egui::Button::new(Signal::Term.label()),
                                            )
                                            .on_hover_text("Sends SIGTERM after confirmation")
                                            .clicked()
                                        {
                                            if let Some(spec) =
                                                procs::process_signal_command(pid, Signal::Term)
                                            {
                                                pending = Some(PendingAction {
                                                    spec,
                                                    label: format!(
                                                        "Terminate process {pid} ({})",
                                                        process.name
                                                    ),
                                                    effect: "Sends SIGTERM to the selected process."
                                                        .to_owned(),
                                                    refresh: Refresh::Processes,
                                                });
                                            }
                                        }
                                        if ui
                                            .add_enabled(
                                                !protected,
                                                egui::Button::new(Signal::Kill.label()),
                                            )
                                            .on_hover_text("Sends SIGKILL after confirmation")
                                            .clicked()
                                        {
                                            if let Some(spec) =
                                                procs::process_signal_command(pid, Signal::Kill)
                                            {
                                                pending = Some(PendingAction {
                                                    spec,
                                                    label: format!(
                                                        "Force kill process {pid} ({})",
                                                        process.name
                                                    ),
                                                    effect: "Sends SIGKILL; unsaved state is lost."
                                                        .to_owned(),
                                                    refresh: Refresh::Processes,
                                                });
                                            }
                                        }
                                        if protected {
                                            ui.weak("Init is protected");
                                        }
                                    } else {
                                        ui.weak("Selected process is no longer running");
                                    }
                                } else {
                                    ui.weak("Select a process to inspect or terminate it.");
                                }
                            });
                            ui.separator();
                            if let Some(err) = &system.process_error {
                                ui.colored_label(theme.del(), err);
                            }
                            let filtered =
                                procs::filter_processes(&system.processes, &system.process_filter);
                            let rows = procs::process_tree(&filtered);
                            if system.process_loading && system.processes.is_empty() {
                                ui.weak("Loading processes…");
                            } else if rows.is_empty() {
                                ui.weak(if system.processes.is_empty() {
                                    "No processes available on this system."
                                } else {
                                    "No processes match the filter."
                                });
                            } else {
                                ui.horizontal(|ui| {
                                    ui.add_space(24.0);
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(
                                                "PID      USER        CPU%  MEM%  STATE  NAME / depth",
                                            )
                                            .weak()
                                            .small(),
                                        )
                                        .truncate(),
                                    );
                                });
                                egui::ScrollArea::both()
                                    .id_salt("system-processes")
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        for row in rows {
                                            let process = &row.process;
                                            ui.horizontal(|ui| {
                                                ui.add_space(row.depth as f32 * 14.0);
                                                let selected =
                                                    system.selected_pid == Some(process.pid);
                                                let label = format!(
                                                    "{:>6}  {:<10} {:>5.1} {:>5.1}  {:<5} {}",
                                                    process.pid,
                                                    process.user,
                                                    process.cpu,
                                                    process.mem,
                                                    process.state,
                                                    process.name
                                                );
                                                let response = ui.selectable_label(
                                                    selected,
                                                    egui::RichText::new(label).monospace(),
                                                );
                                                if response.clicked() {
                                                    system.selected_pid = Some(process.pid);
                                                }
                                                response.on_hover_text(&process.command);
                                            });
                                        }
                                    });
                            }
                        }
                        SystemTab::Services => {
                            if !system.systemd {
                                ui.colored_label(
                                    theme.warn(),
                                    "systemd is not available on this host. Process inspection still works.",
                                );
                                ui.weak(
                                    "Service actions need a booted systemd init system (/run/systemd/system).",
                                );
                            } else {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label("Filter");
                                    let width = ui.available_width().min(220.0);
                                    ui.add(
                                        egui::TextEdit::singleline(&mut system.unit_filter)
                                            .hint_text("unit or description")
                                            .desired_width(width),
                                    );
                                    if window_active && system.units_loading {
                                        ui.spinner();
                                    }
                                });
                                ui.horizontal_wrapped(|ui| {
                                    ui.label("Unit");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut system.unit_input)
                                            .hint_text("sshd.service")
                                            .desired_width(180.0),
                                    );
                                    let valid = procs::valid_unit(&system.unit_input);
                                    if ui
                                        .add_enabled(valid, egui::Button::new("Show status"))
                                        .clicked()
                                    {
                                        load_status = Some(system.unit_input.trim().to_owned());
                                    }
                                    if ui
                                        .add_enabled(valid, egui::Button::new("Restart service"))
                                        .on_hover_text("Asks for confirmation first")
                                        .clicked()
                                    {
                                        let unit = system.unit_input.trim();
                                        if let Some(spec) = procs::service_restart_command(unit) {
                                            pending = Some(PendingAction {
                                                spec,
                                                label: format!("Restart {unit}"),
                                                effect: "Restarts the selected systemd service."
                                                    .to_owned(),
                                                refresh: Refresh::Status(unit.to_owned()),
                                            });
                                        }
                                    }
                                });
                                if let Some(err) = &system.units_error {
                                    ui.colored_label(theme.del(), err);
                                }
                                ui.separator();
                                let units =
                                    procs::filter_units(&system.units, &system.unit_filter);
                                if system.units_loading && system.units.is_empty() {
                                    ui.weak("Loading services…");
                                } else if units.is_empty() {
                                    ui.weak(if system.units.is_empty() {
                                        "No services reported by systemd."
                                    } else {
                                        "No services match the filter."
                                    });
                                } else {
                                    egui::ScrollArea::both()
                                        .id_salt("system-services")
                                        .max_height(180.0)
                                        .auto_shrink([false, false])
                                        .show(ui, |ui| {
                                            for unit in units {
                                                let selected = system
                                                    .selected_unit
                                                    .as_ref()
                                                    .is_some_and(|name| name == &unit.name);
                                                let label = format!(
                                                    "{:<32} {:<8} {}",
                                                    unit.name, unit.active, unit.sub
                                                );
                                                let response = ui.selectable_label(
                                                    selected,
                                                    egui::RichText::new(label).monospace(),
                                                );
                                                if response.clicked() {
                                                    select_unit = Some(unit.name.clone());
                                                }
                                                response.on_hover_text(&unit.description);
                                            }
                                        });
                                }
                                ui.separator();
                                ui.strong("Status");
                                if system.status_loading {
                                    ui.weak("Loading status…");
                                }
                                if let Some(err) = &system.status_error {
                                    ui.colored_label(theme.del(), err);
                                } else if system.status.is_empty() {
                                    ui.weak("Select a unit and choose Show status.");
                                } else {
                                    egui::ScrollArea::both()
                                        .id_salt("system-status")
                                        .max_height(180.0)
                                        .auto_shrink([false, false])
                                        .show(ui, |ui| {
                                            ui.monospace(system.status.as_str());
                                        });
                                }
                            }
                        }
                        SystemTab::Journal => {
                            if !system.systemd {
                                ui.colored_label(
                                    theme.warn(),
                                    "systemd is not available on this host, so journalctl cannot read the system journal.",
                                );
                                ui.weak(
                                    "Run repterm on a host booted with systemd to inspect unit logs.",
                                );
                            } else {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label("Unit");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut system.unit_input)
                                            .hint_text("all units")
                                            .desired_width(180.0),
                                    );
                                    ui.label("Priority");
                                    egui::ComboBox::from_id_salt("system-journal-priority")
                                        .selected_text(system.priority.as_str())
                                        .show_ui(ui, |ui| {
                                            for priority in JOURNAL_PRIORITIES {
                                                ui.selectable_value(
                                                    &mut system.priority,
                                                    (*priority).to_owned(),
                                                    *priority,
                                                );
                                            }
                                        });
                                    ui.label("Since");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut system.since)
                                            .hint_text("1 hour ago")
                                            .desired_width(130.0),
                                    );
                                    ui.label("Lines");
                                    ui.add(
                                        egui::DragValue::new(&mut system.journal_lines)
                                            .range(1..=5000)
                                            .speed(10),
                                    );
                                    if ui.button("Load journal").clicked() {
                                        load_journal = true;
                                    }
                                    if window_active && system.journal_loading {
                                        ui.spinner();
                                    }
                                });
                                if !system.since.trim().is_empty()
                                    && !procs::valid_since(&system.since)
                                {
                                    ui.colored_label(
                                        theme.warn(),
                                        "Time filter contains unsupported characters.",
                                    );
                                }
                                if let Some(err) = &system.journal_error {
                                    ui.colored_label(theme.del(), err);
                                }
                                ui.separator();
                                if system.journal_loading && system.journal.is_empty() {
                                    ui.weak("Loading journal…");
                                } else if system.journal.is_empty() {
                                    ui.weak(
                                        "No journal loaded. Choose filters and select Load journal.",
                                    );
                                } else {
                                    egui::ScrollArea::both()
                                        .id_salt("system-journal")
                                        .auto_shrink([false, false])
                                        .show(ui, |ui| {
                                            ui.monospace(system.journal.as_str());
                                        });
                                }
                            }
                        }
                    }

                    if let Some(message) = &system.message {
                        ui.separator();
                        ui.horizontal_wrapped(|ui| {
                            ui.strong("Last action");
                            if ui.small_button("Dismiss").clicked() {
                                clear_message = true;
                            }
                        });
                        egui::ScrollArea::vertical()
                            .id_salt("system-message")
                            .max_height(80.0)
                            .show(ui, |ui| {
                                ui.monospace(message);
                            });
                    }
                });
        }

        self.system.open = open;
        if clear_message {
            self.system.message = None;
        }
        if let Some(unit) = select_unit {
            self.system.selected_unit = Some(unit.clone());
            self.system.unit_input = unit;
        }
        if let Some(pending) = pending {
            self.system.pending = Some(pending);
        }
        if refresh {
            self.refresh_processes(ctx);
        }
        if load_units {
            self.load_units(ctx);
        }
        if let Some(unit) = load_status {
            self.load_status(ctx, &unit);
        }
        if load_journal {
            self.load_journal(ctx);
        }
        if !self.system.open {
            return;
        }

        let pending_before = self.system.pending.is_some();
        let mut run_action = None;
        if let Some(pending) = self.system.pending.clone() {
            let mut confirm = false;
            let mut cancel = false;
            let layout = super::viewport::ModalLayout::new(ctx, 480.0);
            let modal =
                egui::Modal::new(egui::Id::unique("repterm-system-action")).show(ctx, |ui| {
                    layout.begin(ui);
                    layout.body(ui, "system-action-body", |ui| {
                        ui.strong("Confirm system action");
                        ui.add_space(6.0);
                        for (label, value) in [
                            ("Action", pending.label.clone()),
                            ("Command", pending.spec.display()),
                            ("Effect", pending.effect.clone()),
                        ] {
                            super::viewport::field_row(ui, label, &value);
                        }
                    });
                    super::viewport::ModalLayout::footer(ui, |ui| {
                        if ui.button("Run").clicked() {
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
                self.system.pending = None;
                run_action = Some(pending);
            } else if cancel {
                self.system.pending = None;
            }
        }

        if let Some(action) = run_action {
            self.run_system_action(action, ctx);
        } else if !pending_before
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.system.open = false;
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
