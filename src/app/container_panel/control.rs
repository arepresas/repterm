use super::{
    clip_message, App, ContainerResult, ContainerTab, PendingAction, PendingRun, CONTAINER_REFRESH,
    KUBE_REFRESH,
};
use crate::containers;
use egui_term::BackendCommand;
use std::time::Instant;

impl App {
    pub(crate) fn open_container_panel(&mut self, ctx: &egui::Context) {
        self.palette.open = false;
        self.picker = None;
        self.history.palette.open = false;
        self.system.open = false;
        self.ports.open = false;
        self.command_explain.open = false;
        if self.search.open {
            self.search.close();
        }
        self.containers.open = true;
        #[cfg(not(target_os = "linux"))]
        {
            self.containers.unavailable =
                Some("The container and Kubernetes panel is available only on Linux.".to_owned());
        }
        #[cfg(target_os = "linux")]
        {
            self.containers.unavailable = None;
            self.detect_tooling();
            if self.containers.selected_cli.is_some()
                && self.containers.containers.is_empty()
                && !self.containers.containers_loading
            {
                self.refresh_containers(ctx);
            } else if self.containers.selected_cli.is_none() {
                self.containers.containers_error =
                    containers::missing_container_tools_message(&self.containers.available_clis);
            }
            if self.containers.tab == ContainerTab::Kubernetes
                && !self.containers.kube_checked
                && !self.containers.kube_loading
            {
                self.refresh_kube(ctx);
            }
        }
        ctx.request_repaint();
    }

    pub(super) fn detect_tooling(&mut self) {
        let available = containers::available_container_clis();
        let previous = self.containers.selected_cli;
        if previous.is_none_or(|cli| !available.contains(&cli)) {
            self.containers.selected_cli = available.first().copied();
        }
        if previous != self.containers.selected_cli {
            self.containers.request_seq = self.containers.request_seq.wrapping_add(1);
            self.containers.containers_loading = false;
            self.containers.last_container_refresh = None;
            self.containers.containers.clear();
            self.containers.selected_container = None;
            self.containers.containers_error = None;
        }
        self.containers.available_clis = available;
    }

    fn spawn_container<F>(&self, ctx: &egui::Context, task: F) -> Result<(), crate::jobs::JobError>
    where
        F: FnOnce() -> ContainerResult + Send + 'static,
    {
        let tx = self.containers.tx.clone();
        let repaint_ctx = ctx.clone();
        self.jobs
            .submit(move |_| {
                let _ = tx.send(task());
                repaint_ctx.request_repaint();
            })
            .map(|_| ())
    }

    pub(super) fn refresh_containers(&mut self, ctx: &egui::Context) {
        if self.containers.containers_loading {
            return;
        }
        let Some(cli) = self.containers.selected_cli else {
            self.containers.containers.clear();
            self.containers.containers_error =
                containers::missing_container_tools_message(&self.containers.available_clis);
            return;
        };
        let seq = self.containers.request_seq.wrapping_add(1);
        self.containers.request_seq = seq;
        self.containers.containers_loading = true;
        self.containers.containers_error = None;
        self.containers.last_container_refresh = Some(Instant::now());
        if let Err(err) = self.spawn_container(ctx, move || ContainerResult::Containers {
            seq,
            result: containers::list_containers(cli),
        }) {
            log::warn!("container refresh not queued: {err}");
            self.containers.containers_loading = false;
            self.containers.containers_error = Some(err.to_string());
        }
    }

    pub(super) fn refresh_kube(&mut self, ctx: &egui::Context) {
        if self.containers.kube_loading {
            return;
        }
        self.containers.kube_loading = true;
        self.containers.kube_error = None;
        self.containers.pods_error = None;
        self.containers.last_kube_refresh = Some(Instant::now());
        if let Err(err) = self.spawn_container(ctx, || ContainerResult::Kube {
            result: containers::load_kube_target().map(|target| {
                let pods = containers::list_pods(&target);
                (target, pods)
            }),
        }) {
            log::warn!("kubernetes refresh not queued: {err}");
            self.containers.kube_loading = false;
            self.containers.kube_error = Some(err.to_string());
        }
    }

    pub(crate) fn poll_containers(&mut self, ctx: &egui::Context) {
        let results: Vec<ContainerResult> =
            std::iter::from_fn(|| self.containers.rx.try_recv().ok()).collect();
        let mut refresh_after_action = false;
        for result in results {
            match result {
                ContainerResult::Containers { seq, result } => {
                    if seq != self.containers.request_seq {
                        continue;
                    }
                    self.containers.containers_loading = false;
                    match result {
                        Ok(containers) => {
                            if self
                                .containers
                                .selected_container
                                .as_deref()
                                .is_some_and(|target| {
                                    !containers.iter().any(|item| item.target() == target)
                                })
                            {
                                self.containers.selected_container = None;
                            }
                            self.containers.containers = containers;
                            self.containers.containers_error = None;
                        }
                        Err(err) => {
                            self.containers.containers.clear();
                            self.containers.selected_container = None;
                            self.containers.containers_error = Some(err);
                        }
                    }
                }
                ContainerResult::Kube { result } => {
                    self.containers.kube_loading = false;
                    self.containers.kube_checked = true;
                    match result {
                        Ok((target, pods)) => {
                            // Revalidate or auto-fill the pod input on initial
                            // load or when the context/namespace actually
                            // changed; a refresh cycle must not overwrite a pod
                            // name the user intentionally cleared.
                            let target_changed =
                                self.containers.kube.as_ref().is_none_or(|previous| {
                                    previous.context != target.context
                                        || previous.namespace != target.namespace
                                });
                            self.containers.kube = Some(target);
                            self.containers.kube_error = None;
                            match pods {
                                Ok(pods) => {
                                    if target_changed {
                                        let current = self.containers.pod_input.trim();
                                        if !pods.iter().any(|pod| pod.name == current) {
                                            self.containers.pod_input = pods
                                                .first()
                                                .map(|pod| pod.name.clone())
                                                .unwrap_or_default();
                                        }
                                    }
                                    self.containers.pods = pods;
                                    self.containers.pods_error = None;
                                }
                                Err(err) => {
                                    self.containers.pods.clear();
                                    self.containers.pod_input.clear();
                                    self.containers.pods_error = Some(err);
                                }
                            }
                        }
                        Err(err) => {
                            self.containers.kube = None;
                            self.containers.kube_error = Some(err);
                            self.containers.pods.clear();
                            self.containers.pods_error = None;
                        }
                    }
                }
                ContainerResult::Action {
                    command,
                    target,
                    result,
                } => {
                    let message = match result {
                        Ok(output) => {
                            let mut text = format!("Ran `{command}` on target `{target}`");
                            if !output.success {
                                text.push_str(" (command reported failure)");
                            }
                            if !output.text.trim().is_empty() {
                                text.push('\n');
                                text.push_str(output.text.trim());
                            }
                            text
                        }
                        Err(err) => format!("`{command}` failed on target `{target}`: {err}"),
                    };
                    self.containers.message = Some(clip_message(message));
                    refresh_after_action = true;
                }
            }
        }
        if refresh_after_action && self.containers.open {
            self.refresh_containers(ctx);
        }

        if !self.containers.open || self.containers.unavailable.is_some() {
            return;
        }
        match self.containers.tab {
            ContainerTab::Containers => {
                let due = self
                    .containers
                    .last_container_refresh
                    .map(|at| at.elapsed() >= CONTAINER_REFRESH)
                    .unwrap_or(true);
                if due {
                    self.refresh_containers(ctx);
                }
                ctx.request_repaint_after(CONTAINER_REFRESH);
            }
            ContainerTab::Kubernetes => {
                let due = self
                    .containers
                    .last_kube_refresh
                    .map(|at| at.elapsed() >= KUBE_REFRESH)
                    .unwrap_or(true);
                if due {
                    self.refresh_kube(ctx);
                }
                ctx.request_repaint_after(KUBE_REFRESH);
            }
        }
    }

    pub(super) fn open_container_tab(
        &mut self,
        ctx: &egui::Context,
        title: String,
        command: String,
    ) {
        let cwd = self.active_cwd().map(std::path::PathBuf::from);
        match self.tabs.add_at(ctx, cwd, self.prompt_hooks_enabled()) {
            Ok(tab_id) => {
                self.chats.ensure(tab_id);
                self.tabs.set_pane_title(tab_id, title);
                if let Some(pane) = self.tabs.pane_mut(tab_id) {
                    pane.backend.process_command(BackendCommand::Write(
                        format!("{command}\n").into_bytes(),
                    ));
                }
                self.containers.open = false;
                self.containers.message = Some(format!("Opened new tab: `{command}`"));
            }
            Err(err) => {
                self.containers.message = Some(format!("Could not open a new tab: {err}"));
            }
        }
        ctx.request_repaint();
    }

    pub(super) fn run_container_action(&mut self, action: PendingAction, ctx: &egui::Context) {
        match action.run {
            PendingRun::MutateContainer => {
                let command = action.spec.display();
                let target = action.target;
                self.containers.message = Some(format!("Running `{command}` on `{target}`…"));
                let error_message = format!("`{command}` on `{target}`");
                if let Err(err) = self.spawn_container(ctx, move || ContainerResult::Action {
                    command,
                    target,
                    result: containers::execute_action(&action.spec),
                }) {
                    log::warn!("container action not queued: {err}");
                    self.containers.message = Some(format!("Could not run {error_message}: {err}"));
                }
            }
            PendingRun::OpenTab { title } => {
                let command = action.spec.display();
                self.open_container_tab(ctx, title, command);
            }
        }
    }
}
