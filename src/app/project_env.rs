use super::App;
use crate::project_env::{
    self, EnvChange, EnvError, EnvironmentState, LoadedEnvironment, ProjectEnvironment,
    ProjectEnvironmentKind,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

struct LoadingEnvironment {
    seq: u64,
    source: PathBuf,
    label: String,
}

type LoadResult = Result<LoadedEnvironment, EnvError>;

struct LoadedSummary {
    source: PathBuf,
    kind: ProjectEnvironmentKind,
    var_count: usize,
    changes: Vec<EnvChange>,
}

fn loaded_is_stale(
    loaded: Option<&LoadedEnvironment>,
    cwd: Option<&Path>,
    detected: &[ProjectEnvironment],
) -> bool {
    let Some(loaded) = loaded else {
        return false;
    };
    let in_root = cwd.is_some_and(|path| path.starts_with(&loaded.root));
    let still_detected = detected.iter().any(|source| source.file == loaded.source);
    !in_root || !still_detected
}

pub(super) struct ProjectEnvState {
    pub(super) open: bool,
    detected_cwd: Option<PathBuf>,
    pub(super) detected: Vec<ProjectEnvironment>,
    selected: usize,
    loaded: Option<LoadedEnvironment>,
    loading: Option<LoadingEnvironment>,
    error: Option<String>,
    notice: Option<String>,
    seq: u64,
    cancel: Option<Arc<AtomicBool>>,
    tx: Sender<(u64, LoadResult)>,
    rx: Receiver<(u64, LoadResult)>,
}

impl ProjectEnvState {
    pub(super) fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            open: false,
            detected_cwd: None,
            detected: Vec::new(),
            selected: 0,
            loaded: None,
            loading: None,
            error: None,
            notice: None,
            seq: 0,
            cancel: None,
            tx,
            rx,
        }
    }
}

impl App {
    /// Updates the cached detection for the active tab and collects background
    /// load results. Detection is metadata-only and never runs project files.
    pub(super) fn poll_project_env(&mut self, ctx: &egui::Context) {
        let results: Vec<(u64, LoadResult)> =
            std::iter::from_fn(|| self.project_env.rx.try_recv().ok()).collect();
        for (seq, result) in results {
            if seq != self.project_env.seq {
                continue;
            }
            if self
                .project_env
                .loading
                .as_ref()
                .is_none_or(|loading| loading.seq != seq)
            {
                continue;
            }
            self.project_env.loading = None;
            self.project_env.cancel = None;
            match result {
                Ok(loaded) => {
                    let changes = loaded.changes.len();
                    self.project_env.loaded = Some(loaded);
                    self.project_env.error = None;
                    self.project_env.notice = Some(format!(
                        "Loaded {changes} environment change(s). Secrets stay in memory for the new tab only."
                    ));
                }
                Err(EnvError::Cancelled) => {
                    self.project_env.error = None;
                    self.project_env.notice = Some("Environment load cancelled.".to_owned());
                }
                Err(err) => {
                    self.project_env.error = Some(err.to_string());
                    self.project_env.notice = None;
                }
            }
            ctx.request_repaint();
        }

        let cwd = self.project_env_cwd();
        if self.project_env.detected_cwd != cwd {
            self.project_env.detected_cwd = cwd.clone();
            self.project_env.detected = cwd.as_deref().map(project_env::detect).unwrap_or_default();
            self.project_env.selected = 0;
        }
        if loaded_is_stale(
            self.project_env.loaded.as_ref(),
            cwd.as_deref(),
            &self.project_env.detected,
        ) {
            self.project_env.loaded = None;
        }
    }

    pub(super) fn open_project_env(&mut self, ctx: &egui::Context) {
        self.picker = None;
        self.ssh_picker = None;
        self.palette.open = false;
        self.history.palette.open = false;
        if self.search.open {
            self.search.close();
        }
        self.project_env.open = true;
        self.project_env.error = None;
        self.project_env.notice = None;
        self.refresh_project_env_detection();
        ctx.request_repaint();
    }

    fn project_env_cwd(&self) -> Option<PathBuf> {
        self.active_cwd()
            .map(PathBuf::from)
            .or_else(|| {
                self.tabs
                    .active()
                    .and_then(|id| self.tabs.tab_cwd(id).map(PathBuf::from))
            })
            .filter(|path| path.is_dir())
    }

    fn refresh_project_env_detection(&mut self) {
        let cwd = self.project_env_cwd();
        self.project_env.detected_cwd = cwd.clone();
        self.project_env.detected = cwd.as_deref().map(project_env::detect).unwrap_or_default();
        self.project_env.selected = self
            .project_env
            .selected
            .min(self.project_env.detected.len().saturating_sub(1));
        if loaded_is_stale(
            self.project_env.loaded.as_ref(),
            cwd.as_deref(),
            &self.project_env.detected,
        ) {
            self.project_env.loaded = None;
        }
    }

    fn start_project_env_load(&mut self, source: ProjectEnvironment, ctx: &egui::Context) {
        if self.project_env.loading.is_some() {
            return;
        }
        let seq = self.project_env.seq.wrapping_add(1);
        self.project_env.seq = seq;
        let cancel = Arc::new(AtomicBool::new(false));
        self.project_env.cancel = Some(cancel.clone());
        self.project_env.loading = Some(LoadingEnvironment {
            seq,
            source: source.file.clone(),
            label: source.label(),
        });
        self.project_env.error = None;
        self.project_env.notice = None;
        self.project_env.loaded = None;
        let tx = self.project_env.tx.clone();
        let repaint_ctx = ctx.clone();
        let submit = self.jobs.submit(move |_| {
            let result = source.load_with(&cancel, project_env::DEFAULT_TIMEOUT);
            let _ = tx.send((seq, result));
            repaint_ctx.request_repaint();
        });
        if let Err(err) = submit {
            log::warn!("project environment load not queued: {err}");
            self.project_env.loading = None;
            self.project_env.cancel = None;
            self.project_env.error = Some(format!("Could not start environment load: {err}"));
        }
        ctx.request_repaint();
    }

    fn cancel_project_env_load(&mut self) {
        if let Some(cancel) = self.project_env.cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
    }

    fn open_tab_in_environment(&mut self, ctx: &egui::Context) {
        let Some(loaded) = self.project_env.loaded.take() else {
            self.project_env.error = Some("Load an environment first.".to_owned());
            return;
        };
        let cwd = self
            .project_env_cwd()
            .or_else(|| Some(loaded.root.clone()).filter(|path| path.is_dir()));
        match self
            .tabs
            .add_at_with_env(ctx, cwd, self.prompt_hooks_enabled(), Some(&loaded))
        {
            Ok(_) => {
                self.project_env.open = false;
                self.project_env.error = None;
            }
            Err(err) => {
                self.project_env.loaded = Some(loaded);
                self.project_env.error =
                    Some(format!("Could not open a tab in this environment: {err}"));
            }
        }
    }

    fn project_env_label_source(&self) -> Option<&ProjectEnvironment> {
        let detected = &self.project_env.detected;
        let loaded_source = self
            .project_env
            .loaded
            .as_ref()
            .map(|loaded| &loaded.source);
        let loading_source = self
            .project_env
            .loading
            .as_ref()
            .map(|loading| &loading.source);
        loaded_source
            .and_then(|file| detected.iter().find(|source| &source.file == file))
            .or_else(|| {
                loading_source.and_then(|file| detected.iter().find(|source| &source.file == file))
            })
            .or_else(|| detected.first())
    }

    pub(super) fn project_env_palette_label(&self) -> String {
        if let Some(active) = self.tabs.active_environment() {
            return format!(
                "Project environment: {} — {}",
                active.label(),
                active.state.label()
            );
        }
        if let Some(source) = self.project_env_label_source() {
            let state = if self
                .project_env
                .loaded
                .as_ref()
                .is_some_and(|loaded| loaded.source == source.file)
            {
                EnvironmentState::Loaded
            } else if self
                .project_env
                .loading
                .as_ref()
                .is_some_and(|loading| loading.source == source.file)
            {
                EnvironmentState::Loading
            } else {
                EnvironmentState::Detected
            };
            return format!(
                "Project environment: {} — {}",
                source.label(),
                state.label()
            );
        }
        "Project environment…".to_owned()
    }

    pub(super) fn project_env_footer_label(&self) -> Option<String> {
        if let Some(active) = self.tabs.active_environment() {
            return Some(active.badge());
        }
        let source = self.project_env_label_source()?;
        let state = if self
            .project_env
            .loaded
            .as_ref()
            .is_some_and(|loaded| loaded.source == source.file)
        {
            EnvironmentState::Loaded
        } else if self
            .project_env
            .loading
            .as_ref()
            .is_some_and(|loading| loading.source == source.file)
        {
            EnvironmentState::Loading
        } else {
            EnvironmentState::Detected
        };
        Some(format!("env {} {}", source.label(), state.label()))
    }

    pub(super) fn show_project_env(&mut self, ctx: &egui::Context) {
        if !self.project_env.open {
            return;
        }
        let theme = self.theme.clone();
        let detected = self.project_env.detected.clone();
        let selected = self
            .project_env
            .selected
            .min(detected.len().saturating_sub(1));
        let loading = self
            .project_env
            .loading
            .as_ref()
            .map(|loading| (loading.source.clone(), loading.label.clone()));
        let loaded = self
            .project_env
            .loaded
            .as_ref()
            .map(|loaded| LoadedSummary {
                source: loaded.source.clone(),
                kind: loaded.kind,
                var_count: loaded.vars.len(),
                changes: loaded.changes.clone(),
            });
        let active = self.tabs.active_environment().cloned();
        let cancelling = self.project_env.loading.is_some() && self.project_env.cancel.is_none();
        let error = self.project_env.error.clone();
        let notice = self.project_env.notice.clone();
        let cwd = self.active_cwd().or_else(|| {
            self.project_env_cwd()
                .map(|path| path.to_string_lossy().into_owned())
        });
        let mut close = false;
        let mut select = None;
        let mut load = None;
        let mut cancel = false;
        let mut open_tab = false;

        let layout = super::viewport::ModalLayout::new(ctx, 640.0);
        let modal = egui::Modal::new(egui::Id::unique("repterm-project-environment")).show(
            ctx,
            |ui| {
                layout.begin(ui);
                layout.body(ui, "project-env-body", |ui| {
                ui.heading("Project environment");
                ui.weak(format!(
                    "Detected in {}. Detection only checks files; repterm never sources project files automatically.",
                    cwd.as_deref().unwrap_or("no local directory")
                ));
                ui.weak(
                    "Loading runs the exact command shown below only after you choose Load. Sensitive values are redacted and never saved to session files, logs or chat context.",
                );
                ui.separator();

                if detected.is_empty() {
                    ui.label(cwd.as_deref().map_or_else(
                        || "Project environments are available only for local tabs.".to_owned(),
                        |_| {
                            "No supported project environment file was found in this directory or its parents."
                                .to_owned()
                        },
                    ));
                    ui.weak(format!("Supported files: {}.", project_env::SUPPORTED_FILES));
                } else {
                    ui.strong("Detected environments");
                    for (index, source) in detected.iter().enumerate() {
                        let state = if loaded
                            .as_ref()
                            .is_some_and(|loaded| loaded.source == source.file)
                            || active
                                .as_ref()
                                .is_some_and(|active| active.source == source.file)
                        {
                            EnvironmentState::Loaded
                        } else if loading
                            .as_ref()
                            .is_some_and(|(file, _)| *file == source.file)
                        {
                            EnvironmentState::Loading
                        } else {
                            EnvironmentState::Detected
                        };
                        let label = format!(
                            "{} — {}",
                            source.label(),
                            state.label()
                        );
                        let response = ui.selectable_label(index == selected, label);
                        if response.clicked() {
                            select = Some(index);
                        }
                        response.on_hover_text(source.file.display().to_string());
                    }
                }

                if let Some(source) = detected.get(selected) {
                    ui.separator();
                    ui.strong(source.label());
                    ui.label(&source.explanation);
                    super::viewport::field_row(ui, "Command", &source.command_line());
                    super::viewport::field_row(
                        ui,
                        "Directory",
                        &source.root.display().to_string(),
                    );
                    ui.weak(
                        "This can execute project-controlled configuration (for example .envrc or flake.nix). Only load repositories you trust.",
                    );
                    let loading_this = loading
                        .as_ref()
                        .is_some_and(|(file, _)| *file == source.file);
                    if let Some((_, label)) = loading.as_ref().filter(|_| loading_this) {
                        ui.horizontal_wrapped(|ui| {
                            ui.spinner();
                            ui.label(if cancelling {
                                format!("Cancelling {label}…")
                            } else {
                                format!("Running {label}…")
                            });
                            if !cancelling && ui.button("Cancel").clicked() {
                                cancel = true;
                            }
                        });
                    } else {
                        let button = ui.add_enabled(
                            loading.is_none(),
                            egui::Button::new("Load environment"),
                        );
                        let response = button.on_hover_text(if loading.is_some() {
                            "Wait for the running environment load to finish or cancel it"
                        } else {
                            "Runs the command shown above once"
                        });
                        if response.clicked() {
                            load = Some(source.clone());
                        }
                    }
                }

                if let Some(notice) = &notice {
                    ui.separator();
                    ui.weak(notice);
                }
                if let Some(error) = &error {
                    ui.separator();
                    ui.colored_label(theme.del(), error);
                }

                if let Some(loaded) = loaded.as_ref().filter(|loaded| {
                    loading.is_none()
                        && detected
                            .get(selected)
                            .is_some_and(|source| source.file == loaded.source)
                }) {
                    ui.separator();
                    let source_name = loaded
                        .source
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("environment");
                    ui.strong(format!("Loaded {} ({source_name})", loaded.kind.label()));
                    ui.weak(format!(
                        "{} variable(s), {} change(s). Sensitive values are shown as <redacted>.",
                        loaded.var_count,
                        loaded.changes.len()
                    ));
                    if loaded.changes.is_empty() {
                        ui.weak("No environment variable changes were reported.");
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("project-env-changes")
                            .max_height(180.0)
                            .show(ui, |ui| {
                                for change in &loaded.changes {
                                    let line = match &change.value {
                                        Some(_) if change.redacted => {
                                            format!("+ {}=<redacted>", change.name)
                                        }
                                        Some(value) => format!("+ {}={value}", change.name),
                                        None => format!("- {}", change.name),
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(line).monospace(),
                                        )
                                        .wrap(),
                                    );
                                }
                            });
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .button("Open new tab in this environment")
                            .on_hover_text("Starts a fresh shell with these variables; existing tabs are unchanged")
                            .clicked()
                        {
                            open_tab = true;
                        }
                    });
                    ui.weak(
                        "The environment is applied only to the new tab and is not persisted.",
                    );
                }

                });
                super::viewport::ModalLayout::footer(ui, |ui| {
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                    ui.weak("Esc closes");
                });
            },
        );
        if modal.backdrop_response.clicked()
            || ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            close = true;
        }

        if let Some(index) = select {
            self.project_env.selected = index;
        }
        if let Some(source) = load {
            self.start_project_env_load(source, ctx);
        }
        if cancel {
            self.cancel_project_env_load();
        }
        if open_tab {
            self.open_tab_in_environment(ctx);
        }
        if close {
            if self.project_env.loading.take().is_some() {
                self.cancel_project_env_load();
                // Invalidate any in-flight result: a worker that already
                // queued Ok must not store raw values after the dialog
                // closed. Bumping seq makes poll drop it.
                self.project_env.seq = self.project_env.seq.wrapping_add(1);
            }
            // Raw values are only needed while this dialog is open; drop
            // them on close instead of retaining secrets indefinitely.
            self.project_env.loaded = None;
            self.project_env.open = false;
        }
    }
}

// Keep tool kinds listed in one place for the UI and future tests.
const _: [ProjectEnvironmentKind; 3] = ProjectEnvironmentKind::ALL;
