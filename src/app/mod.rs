mod appearance;
mod block_ui;
mod chat;
mod chat_ui;
mod command_explain;
mod command_preview;
mod container_panel;
mod context;
mod exec_run;
mod footer;
mod git_panel;
mod history_palette;
mod init;
mod keymap;
mod log_follow_ui;
mod palette;
mod pane_actions;
mod ports_panel;
mod problems;
mod project_env;
mod recording;
mod search;
mod search_ui;
mod session;
mod settings;
mod shortcuts;
mod ssh_picker;
mod system_panel;
mod tab_bar;
mod terminal_panel;
mod titles;
mod tools_turn;
mod viewport;
mod workflow_ui;

pub use chat::ChatState;
use chat::ChatStore;
#[allow(unused_imports)]
pub use tools_turn::{PermissionDecision, PermissionRequest, ToolTurn};

use crate::events::{classify, Action};
use crate::fonts::FontCatalog;
use crate::gitinfo::{BranchInfo, RepoStatus};
use crate::notifications;
use crate::persistence::SessionState;
use crate::session::SessionStats;
use crate::settings::Settings;
use crate::tabs::Tabs;
use crate::theme::Theme;
use crate::tools::PermissionKey;
use crate::workflows::Workflow;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Receiver;

use footer::FOOTER_MIN_WIDTH;
use git_panel::{show_repo_bar, ChangesState, DiffKey, Picker};
use history_palette::HistoryState;
use keymap::apply_action;
use palette::PaletteState;
use search::SearchState;
use settings::SettingsForm;
use tools_turn::permission_pending;

pub struct App {
    tabs: Tabs,
    repo: Option<RepoStatus>,
    repo_path: Option<String>,
    probe_tx: std::sync::mpsc::Sender<(String, RepoStatus)>,
    probe_rx: std::sync::mpsc::Receiver<(String, RepoStatus)>,
    probing: bool,
    last_probe: Option<std::time::Instant>,
    picker: Option<Picker>,
    branch_tx: std::sync::mpsc::Sender<(String, Vec<BranchInfo>)>,
    branch_rx: std::sync::mpsc::Receiver<(String, Vec<BranchInfo>)>,
    changes: HashMap<u64, ChangesState>,
    diff_tx: std::sync::mpsc::Sender<(u64, DiffKey, Vec<String>)>,
    diff_rx: std::sync::mpsc::Receiver<(u64, DiffKey, Vec<String>)>,
    chats: ChatStore,
    chat_focus: bool,
    settings: Settings,
    themes: Vec<Theme>,
    theme: Theme,
    fonts: FontCatalog,
    applied_font: Option<String>,
    settings_open: bool,
    settings_form: SettingsForm,
    settings_snapshot: Option<Settings>,
    notification_focus_tx: std::sync::mpsc::Sender<u64>,
    notification_focus_rx: std::sync::mpsc::Receiver<u64>,
    session_id: String,
    inline_agent_open: bool,
    agent_conversation: bool,
    agent_pane: Option<u64>,
    agent_typed: String,
    agent_output_committed: bool,
    agent_history: Vec<String>,
    model_rx: Option<Receiver<Result<Vec<String>, String>>>,
    model_cancel: Option<crate::jobs::CancelFlag>,
    model_list: Option<Vec<String>>,
    model_error: Option<String>,
    models_loading: bool,
    allowed_tools: HashSet<PermissionKey>,
    /// Raw active directory, compared to clear grants on cd or tab changes
    /// without canonicalizing on every frame.
    allowed_tools_raw: Option<std::path::PathBuf>,
    /// Active tab when the path grants were created; a tab switch clears them
    /// even when both tabs share the same directory.
    allowed_tools_tab: Option<u64>,
    copy_toast: Option<std::time::Instant>,
    stats: SessionStats,
    pane_prefix: bool,
    pending_close_pane: Option<u64>,
    pending_command_preview: Option<command_preview::PendingCommandPreview>,
    search: SearchState,
    search_anchor: Option<egui::Rect>,
    problems: problems::ProblemsState,
    session: SessionState,
    workspace: String,
    crash_snapshot: Option<SessionState>,
    restore_failed: bool,
    lock_notice: Option<String>,
    session_warning: Option<String>,
    instance_lock: Option<std::fs::File>,
    last_autosave: Option<std::time::Instant>,
    exit_saved: bool,
    palette: PaletteState,
    history: HistoryState,
    workflows: Vec<Workflow>,
    workflow_preview: Option<workflow_ui::WorkflowPreview>,
    ssh_picker: Option<ssh_picker::SshPickerState>,
    system: system_panel::SystemState,
    command_explain: command_explain::CommandExplainState,
    ports: ports_panel::PortsState,
    containers: container_panel::ContainerState,
    project_env: project_env::ProjectEnvState,
    recordings: HashMap<u64, recording::ActiveRecording>,
    recording_review: Option<recording::RecordingReview>,
    recording_notice: Option<(String, std::time::Instant)>,
    /// Dedicated bounded worker for Git probes, branches, and diffs.
    git_jobs: crate::jobs::SingleWorker,
    /// Bounded pool for other non-PTY background work.
    jobs: crate::jobs::JobPool,
    frame_trace: Option<FrameTrace>,
}

/// Optional per-frame timestamp trace for measuring frame cadence in a live
/// window. Disabled unless the `REPTERM_FRAME_TRACE` environment variable is
/// set.
struct FrameTrace {
    file: std::fs::File,
    start: std::time::Instant,
}

impl FrameTrace {
    fn from_env() -> Option<Self> {
        let path = std::env::var_os("REPTERM_FRAME_TRACE")?;
        let file = std::fs::File::create(path).ok()?;
        Some(Self {
            file,
            start: std::time::Instant::now(),
        })
    }

    fn tick(&self) {
        use std::io::Write;
        let mut file = &self.file;
        let _ = writeln!(file, "{}", self.start.elapsed().as_micros());
    }
}
impl App {
    fn add_tab(&mut self, ctx: &egui::Context) {
        let prompt_hooks = self.prompt_hooks_enabled();
        match self.tabs.add(ctx, prompt_hooks) {
            Ok(id) => self.chats.ensure(id),
            Err(err) => log::error!("failed to add tab: {err}"),
        }
        self.append_live_session_notices();
    }
    fn cwd_for_tab(&self, id: u64) -> Option<String> {
        // A remote path must never reach a local file, git or link operation.
        if self.tabs.tab_remote(id).is_some() {
            return None;
        }
        let title = self.tabs.title(id)?;
        titles::pane_cwd_from_title(title, std::env::var("HOME").ok().as_deref())
            .map(|path| path.to_string_lossy().into_owned())
    }
    fn active_cwd(&self) -> Option<String> {
        let id = self.tabs.active()?;
        self.cwd_for_tab(id)
    }

    fn sandbox_config(&self) -> crate::sandbox::SandboxConfig {
        crate::sandbox::SandboxConfig {
            required: self.settings.agent_sandbox,
            network: self.settings.agent_sandbox_network,
            env: self.settings.agent_sandbox_env.clone(),
        }
    }

    /// Prompt OSC 133 hooks feed command blocks, exec capture, and
    /// notifications. Command blocks are always available, so the hooks are
    /// installed even when desktop notifications and execute mode are off.
    fn prompt_hooks_enabled(&self) -> bool {
        true
    }

    fn poll_notifications(&mut self, ctx: &egui::Context) {
        while let Ok(pane_id) = self.notification_focus_rx.try_recv() {
            self.tabs.focus_pane(pane_id);
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint();
        }
        let threshold = self
            .settings
            .notify_threshold_secs
            .map(std::time::Duration::from_secs);
        let now = std::time::Instant::now();
        let hook_delay = self.tabs.pump_pending_hooks(now);
        for task in self.tabs.poll_tasks(threshold, now) {
            self.notify_task(task);
        }
        // Marker probes wait for OpenSSH to finish any authentication prompt;
        // keep repainting until the next attempt while remote output is quiet.
        let probe_delay = self.tabs.pump_remote_probes(now);
        if let Some(delay) = [probe_delay, hook_delay].into_iter().flatten().min() {
            ctx.request_repaint_after(delay);
        }
        for command in self.tabs.take_recent_commands() {
            if self.settings.history_suggestions {
                self.history.record(&command);
            }
        }
    }

    fn notify_task(&self, task: notifications::TaskFinished) {
        let detail = task.detail.clone();
        notifications::show(
            task,
            detail,
            self.settings.focus_on_notification_click,
            self.notification_focus_tx.clone(),
        );
    }
}

/// Single-quote a path for `sh -c`/`bash -c` injection.
pub(super) fn shell_quote(path: &std::path::Path) -> String {
    format!(
        "'{}'",
        path.as_os_str().to_string_lossy().replace('\'', "'\\''")
    )
}

impl Drop for App {
    fn drop(&mut self) {
        self.jobs.shutdown();
        self.git_jobs.shutdown();
    }
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // The terminal paints its own background so it can fade to the desktop
        // when opacity is below 1. Keep fully opaque areas on the theme color
        // instead of eframe's translucent dark default.
        if self.settings.opacity < 1.0 {
            egui::Color32::TRANSPARENT.to_normalized_gamma_f32()
        } else {
            self.theme.background().to_normalized_gamma_f32()
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if let Some(trace) = &self.frame_trace {
            trace.tick();
        }
        let ctx = ui.ctx().clone();
        let ctx = &ctx;
        self.apply_appearance(ctx);
        self.tabs.set_terminal_images(self.settings.terminal_images);
        self.tabs.set_live_sessions(
            self.settings.live_sessions
                && self.settings.remember_session
                && self.instance_lock.is_some()
                && self.crash_snapshot.is_none(),
        );
        if ctx.input(|i| i.viewport().close_requested()) {
            if !self.exit_saved {
                if self.crash_snapshot.is_none() {
                    self.write_session(true);
                }
                self.exit_saved = true;
            }
            // Reject new background work and drop queued jobs; detached workers
            // must never keep the process alive on exit.
            self.jobs.shutdown();
            self.git_jobs.shutdown();
            if !self.settings.remember_session || !self.settings.live_sessions {
                // No workspace will be saved or reattached with live sessions
                // enabled, so do not leave unreachable tmux sessions behind.
                self.tabs.close_all_live_sessions();
                // Only sweep workspaces this instance owns; another live
                // repterm instance may still be attached to the rest.
                for (name, workspace) in &self.session.workspaces {
                    if (self.instance_lock.is_some() && name == &self.workspace)
                        || (self.instance_lock.is_none()
                            && crate::persistence::workspace_is_unlocked(name))
                    {
                        crate::tabs::kill_live_sessions_in_workspace(workspace);
                    }
                }
                if let Some(snapshot) = self.crash_snapshot.as_ref() {
                    for (name, workspace) in &snapshot.workspaces {
                        if (self.instance_lock.is_some() && name == &self.workspace)
                            || (self.instance_lock.is_none()
                                && crate::persistence::workspace_is_unlocked(name))
                        {
                            crate::tabs::kill_live_sessions_in_workspace(workspace);
                        }
                    }
                }
            } else if self.instance_lock.is_none() || self.crash_snapshot.is_some() {
                // No saved layout will reattach the current tabs' sessions.
                self.tabs.close_all_live_sessions();
            }
            self.tabs.clear();
            self.chats.clear();
            return;
        }
        self.show_crash_banner(ui);
        self.show_session_notice(ui);
        self.show_lock_notice(ui);

        let pre_key = self.capture_pre_key_prompt(ctx);

        // Invalidate the idle-prompt snapshot before the shell shortcuts and
        // tool loop read it: a key pressed in the same frame must mark the
        // active pane busy before previews or history actions inspect it.
        // Over-marking (e.g. keys typed into the chat box) only pauses
        // automatic actions until the prompt screen matches again, while
        // under-marking would treat a half-typed command as idle.
        if user_input_event(ctx) {
            if let Some(pane_id) = self.tabs.active_pane_id() {
                self.tabs.note_user_input(pane_id);
            }
        }
        self.expire_tool_grants();
        self.sync_chats(ctx);
        self.poll_chat(ctx);
        self.commit_agent_output();

        // A code-block approval is bound to the pane it displayed. If the user
        // changes panes while the card is open, deny it instead of running the
        // command in a different directory. Approvals in other tabs stay with
        // those tabs and are never inspected from here.
        let pending_exec_orphaned = self
            .chat()
            .and_then(|chat| chat.pending_exec.as_ref())
            .is_some_and(|pending| {
                !self.tabs.has_pane(pending.pane_id)
                    || self.tabs.tab_for_pane(pending.pane_id) != self.tabs.active()
                    || self.tabs.active_pane_id() != Some(pending.pane_id)
            });
        if pending_exec_orphaned {
            self.deny_pending_exec(ctx);
        }

        let pending_exec = self.chat().is_some_and(|chat| chat.pending_exec.is_some());
        let permission_pending = self.chat().is_some_and(|chat| {
            permission_pending(chat.turn.as_ref()) || chat.pending_exec.is_some()
        });
        let command_preview_pending = self.pending_command_preview.is_some();
        let pending_close = self.pending_close_pane.is_some() || self.recording_review.is_some();
        let workflow_preview_open = self.workflow_preview.is_some();
        let ssh_picker_open = self.ssh_picker.is_some();
        let project_env_open = self.project_env.open;
        let system_open = self.system.open
            || self.ports.open
            || self.containers.open
            || self.command_explain.open;

        let log_follow_open = self.tabs.active_log_follow_active();
        let search_can_open = !self.tabs.chat_open()
            && !self.settings_open
            && self.picker.is_none()
            && !ssh_picker_open
            && !project_env_open
            && !self.palette.open
            && !self.history.palette.open
            && !workflow_preview_open
            && !system_open
            && !permission_pending
            && !command_preview_pending
            && !pending_close
            && !log_follow_open
            && self.tabs.active().is_some();
        if self.search.open
            && (self.tabs.chat_open()
                || self.settings_open
                || self.picker.is_some()
                || ssh_picker_open
                || project_env_open
                || self.palette.open
                || self.history.palette.open
                || workflow_preview_open
                || system_open
                || log_follow_open
                || permission_pending
                || command_preview_pending
                || pending_close)
        {
            self.search.close();
        }
        self.handle_search_keys(ctx, search_can_open);
        self.update_search(ctx);
        let search_open = self.search.open;

        self.handle_palette_shortcut(
            ctx,
            &pre_key,
            search_open,
            permission_pending || command_preview_pending,
            pending_close,
            workflow_preview_open,
            ssh_picker_open,
            project_env_open,
            system_open,
        );

        let terminal_focused = !self.tabs.chat_open()
            && !self.settings_open
            && self.picker.is_none()
            && !ssh_picker_open
            && !project_env_open
            && !permission_pending
            && !command_preview_pending
            && !pending_close
            && !search_open
            && !self.palette.open
            && !self.history.palette.open
            && !workflow_preview_open
            && !system_open
            && !log_follow_open
            && self.tabs.active().is_some();
        let shortcut = self.handle_terminal_shortcuts(
            ctx,
            terminal_focused,
            pending_exec,
            permission_pending,
            pending_close,
            workflow_preview_open,
            ssh_picker_open,
            project_env_open,
            system_open,
        );
        if shortcut.close_window {
            return;
        }
        self.maybe_intercept_command_preview(ctx, terminal_focused);
        let command_preview_pending = self.pending_command_preview.is_some();

        self.poll_repo(ctx);
        self.poll_notifications(ctx);
        self.poll_exec(ctx);
        let now = std::time::Instant::now();
        self.chats.sync_busy_clocks(now);
        if self.chats.any_busy() && window_active(ctx) {
            // Animate the busy indicator only while a turn is active; idle
            // frames stay event-driven.
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        self.poll_system(ctx);
        self.poll_ports(ctx);
        self.poll_containers(ctx);
        self.poll_log_follow(ctx);
        self.poll_project_env(ctx);
        self.poll_recordings(ctx);
        self.poll_command_explain(ctx);

        let events: Vec<_> = self.tabs.try_iter().take(256).collect();
        let theme = self.theme.clone();
        for (id, event) in events {
            if self.search.open && self.search.pane_id == Some(id) && !self.search.dirty {
                // Grid line indices shift as output scrolls; refresh the
                // snapshot once output settles instead of showing stale dots.
                // Do not push back a pending query edit.
                self.search.mark_dirty();
            }
            match classify(&event) {
                // A shell can disappear while a long command is running; use its
                // exit status as the terminal-side fallback when no OSC marker
                // reached the event file.
                Action::ChildExited(code) => {
                    self.tabs.mark_pane_exited(id, code);
                    let threshold = self
                        .settings
                        .notify_threshold_secs
                        .map(std::time::Duration::from_secs);
                    if let Some(task) =
                        self.tabs
                            .finish_task(id, code, std::time::Instant::now(), threshold)
                    {
                        self.notify_task(task);
                    }
                }
                action => {
                    if apply_action(action, ctx, id, &mut self.tabs, &theme) {
                        self.take_copy_commands(ctx);
                        return;
                    }
                }
            }
        }

        self.show_tab_bar(ui, ctx);

        if let Some(repo) = self.repo.clone().filter(|repo| repo.git.is_some()) {
            let (branch, changes) = show_repo_bar(ui, &repo, &self.theme);
            if branch {
                self.open_picker(ctx, None);
            }
            if changes {
                self.toggle_changes();
            }
        }
        if self.settings.show_footer && ui.available_width() >= FOOTER_MIN_WIDTH {
            self.stats.refresh_if_due();
            self.show_footer(ui);
        }
        self.show_problems(ui, ctx);
        if self
            .tabs
            .active()
            .is_some_and(|id| self.changes.get(&id).is_some_and(|state| state.open))
        {
            self.show_changes(ui);
        }
        self.show_picker(ctx);
        self.show_ssh_picker(ctx);
        self.show_project_env(ctx);
        self.show_palette(ctx);
        self.show_history_palette(ctx);
        self.show_workflow_preview(ctx);
        self.show_close_pane_confirm(ctx);
        self.show_recording_review(ctx);

        if self.settings_open {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(self.theme.background()))
                .show(ui, |_| {});
            self.show_settings(ctx);
            self.autosave_session(ctx);
            self.take_copy_commands(ctx);
            return;
        }

        self.show_permission(ctx);
        self.show_pending_exec(ctx);
        self.show_command_preview(ctx);
        let command_preview_pending =
            command_preview_pending || self.pending_command_preview.is_some();
        self.show_system_panel(ctx);
        self.show_command_explain(ctx);
        self.show_ports_panel(ctx);
        self.show_container_panel(ctx);
        if self.tabs.chat_open() {
            self.show_chat(ui);
        } else {
            self.show_terminal_panel(
                ui,
                ctx,
                shortcut.ghost.as_ref(),
                shortcut.exit_agent,
                permission_pending || command_preview_pending,
                pending_close,
                search_open,
                log_follow_open,
            );
        }
        self.show_log_follow_panel(ctx);
        self.show_search_bar(ctx);
        self.show_copy_toast(ctx);
        self.show_recording_notice(ctx);
        self.autosave_session(ctx);
        self.take_copy_commands(ctx);
    }
}
fn agent_pane_is_active(active: Option<u64>, agent_pane: Option<u64>) -> bool {
    active.is_some() && active == agent_pane
}

/// True when the native window is focused and visible. Background pollers use
/// this to stop scheduling repaints while the app is hidden or unfocused;
/// event-driven PTY output and notifications still request a repaint.
pub(super) fn window_active(ctx: &egui::Context) -> bool {
    ctx.input(|input| {
        let viewport = input.viewport();
        viewport.focused.unwrap_or(true) && viewport.visible().unwrap_or(true)
    })
}

/// Any terminal key, text, paste, or cut invalidates the idle prompt snapshot.
fn user_input_event(ctx: &egui::Context) -> bool {
    ctx.input(|input| {
        input.events.iter().any(|event| match event {
            egui::Event::Key { pressed, .. } => *pressed,
            egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::Cut => true,
            _ => false,
        })
    })
}
