use crate::blocks::{now_millis, BlockStore, CommandBlock};
use crate::live_session::{self, LiveSession, LiveSessionHost, RestoreDecision};
use crate::notifications::{
    first_error_line, CommandMarker, MarkerBuffer, TaskBadge, TaskFinished,
};
use crate::persistence::Workspace;
use crate::project_env::{ActiveEnvironment, LoadedEnvironment};
use crate::shell::{history_setup_command, notification_setup_command, resolve_shell, shell_args};
use crate::ssh::{self, RemoteMarker, RemoteSession, SshHost};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::Flags;
use egui_term::{BackendCommand, BackendSettings, PtyEvent, RenderableContent, TerminalBackend};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime};

mod layout;
pub use layout::{PaneTree, PANE_GAP};
mod markers;
use markers::*;

const TASK_POLL_INTERVAL: Duration = Duration::from_millis(200);
/// Maximum output rows parsed for a live test summary while a command runs.
const LIVE_TEST_TAIL_LINES: i32 = 400;
/// Wait before the first SSH marker probe so OpenSSH can reach the remote
/// shell. The probe is retried until the shell answers with a shell marker.
const REMOTE_PROBE_INITIAL_DELAY: Duration = Duration::from_millis(800);
const REMOTE_PROBE_RETRY_INTERVAL: Duration = Duration::from_millis(750);
const REMOTE_PROBE_MAX_ATTEMPTS: u8 = 20;
/// Wait before retrying a zsh hook fallback when the pane is busy or still
/// starting before a prompt is visible.
const ZSH_WRAPPER_RETRY_INTERVAL: Duration = Duration::from_secs(2);
/// Maximum retries without either the wrapper-started marker or a visible
/// prompt before installing the fallback hooks anyway.
const ZSH_WRAPPER_MAX_STARTUP_RETRIES: u8 = 8;

struct RunningTask {
    started: Instant,
    command: String,
    from_chat: bool,
}

/// Cursor line recorded after a command finishes. Comparing it before writing
/// a new command proves the user has not typed a partial line at the prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PromptLine {
    line: i32,
    column: usize,
    text: String,
    /// Text before the cursor: the left prompt, without a right prompt.
    prefix: String,
}

/// Grid coordinates captured when a command starts. The monotonic scroll
/// offset lets the finish marker translate the start line after output has
/// scrolled, even once the scrollback history is capped and no longer grows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BlockStart {
    id: u64,
    line: i32,
    scroll: i64,
}

/// Up to four panes per tab. Each tab stores a mixed-orientation split tree
/// with independently resizable dividers.
pub const MAX_PANES: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitAxis {
    /// Panes side by side, with a vertical divider.
    #[default]
    Vertical,
    /// Panes stacked, with a horizontal divider.
    Horizontal,
}

#[allow(dead_code)]
pub struct Pane {
    pub backend: TerminalBackend,
    pub title: String,
    pub running: bool,
    /// Last known shell directory: the spawn directory, refreshed whenever a
    /// path-shaped OSC title arrives. Used by session snapshots and blocks.
    pub cwd: Option<PathBuf>,
    /// Directory reported by the shell's own prompt hook (OSC 7), used for
    /// command previews instead of the advisory OSC title.
    verified_cwd: Option<PathBuf>,
    /// Set for SSH panes. Their directory is remote text, never a local path.
    pub remote: Option<RemoteSession>,
    /// Opt-in tmux-backed live session identity for supported local panes.
    pub live_session: Option<LiveSession>,
    /// Whether this pane created its live session (as opposed to attaching to
    /// an existing one), so failed spawns only kill sessions they own.
    live_session_created: bool,
    /// Public source/state metadata for an explicitly loaded project
    /// environment. Raw variable values are retained only in memory for the
    /// lifetime of the pane to spawn agent commands and are never persisted or
    /// logged.
    pub environment: Option<ActiveEnvironment>,
    /// Loaded project variables retained in memory for this pane's lifetime
    /// to spawn agent commands. Never persisted or logged.
    exec_environment: Option<LoadedEnvironment>,
    /// Last directory reported by the remote prompt, kept separate from `cwd`.
    pub remote_cwd: Option<String>,
    /// Pending post-authentication SSH marker probe and its retry state.
    probe_pending: bool,
    probe_attempts: u8,
    probe_due: Option<Instant>,
    shell: String,
    pub(crate) notification_hooks: bool,
    task: Option<RunningTask>,
    prompt_line: Option<PromptLine>,
    input_since_finish: bool,
    last_input: Option<SystemTime>,
    badge: Option<TaskBadge>,
    event_path: Option<PathBuf>,
    /// Private wrapper directory created for this pane when no event file
    /// directory exists (bash with prompt hooks disabled).
    setup_dir: Option<PathBuf>,
    /// Pending verification of zsh spawn-time hooks with a PTY fallback.
    pending_hooks: Option<PendingHookCheck>,
    event_offset: u64,
    event_buffer: MarkerBuffer,
    pub blocks: BlockStore,
    /// View-only log follow state and bounded captured lines for this pane.
    pub log_follow: crate::log_follow::LogFollow,
    active_block: Option<BlockStart>,
    /// History size observed when block coordinates were last adjusted.
    block_history: usize,
    /// Monotonic number of lines the grid has scrolled. Unlike `history_size`
    /// this keeps advancing after the scrollback cap is reached.
    block_scroll: i64,
    /// Fingerprints of the live screen rows at the last adjustment. Used to
    /// recover the scroll amount once `history_size` stops growing.
    block_rows: Vec<u64>,
    pub(crate) block_hover: Option<u64>,
    pub(crate) block_toolbar: Option<egui::Rect>,
    /// Expanded test-failures popup drawn above the toolbar strip. Tracked
    /// separately so retaining hover over it does not cover terminal rows
    /// beside the popup.
    pub(crate) block_toolbar_popup: Option<egui::Rect>,
    pub(crate) block_jump_end: Option<u64>,
    /// Command block whose structured test failures are expanded in the
    /// toolbar. UI state only; not persisted with the workspace.
    pub(crate) block_failures_open: Option<u64>,
}

pub struct Tab {
    pub panes: Vec<Pane>,
    pub layout: PaneTree,
    pub active_pane: usize,
    pub broadcast: bool,
    pub chat_open: bool,
}

pub struct Tabs {
    entries: BTreeMap<u64, Tab>,
    active: Option<u64>,
    next_id: u64,
    sender: Sender<(u64, PtyEvent)>,
    events: Receiver<(u64, PtyEvent)>,
    last_task_poll: Option<Instant>,
    recent_commands: Vec<String>,
    terminal_images: bool,
    live_sessions: bool,
    live_notices: Vec<String>,
}

enum LiveTarget {
    New,
    Saved(LiveSession),
}

struct LiveBackend {
    program: String,
    args: Vec<String>,
    env: HashMap<String, String>,
    created: bool,
}

enum LivePlan {
    Attach {
        host: LiveSessionHost,
        session: LiveSession,
    },
    Create {
        host: LiveSessionHost,
        session: LiveSession,
    },
}

impl Default for Tabs {
    fn default() -> Self {
        Self::new()
    }
}

impl Tabs {
    pub fn new() -> Self {
        let (sender, events) = mpsc::channel();
        Self {
            entries: BTreeMap::new(),
            active: None,
            next_id: 0,
            sender,
            events,
            last_task_poll: None,
            recent_commands: Vec::new(),
            terminal_images: false,
            live_sessions: false,
            live_notices: Vec::new(),
        }
    }

    /// Enables or disables opt-in tmux-backed live sessions for new and
    /// restored panes. Existing panes keep their current backend.
    pub fn set_live_sessions(&mut self, enabled: bool) {
        self.live_sessions = enabled;
    }

    #[allow(dead_code)] // Exposed for integration tests and headless callers.
    pub fn live_sessions_enabled(&self) -> bool {
        self.live_sessions
    }

    /// Returns and clears warnings from live-session restore/spawn fallbacks.
    pub fn take_live_session_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.live_notices)
    }

    #[allow(dead_code)] // Used by integration tests and the live-session UI follow-up.
    pub fn pane_live_session(&self, pane_id: u64) -> Option<&LiveSession> {
        self.pane(pane_id)
            .and_then(|pane| pane.live_session.as_ref())
    }

    fn push_live_notice(&mut self, message: String) {
        if !self
            .live_notices
            .iter()
            .any(|existing| existing == &message)
        {
            log::warn!("{message}");
            self.live_notices.push(message);
        }
    }

    /// Enables or disables opt-in Kitty graphics on existing and future panes.
    pub fn set_terminal_images(&mut self, enabled: bool) {
        if self.terminal_images == enabled {
            return;
        }
        self.terminal_images = enabled;
        for tab in self.entries.values_mut() {
            for pane in &mut tab.panes {
                pane.backend.set_images_enabled(enabled);
            }
        }
    }

    #[cfg(unix)]
    pub(crate) fn resolve_env_binary() -> String {
        Self::resolve_env_binary_in(std::env::var_os("PATH").as_deref())
    }

    #[cfg(unix)]
    fn resolve_env_binary_in(path: Option<&std::ffi::OsStr>) -> String {
        path.and_then(|path| {
            std::env::split_paths(path)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join("env"))
                .find(|candidate| candidate.is_file())
        })
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/usr/bin/env".to_owned())
    }

    fn spawn_pane(
        &mut self,
        ctx: &egui::Context,
        working_directory: Option<PathBuf>,
        prompt_hooks: bool,
        environment: Option<&LoadedEnvironment>,
        live_target: Option<LiveTarget>,
    ) -> Result<Pane, Box<dyn std::error::Error + Send + Sync>> {
        let id = self.next_id;
        let shell = resolve_shell(std::env::var("SHELL").ok().as_deref());
        let cwd = working_directory
            .clone()
            .filter(|path| path.is_dir())
            .or_else(|| std::env::current_dir().ok());
        // Start from the current process environment so a long-lived private
        // tmux server cannot supply stale baseline variables to new panes.
        let mut backend_env: HashMap<String, String> = std::env::vars_os()
            .filter_map(|(key, value)| {
                Some((
                    key.into_string().ok()?,
                    value.to_string_lossy().into_owned(),
                ))
            })
            .collect();
        let unset_keys: Vec<String> = environment
            .map(|environment| environment.unset.iter().cloned().collect())
            .unwrap_or_default();
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut launch_shell = shell.clone();
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut launch_args = shell_args(&shell);
        if let Some(environment) = environment {
            backend_env.extend(
                environment
                    .vars
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone())),
            );
            if !environment.unset.is_empty() {
                // alacritty_terminal only accepts extra variables. Prefixing
                // the real shell with `env -u` removes variables that the tool
                // asked to unset without putting any secret values in argv.
                #[cfg(unix)]
                {
                    let mut wrapped = Vec::new();
                    for key in &environment.unset {
                        wrapped.push("-u".to_owned());
                        wrapped.push(key.clone());
                    }
                    wrapped.push(shell.clone());
                    wrapped.extend(launch_args);
                    launch_shell = Self::resolve_env_binary();
                    launch_args = wrapped;
                }
                #[cfg(not(unix))]
                {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::Unsupported,
                        "unsetting environment variables when opening a new tab is not supported on this platform",
                    )) as Box<dyn std::error::Error + Send + Sync>);
                }
            }
        }
        let mut live_plan = live_target.and_then(|target| self.plan_live_target(&target));
        let mut live_session = None;
        let mut live_session_created = false;
        let mut live_attached = false;
        let mut pending_live_backend = None;
        if let Some(LivePlan::Attach { host, session }) = live_plan.take() {
            match Self::build_live_backend(&host, &session, false) {
                Ok(live) => {
                    live_session = Some(session);
                    live_attached = true;
                    pending_live_backend = Some(live);
                }
                Err(err) => {
                    self.push_live_notice(format!(
                        "Could not prepare attach for live session {}; restored the layout without attaching: {err}",
                        session.name
                    ));
                }
            }
        }
        let (event_path, spawn_setup) = if live_attached {
            // Attached sessions keep their original shell hooks and must not
            // receive wrapper setup or fallback input through their PTY.
            (None, SpawnSetup::default())
        } else {
            let event_path = if prompt_hooks {
                prepare_event_file(id)
            } else {
                None
            };
            let zdotdir_unset =
                environment.is_some_and(|env| env.unset.iter().any(|key| key == "ZDOTDIR"));
            let home_unset =
                environment.is_some_and(|env| env.unset.iter().any(|key| key == "HOME"));
            let spawn_setup = prepare_spawn_setup(
                &shell,
                event_path.as_deref(),
                &backend_env,
                zdotdir_unset,
                home_unset,
            );
            (event_path, spawn_setup)
        };
        let mut backend_shell = launch_shell;
        let mut backend_args = launch_args;
        let mut backend_spawn_env = backend_env;
        if !live_attached {
            backend_spawn_env.extend(spawn_setup.env.clone());
            backend_args.extend(spawn_setup.args.iter().cloned());
            if let Some(LivePlan::Create { host, mut session }) = live_plan.take() {
                session.hook_dir =
                    hook_dir_name(event_path.as_deref(), spawn_setup.setup_dir.as_deref());
                match host.create_session(
                    &session,
                    cwd.as_deref(),
                    &backend_shell,
                    &backend_args,
                    &backend_spawn_env,
                    &unset_keys,
                ) {
                    Ok(()) => {
                        live_session_created = true;
                        match Self::build_live_backend(&host, &session, true) {
                            Ok(live) => {
                                live_session = Some(session);
                                pending_live_backend = Some(live);
                            }
                            Err(err) => {
                                kill_live_session(&session);
                                live_session_created = false;
                                self.push_live_notice(format!(
                                    "Could not attach live session {}; restored the layout without attaching: {err}",
                                    session.name
                                ));
                            }
                        }
                    }
                    Err(err) => {
                        self.push_live_notice(format!(
                            "Could not start live session {}; restored the layout without attaching: {err}",
                            session.name
                        ));
                    }
                }
            }
        }
        if let Some(live) = pending_live_backend {
            let LiveBackend {
                program,
                args,
                env,
                created,
            } = live;
            live_session_created = created;
            backend_shell = program;
            backend_args = args;
            backend_spawn_env = env;
        }
        let backend = TerminalBackend::new(
            id,
            ctx.clone(),
            self.sender.clone(),
            BackendSettings {
                args: backend_args,
                shell: backend_shell,
                working_directory,
                env: backend_spawn_env,
                images_enabled: self.terminal_images,
            },
        )
        .map_err(|err| {
            if live_session_created {
                if let Some(session) = live_session.as_ref() {
                    kill_live_session(session);
                }
            }
            cleanup_pane_files(event_path.as_deref(), spawn_setup.setup_dir.as_deref());
            Box::new(std::io::Error::new(
                err.kind(),
                format!("failed to spawn terminal backend: {err}"),
            )) as Box<dyn std::error::Error + Send + Sync>
        })?;

        self.next_id += 1;
        let mut pane = Pane {
            backend,
            title: format!("shell {id}"),
            running: true,
            cwd,
            verified_cwd: None,
            remote: None,
            live_session,
            live_session_created,
            remote_cwd: None,
            environment: environment.map(LoadedEnvironment::active_environment),
            exec_environment: environment.cloned(),
            probe_pending: false,
            probe_attempts: 0,
            probe_due: None,
            shell: shell.clone(),
            task: None,
            prompt_line: None,
            input_since_finish: false,
            last_input: None,
            badge: None,
            notification_hooks: false,
            event_path: event_path.clone(),
            setup_dir: spawn_setup.setup_dir.clone(),
            pending_hooks: if live_attached {
                None
            } else {
                spawn_setup.pending_hooks.clone()
            },
            event_offset: 0,
            event_buffer: MarkerBuffer::default(),
            blocks: BlockStore::default(),
            log_follow: crate::log_follow::LogFollow::new(),
            active_block: None,
            block_history: 0,
            block_scroll: 0,
            block_rows: Vec::new(),
            block_hover: None,
            block_toolbar: None,
            block_toolbar_popup: None,
            block_jump_end: None,
            block_failures_open: None,
        };
        if live_attached {
            // Attached sessions keep their original shell hooks; never write
            // setup commands or fallback input into their PTY.
        } else if spawn_setup.setup_at_spawn {
            pane.notification_hooks = spawn_setup.hooks_at_spawn;
        } else {
            // Fallback only when spawn-time wrapper creation failed: typing
            // the setup into the PTY makes the shell echo it above the prompt.
            if let Some(setup) = history_setup_command(&shell) {
                pane.backend
                    .process_command(BackendCommand::Write(setup.into_bytes()));
            }
            if let Some(path) = event_path.as_deref() {
                if let Some(setup) = notification_setup_command(&shell, path) {
                    pane.notification_hooks = true;
                    pane.backend
                        .process_command(BackendCommand::Write(setup.into_bytes()));
                }
            }
        }
        Ok(pane)
    }

    fn plan_live_target(&mut self, target: &LiveTarget) -> Option<LivePlan> {
        let host = match LiveSessionHost::detect() {
            Ok(host) => host,
            Err(err) => {
                self.push_live_notice(format!(
                    "Live sessions unavailable; restored the layout without attaching: {err}"
                ));
                return None;
            }
        };
        if let Err(err) = host.ensure_runtime() {
            self.push_live_notice(format!(
                "Live sessions disabled for this pane; restored the layout without attaching: {err}"
            ));
            return None;
        }
        match target {
            LiveTarget::New => {
                let session = LiveSession::new(live_session::new_session_name(
                    host.uid(),
                    markers::event_dir_suffix(),
                ));
                Some(LivePlan::Create { host, session })
            }
            LiveTarget::Saved(saved) => {
                if !saved.valid_for_uid(host.uid()) {
                    self.push_live_notice(
                        "Saved live session name is not valid for this user; restored the layout without attaching."
                            .to_owned(),
                    );
                    return None;
                }
                let state = match host.inspect(saved) {
                    Ok(state) => state,
                    Err(err) => {
                        self.push_live_notice(format!(
                            "Could not inspect live session {}; restored the layout without attaching: {err}",
                            saved.name
                        ));
                        return None;
                    }
                };
                match live_session::restore_decision(Some(saved), host.uid(), Some(&state)) {
                    RestoreDecision::Attach => Some(LivePlan::Attach {
                        host,
                        session: saved.clone(),
                    }),
                    RestoreDecision::Restart => {
                        cleanup_live_hook_dir(Some(saved));
                        let mut session = saved.clone();
                        session.hook_dir = None;
                        self.push_live_notice(format!(
                            "Live session {} was no longer running; started a fresh session for the restored pane.",
                            saved.name
                        ));
                        Some(LivePlan::Create { host, session })
                    }
                    RestoreDecision::Conflict { clients } => {
                        self.push_live_notice(format!(
                            "Live session {} already has {clients} attached client(s); restored the layout without attaching.",
                            saved.name
                        ));
                        None
                    }
                    RestoreDecision::LayoutOnly => None,
                }
            }
        }
    }

    fn build_live_backend(
        host: &LiveSessionHost,
        session: &LiveSession,
        created: bool,
    ) -> Result<LiveBackend, crate::live_session::LiveSessionError> {
        let attach = host.attach_command(session)?;
        // Run tmux through `env -u` so a repterm launched inside the user's
        // normal tmux server still talks only to its dedicated private socket.
        let mut args = vec![
            "-u".to_owned(),
            "TMUX".to_owned(),
            "-u".to_owned(),
            "TMUX_PANE".to_owned(),
            "--".to_owned(),
            attach.program.to_string_lossy().into_owned(),
        ];
        args.extend(attach.args);
        #[cfg(unix)]
        let program = Self::resolve_env_binary();
        #[cfg(not(unix))]
        let program = "env".to_owned();
        Ok(LiveBackend {
            program,
            args,
            env: attach.env.into_iter().collect(),
            created,
        })
    }

    /// Opens a tab backed by the system SSH client. Authentication, host keys
    /// and identities stay in OpenSSH; repterm only passes the selected alias.
    fn spawn_remote_pane(
        &mut self,
        ctx: &egui::Context,
        host: &SshHost,
        prompt_hooks: bool,
        marker_channel: bool,
    ) -> Result<Pane, Box<dyn std::error::Error + Send + Sync>> {
        let id = self.next_id;
        let args = ssh::ssh_args(&host.alias, host.remote_command.as_deref())
            .map_err(|err| Box::new(err) as Box<dyn std::error::Error + Send + Sync>)?;
        let backend = TerminalBackend::new(
            id,
            ctx.clone(),
            self.sender.clone(),
            BackendSettings {
                args,
                shell: ssh::ssh_binary(),
                working_directory: None,
                env: HashMap::new(),
                images_enabled: self.terminal_images,
            },
        )
        .map_err(|err| {
            Box::new(std::io::Error::new(
                err.kind(),
                format!("failed to spawn SSH backend: {err}"),
            )) as Box<dyn std::error::Error + Send + Sync>
        })?;

        self.next_id += 1;
        // Startup commands replace the remote shell, so there is no prompt to
        // install hooks in. Keep the channel explicitly off in that case.
        let markers = marker_channel && host.remote_command.is_none();
        let event_path = if prompt_hooks && markers {
            prepare_event_file(id)
        } else {
            None
        };
        let pane = Pane {
            backend,
            title: host.alias.clone(),
            running: true,
            cwd: None,
            verified_cwd: None,
            remote: Some(host.session(markers)),
            live_session: None,
            live_session_created: false,
            remote_cwd: None,
            environment: None,
            exec_environment: None,
            probe_pending: markers,
            probe_attempts: 0,
            probe_due: markers.then(|| Instant::now() + REMOTE_PROBE_INITIAL_DELAY),
            shell: "ssh".to_owned(),
            task: None,
            prompt_line: None,
            input_since_finish: true,
            last_input: None,
            badge: None,
            notification_hooks: false,
            event_path,
            setup_dir: None,
            pending_hooks: None,
            event_offset: 0,
            event_buffer: MarkerBuffer::default(),
            blocks: BlockStore::default(),
            log_follow: crate::log_follow::LogFollow::new(),
            active_block: None,
            block_history: 0,
            block_scroll: 0,
            block_rows: Vec::new(),
            block_hover: None,
            block_toolbar: None,
            block_toolbar_popup: None,
            block_jump_end: None,
            block_failures_open: None,
        };
        // Do not write the probe here: OpenSSH flushes queued tty input with
        // TCSAFLUSH at password, passphrase and host-key prompts, so a write at
        // spawn is discarded or consumed as the answer. `pump_remote_probes`
        // waits for any such prompt to clear and retries until the shell
        // marker arrives.
        Ok(pane)
    }

    pub fn add(
        &mut self,
        ctx: &egui::Context,
        prompt_hooks: bool,
    ) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
        self.add_at(ctx, None, prompt_hooks)
    }

    pub fn add_ssh(
        &mut self,
        ctx: &egui::Context,
        host: &SshHost,
        prompt_hooks: bool,
        marker_channel: bool,
    ) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
        let pane = self.spawn_remote_pane(ctx, host, prompt_hooks, marker_channel)?;
        let id = pane.backend.id;
        self.entries.insert(
            id,
            Tab {
                panes: vec![pane],
                layout: PaneTree::pane(0),
                active_pane: 0,
                broadcast: false,
                chat_open: false,
            },
        );
        self.active = Some(id);
        Ok(id)
    }

    pub fn add_at(
        &mut self,
        ctx: &egui::Context,
        working_directory: Option<PathBuf>,
        prompt_hooks: bool,
    ) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
        self.add_at_with_env(ctx, working_directory, prompt_hooks, None)
    }

    /// Opens a tab with an environment that the user explicitly loaded. The
    /// raw variables are passed only to this spawn.
    #[allow(dead_code)]
    pub fn add_with_env(
        &mut self,
        ctx: &egui::Context,
        prompt_hooks: bool,
        environment: &LoadedEnvironment,
    ) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
        self.add_at_with_env(ctx, None, prompt_hooks, Some(environment))
    }

    pub fn add_at_with_env(
        &mut self,
        ctx: &egui::Context,
        working_directory: Option<PathBuf>,
        prompt_hooks: bool,
        environment: Option<&LoadedEnvironment>,
    ) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
        let live_target = self.live_sessions.then_some(LiveTarget::New);
        let pane = self.spawn_pane(
            ctx,
            working_directory,
            prompt_hooks,
            environment,
            live_target,
        )?;
        let id = pane.backend.id;
        self.entries.insert(
            id,
            Tab {
                panes: vec![pane],
                layout: PaneTree::pane(0),
                active_pane: 0,
                broadcast: false,
                chat_open: false,
            },
        );
        self.active = Some(id);
        Ok(id)
    }

    /// Rebuilds tabs from a saved workspace. Directories are passed to the
    /// shell at spawn time, which restores cwd without echoing a `cd` command.
    /// Saved commands are deliberately not replayed. Spawns are staged first so
    /// a failure leaves the existing tabs untouched.
    pub fn restore(
        &mut self,
        ctx: &egui::Context,
        workspace: &Workspace,
        prompt_hooks: bool,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        restore_transactional(
            self,
            workspace,
            prompt_hooks,
            |tabs, cwd, remote, live, notify| match remote {
                Some(session) => {
                    let host = SshHost::from_session(&session);
                    tabs.spawn_remote_pane(ctx, &host, notify, session.marker_channel)
                }
                None => {
                    let live_target = if tabs.live_sessions {
                        Some(live.map_or(LiveTarget::New, LiveTarget::Saved))
                    } else {
                        None
                    };
                    tabs.spawn_pane(ctx, cwd, notify, None, live_target)
                }
            },
        )
    }

    /// Adds a pane to the active tab. The new pane starts in the active pane's
    /// directory and inherits its title until the shell reports an OSC title.
    pub fn split(
        &mut self,
        ctx: &egui::Context,
        axis: SplitAxis,
        working_directory: Option<PathBuf>,
        prompt_hooks: bool,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let Some(tab_id) = self.active else {
            return Ok(false);
        };
        let Some(tab) = self.entries.get(&tab_id) else {
            return Ok(false);
        };
        if !can_add_pane(tab.panes.len()) {
            return Ok(false);
        }
        let active = tab.active_pane.min(tab.panes.len().saturating_sub(1));
        let title = tab
            .panes
            .get(active)
            .map(|pane| pane.title.clone())
            .unwrap_or_else(|| format!("shell {}", self.next_id));
        let remote = tab
            .panes
            .get(tab.active_pane)
            .and_then(|pane| pane.remote.clone());

        let live_target = self.live_sessions.then_some(LiveTarget::New);
        let mut pane = match remote {
            Some(session) => {
                let host = SshHost::from_session(&session);
                self.spawn_remote_pane(ctx, &host, prompt_hooks, session.marker_channel)?
            }
            None => self.spawn_pane(ctx, working_directory, prompt_hooks, None, live_target)?,
        };
        pane.title = title;
        let Some(tab) = self.entries.get_mut(&tab_id) else {
            return Ok(false);
        };
        let new_index = tab.panes.len();
        tab.panes.push(pane);
        if !tab.layout.split_pane(active, new_index, axis) {
            tab.layout = PaneTree::even_split(axis, tab.panes.len());
        }
        tab.active_pane = new_index;
        Ok(true)
    }

    pub fn remove(&mut self, id: u64) {
        if let Some(tab) = self.entries.remove(&id) {
            for pane in &tab.panes {
                cleanup_pane_files(pane.event_path.as_deref(), pane.setup_dir.as_deref());
                cleanup_live_hook_dir(pane.live_session.as_ref());
                if let Some(session) = pane.live_session.as_ref() {
                    kill_live_session(session);
                }
            }
        }
        self.active = select_active_after_removal(&self.ids(), id, self.active);
        if let Some(active) = self.active {
            self.clear_tab_badges(active);
        }
    }

    /// Removes one pane. The tab is removed when its last pane closes.
    pub fn close_pane(&mut self, pane_id: u64) {
        let Some(tab_id) = self.tab_for_pane(pane_id) else {
            return;
        };
        let remove_tab = {
            let Some(tab) = self.entries.get_mut(&tab_id) else {
                return;
            };
            let Some(index) = tab.panes.iter().position(|pane| pane.backend.id == pane_id) else {
                return;
            };
            if pane_close_removes_tab(tab.panes.len()) {
                true
            } else {
                let pane = tab.panes.remove(index);
                cleanup_pane_files(pane.event_path.as_deref(), pane.setup_dir.as_deref());
                cleanup_live_hook_dir(pane.live_session.as_ref());
                if let Some(session) = pane.live_session.as_ref() {
                    kill_live_session(session);
                }
                if !tab.layout.remove_pane(index) {
                    tab.layout = PaneTree::even_split(SplitAxis::Vertical, tab.panes.len());
                }
                tab.active_pane =
                    active_pane_after_removal(tab.active_pane, index, tab.panes.len());
                tab.panes[tab.active_pane].badge = None;
                false
            }
        };
        if remove_tab {
            if let Some(tab) = self.entries.remove(&tab_id) {
                for pane in &tab.panes {
                    cleanup_pane_files(pane.event_path.as_deref(), pane.setup_dir.as_deref());
                    cleanup_live_hook_dir(pane.live_session.as_ref());
                    if let Some(session) = pane.live_session.as_ref() {
                        kill_live_session(session);
                    }
                }
            }
            self.active = select_active_after_removal(&self.ids(), tab_id, self.active);
            if let Some(active) = self.active {
                self.clear_tab_badges(active);
            }
        }
    }

    pub fn clear(&mut self) {
        for tab in self.entries.values() {
            for pane in &tab.panes {
                if pane.live_session.is_none() {
                    cleanup_pane_files(pane.event_path.as_deref(), pane.setup_dir.as_deref());
                }
            }
        }
        self.entries.clear();
        self.active = None;
    }

    /// Terminates every live session owned by open panes and forgets their
    /// identities. Used when no persisted workspace can reattach to them.
    pub fn close_all_live_sessions(&mut self) {
        for tab in self.entries.values_mut() {
            for pane in &mut tab.panes {
                if let Some(session) = pane.live_session.take() {
                    pane.live_session_created = false;
                    kill_live_session(&session);
                    cleanup_live_hook_dir(Some(&session));
                    cleanup_pane_files(pane.event_path.as_deref(), pane.setup_dir.as_deref());
                }
            }
        }
    }

    pub fn ids(&self) -> Vec<u64> {
        self.entries.keys().copied().collect()
    }

    pub fn active(&self) -> Option<u64> {
        self.active
    }

    pub fn tab(&self, id: u64) -> Option<&Tab> {
        self.entries.get(&id)
    }

    pub fn set_active(&mut self, id: u64) {
        if self.entries.contains_key(&id) {
            self.active = Some(id);
            self.clear_tab_badges(id);
        }
    }

    /// Focuses a pane by its backend id: activates its tab, selects the pane,
    /// and clears its badge.
    pub fn focus_pane(&mut self, pane_id: u64) {
        let Some(tab_id) = self.tab_for_pane(pane_id) else {
            return;
        };
        if let Some(tab) = self.entries.get_mut(&tab_id) {
            if let Some(index) = tab.panes.iter().position(|pane| pane.backend.id == pane_id) {
                tab.active_pane = index;
                tab.panes[index].badge = None;
            }
        }
        self.active = Some(tab_id);
    }

    pub fn select_relative(&mut self, delta: isize) {
        self.active = select_relative(&self.ids(), self.active, delta);
        if let Some(active) = self.active {
            self.clear_tab_badges(active);
        }
    }

    pub fn select_pane_relative(&mut self, delta: isize) {
        let Some(tab_id) = self.active else {
            return;
        };
        let Some(tab) = self.entries.get_mut(&tab_id) else {
            return;
        };
        let order = tab.layout.pane_indices();
        if order.is_empty() {
            return;
        }
        let current = order
            .iter()
            .position(|index| *index == tab.active_pane)
            .unwrap_or(0);
        let next = order[(current as isize + delta).rem_euclid(order.len() as isize) as usize];
        if let Some(pane) = tab.panes.get_mut(next) {
            tab.active_pane = next;
            pane.badge = None;
        }
    }

    pub fn title(&self, id: u64) -> Option<&str> {
        self.entries.get(&id).map(Tab::title)
    }

    /// Directory of the tab's active pane, used by the command palette to
    /// match tabs by cwd as well as by title.
    pub fn tab_cwd(&self, id: u64) -> Option<&Path> {
        let tab = self.entries.get(&id)?;
        tab.panes
            .get(tab.active_pane.min(tab.panes.len().saturating_sub(1)))
            .and_then(|pane| pane.cwd.as_deref())
    }

    /// SSH metadata for the tab's active pane, if it is remote.
    pub fn tab_remote(&self, id: u64) -> Option<&RemoteSession> {
        let tab = self.entries.get(&id)?;
        tab.panes
            .get(tab.active_pane.min(tab.panes.len().saturating_sub(1)))
            .and_then(|pane| pane.remote.as_ref())
    }

    pub fn pane_remote(&self, pane_id: u64) -> Option<&RemoteSession> {
        self.pane(pane_id).and_then(|pane| pane.remote.as_ref())
    }

    /// Directory shown by a remote prompt, paired with the host label. Kept
    /// separate from [`Self::tab_cwd`] so nothing treats it as a local path.
    pub fn tab_remote_cwd(&self, id: u64) -> Option<(String, Option<String>)> {
        let tab = self.entries.get(&id)?;
        let pane = tab
            .panes
            .get(tab.active_pane.min(tab.panes.len().saturating_sub(1)))?;
        let remote = pane.remote.as_ref()?;
        Some((remote.label(), pane.remote_cwd.clone()))
    }

    pub fn set_remote_cwd(&mut self, pane_id: u64, cwd: String) {
        if let Some(pane) = self.pane_mut(pane_id) {
            if pane.remote.is_some() {
                pane.remote_cwd = Some(cwd.clone());
                if !cwd.trim().is_empty() {
                    pane.title = cwd;
                }
            }
        }
    }

    pub fn mark_remote_disconnected(&mut self, pane_id: u64, code: Option<i32>) {
        if let Some(pane) = self.pane_mut(pane_id) {
            let Some(remote) = pane.remote.as_mut() else {
                return;
            };
            remote.connected = false;
            pane.title = ssh::disconnect_label(&remote.label(), code);
        }
    }

    /// Applies a backend child exit. Remote panes keep their tab, change their
    /// title to an explicit disconnect state, and never fall back to a local
    /// shell in the remote directory.
    pub fn mark_pane_exited(&mut self, pane_id: u64, code: Option<i32>) {
        let update_remote = self
            .pane(pane_id)
            .and_then(|pane| pane.remote.as_ref())
            .is_some_and(|remote| remote.connected || code.is_some());
        if let Some(pane) = self.pane_mut(pane_id) {
            pane.running = false;
            pane.probe_pending = false;
            pane.probe_due = None;
        }
        if update_remote {
            self.mark_remote_disconnected(pane_id, code);
        }
    }

    /// Writes pending SSH marker probes once authentication is no longer
    /// waiting on input. Returns how long until the next attempt, if any, so
    /// the app can schedule a repaint while the remote output is quiet.
    ///
    /// OpenSSH applies `TCSAFLUSH` at password, passphrase and host-key
    /// prompts. Writing during one would discard the probe or feed it as the
    /// answer, so the probe is deferred while such a prompt is on screen and
    /// retried until the remote shell replies with a shell marker.
    pub fn pump_remote_probes(&mut self, now: Instant) -> Option<Duration> {
        let mut next: Option<Duration> = None;
        let pane_ids: Vec<u64> = self
            .entries
            .values()
            .flat_map(|tab| tab.panes.iter().map(|pane| pane.backend.id))
            .collect();
        for pane_id in pane_ids {
            let Some(pane) = self.pane_mut(pane_id) else {
                continue;
            };
            if !pane.probe_pending {
                continue;
            }
            if !pane.running {
                pane.probe_pending = false;
                pane.probe_due = None;
                continue;
            }
            if let Some(due) = pane.probe_due {
                if now < due {
                    let wait = due - now;
                    next = Some(next.map_or(wait, |current| current.min(wait)));
                    continue;
                }
            }
            if ssh::is_auth_prompt(&terminal_cursor_line(pane)) {
                pane.probe_due = Some(now + REMOTE_PROBE_RETRY_INTERVAL);
                next = Some(REMOTE_PROBE_RETRY_INTERVAL);
                continue;
            }
            pane.backend.process_command(BackendCommand::Write(
                ssh::remote_probe_command().as_bytes().to_vec(),
            ));
            pane.probe_attempts = pane.probe_attempts.saturating_add(1);
            if pane.probe_attempts >= REMOTE_PROBE_MAX_ATTEMPTS {
                pane.probe_pending = false;
                pane.probe_due = None;
                log::warn!("SSH marker probe went unanswered for pane {pane_id}");
            } else {
                pane.probe_due = Some(now + REMOTE_PROBE_RETRY_INTERVAL);
                next = Some(REMOTE_PROBE_RETRY_INTERVAL);
            }
        }
        next
    }

    /// Verifies zsh panes whose spawn-time `ZDOTDIR` wrapper may have been
    /// bypassed by `/etc/zshenv`. The ready marker makes hooks active. The
    /// earlier started marker distinguishes a slow user `.zshrc` (wait for
    /// hooks) from a bypassed wrapper, and fallback writes only once the
    /// shell has reached a visible prompt (or startup retries are exhausted).
    /// Returns how long until the next check.
    pub fn pump_pending_hooks(&mut self, now: Instant) -> Option<Duration> {
        let mut next: Option<Duration> = None;
        let pane_ids: Vec<u64> = self
            .entries
            .values()
            .flat_map(|tab| tab.panes.iter().map(|pane| pane.backend.id))
            .collect();
        for pane_id in pane_ids {
            let Some(pane) = self.pane_mut(pane_id) else {
                continue;
            };
            let Some(pending) = pane.pending_hooks.as_ref() else {
                continue;
            };
            if !pane.running {
                pane.pending_hooks = None;
                continue;
            }
            let marker = pending.marker.clone();
            let started = pending.started.clone();
            let rc_started = pending.rc_started.clone();
            let deadline = pending.deadline;
            let retries = pending.retries;
            if marker.is_file() {
                pane.notification_hooks = true;
                pane.pending_hooks = None;
                continue;
            }
            if now < deadline {
                let wait = deadline.saturating_duration_since(now);
                next = Some(next.map_or(wait, |current| current.min(wait)));
                continue;
            }
            let (prompt_visible, prompt_empty) = cursor_prompt_state(pane);
            let alt_screen = pane
                .backend
                .last_content()
                .terminal_mode
                .contains(alacritty_terminal::term::TermMode::ALT_SCREEN);
            let busy = pane.task.is_some() || alt_screen;
            // Without hooks, finish markers never clear this flag. A bare
            // prompt proves the user is not mid-typing, so a bypassed wrapper
            // can proceed instead of deferring forever.
            if prompt_empty && !busy {
                pane.input_since_finish = false;
            }
            let state = PendingHookState {
                wrapper_started: started.is_file(),
                rc_started: rc_started.is_file(),
                prompt_visible,
                prompt_empty,
                busy,
                retries,
            };
            match pending_hook_step(now, deadline, state) {
                PendingHookStep::Wait(wait) => {
                    next = Some(next.map_or(wait, |current| current.min(wait)));
                }
                PendingHookStep::Retry => {
                    let Some(mut pending) = pane.pending_hooks.take() else {
                        continue;
                    };
                    let retry = ZSH_WRAPPER_RETRY_INTERVAL;
                    pending.deadline = now + retry;
                    pending.retries = pending.retries.saturating_add(1);
                    pane.pending_hooks = Some(pending);
                    next = Some(next.map_or(retry, |current| current.min(retry)));
                }
                PendingHookStep::Fallback => {
                    let Some(pending) = pane.pending_hooks.take() else {
                        continue;
                    };
                    if pending.marker.is_file() {
                        pane.notification_hooks = true;
                        continue;
                    }
                    pane.backend
                        .process_command(BackendCommand::Write(pending.fallback.into_bytes()));
                    pane.notification_hooks = true;
                }
            }
        }
        next
    }

    /// Stops the probe after the remote shell answered with a shell marker.
    pub fn mark_remote_probe_answered(&mut self, pane_id: u64) {
        if let Some(pane) = self.pane_mut(pane_id) {
            pane.probe_pending = false;
            pane.probe_due = None;
        }
    }

    /// Feeds a title-marker command into the same OSC buffer local shell hooks
    /// write, so block capture and task state stay on one code path.
    pub fn append_remote_marker(&mut self, pane_id: u64, marker: &RemoteMarker) -> bool {
        let Some(bytes) = ssh::marker_osc_bytes(marker) else {
            return false;
        };
        let Some(pane) = self.pane_mut(pane_id) else {
            return false;
        };
        let Some(path) = pane.event_path.as_deref() else {
            return false;
        };
        match std::fs::OpenOptions::new().append(true).open(path) {
            Ok(mut file) => {
                use std::io::Write;
                file.write_all(&bytes).is_ok()
            }
            Err(err) => {
                log::warn!("failed to buffer remote command marker: {err}");
                false
            }
        }
    }

    /// Tab badge aggregates its panes: a failed pane wins over a successful
    /// one, so background failures stay visible in the tab bar.
    pub fn badge(&self, id: u64) -> Option<TaskBadge> {
        let tab = self.entries.get(&id)?;
        let mut seen_success = false;
        for pane in &tab.panes {
            match pane.badge {
                Some(badge) if badge.is_failure() => return Some(badge),
                Some(badge) => {
                    let _ = badge;
                    seen_success = true;
                }
                None => {}
            }
        }
        seen_success.then_some(TaskBadge::Success)
    }

    fn resolve_pane(&self, id: u64) -> Option<&Pane> {
        if let Some(tab_id) = self.tab_for_pane(id) {
            return self
                .entries
                .get(&tab_id)
                .and_then(|tab| tab.panes.iter().find(|pane| pane.backend.id == id));
        }
        let tab = self.entries.get(&id)?;
        let active = tab.active_pane.min(tab.panes.len().saturating_sub(1));
        tab.panes.get(active)
    }

    fn resolve_pane_mut(&mut self, id: u64) -> Option<&mut Pane> {
        if let Some(tab_id) = self.tab_for_pane(id) {
            return self
                .entries
                .get_mut(&tab_id)
                .and_then(|tab| tab.panes.iter_mut().find(|pane| pane.backend.id == id));
        }
        let tab = self.entries.get_mut(&id)?;
        let active = tab.active_pane.min(tab.panes.len().saturating_sub(1));
        tab.panes.get_mut(active)
    }

    pub fn start_task(&mut self, id: u64, command: impl Into<String>, from_chat: bool) {
        if let Some(pane) = self.resolve_pane_mut(id) {
            pane.task = Some(RunningTask {
                started: Instant::now(),
                command: command.into(),
                from_chat,
            });
        }
    }

    /// Starts a `!command` task before the shell hook reports it. The hook can
    /// then finish it with the real exit code, or replace it when the shell
    /// expands the command differently.
    pub fn start_chat_task(&mut self, id: u64, command: impl Into<String>) {
        let hooks = self
            .resolve_pane(id)
            .is_some_and(|pane| pane.notification_hooks);
        if hooks {
            self.start_task(id, command, true);
        }
    }

    pub fn finish_task(
        &mut self,
        id: u64,
        code: Option<i32>,
        now: Instant,
        threshold: Option<Duration>,
    ) -> Option<TaskFinished> {
        // A finish marker or a shell exit both close the command block, even
        // when notifications are disabled and no task will be reported.
        self.finish_block(id, code, None);
        let tab_id = self.tab_for_pane(id)?;
        let tab_number = self
            .ids()
            .iter()
            .position(|candidate| *candidate == tab_id)?
            .saturating_add(1);
        let focused = self.active_pane_id() == Some(id);
        let pane = self.pane_mut(id)?;
        let task = pane.task.take()?;
        let (mut finished, badge) =
            evaluate_finished_task(&task, id, tab_number, code, now, threshold, focused)?;
        if let Some(badge) = badge {
            pane.badge = Some(badge);
        }
        if finished.failed() {
            finished.detail = terminal_error_line(pane);
        }
        Some(finished)
    }

    /// Records the grid position where a command's output begins. Shell hooks
    /// emit this marker after echoing the command and before running it.
    fn start_block(&mut self, pane_id: u64, command: &str) {
        let Some(pane) = self.pane_mut(pane_id) else {
            return;
        };
        let cwd = pane
            .cwd
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        let (line, history, rows) = {
            let content = pane.backend.sync();
            // Locate the echoed command instead of trusting the poll-time
            // cursor: a fast command can finish between marker polls, leaving
            // the cursor on the next prompt and producing an empty range.
            let cursor = content.grid.cursor.point.line.0;
            let (history, rows) = block_snapshot(content);
            (block_start_line(content, command, cursor), history, rows)
        };
        // `sync` may be fresher than `last_content` (background panes keep
        // polling), so compensate older blocks for scroll the per-poll
        // adjustment could not see before adopting the fresh baseline.
        let delta = block_scroll_delta(pane.block_history, &pane.block_rows, history, &rows);
        let scroll = pane.block_scroll + delta;
        if delta != 0 {
            pane.blocks.shift_lines(delta as i32);
        }
        let id = pane.blocks.begin(command, cwd, Some(line), now_millis());
        pane.block_history = history;
        pane.block_rows = rows;
        pane.block_scroll = scroll;
        pane.active_block = Some(BlockStart { id, line, scroll });
    }

    /// Captures the output slice and closes the active block. Grid line numbers
    /// shift as output scrolls, so the stored history size is used to translate
    /// the original start line into the current coordinate space. When the
    /// marker batch already contains the next command, its first output row is
    /// an exclusive upper bound so a fast follow-up command is not absorbed.
    fn finish_block(&mut self, pane_id: u64, code: Option<i32>, next_command: Option<&str>) {
        let Some(pane) = self.pane_mut(pane_id) else {
            return;
        };
        let Some(start) = pane.active_block.take() else {
            return;
        };
        let command = pane
            .blocks
            .block(start.id)
            .map(|block| block.command.clone())
            .unwrap_or_default();
        let content = pane.backend.sync();
        let (history, rows) = block_snapshot(content);
        let delta = block_scroll_delta(pane.block_history, &pane.block_rows, history, &rows);
        let scroll = pane.block_scroll + delta;
        let cursor = content.grid.cursor.point.line.0;
        let end = block_end_line(content, next_command, cursor);
        let scrolled = (scroll - start.scroll) as i32;
        let mut from = start.line.saturating_sub(scrolled);
        if from > end {
            // The start position was lost because the cursor moved back past
            // it; fall back to the echoed command row.
            from = block_start_line(content, &command, end);
        }
        let lines = collect_block_lines(content, from, end);
        let output = clean_block_output(lines, &command);
        if delta != 0 {
            pane.blocks.shift_lines(delta as i32);
        }
        pane.blocks
            .finish(start.id, code, output, Some(end), now_millis());
        if let Some(block) = pane.blocks.block_mut(start.id) {
            // Translate the start into the current coordinate space once the
            // output has scrolled; later poll adjustments keep it stable.
            block.start_line = Some(from);
        }
        pane.block_history = history;
        pane.block_rows = rows;
        pane.block_scroll = scroll;
    }

    /// Reads the shell marker files and turns completed long tasks into events.
    /// Prompt hooks are also used by agent execute mode, so markers are still
    /// consumed when notifications are disabled.
    pub fn poll_tasks(&mut self, threshold: Option<Duration>, now: Instant) -> Vec<TaskFinished> {
        if threshold.is_none() {
            for tab in self.entries.values_mut() {
                for pane in tab.panes.iter_mut() {
                    // Notifications are off, but the prompt hooks may still be
                    // installed for agent execute mode, so keep marker state.
                    pane.badge = None;
                }
            }
        }
        if self
            .last_task_poll
            .is_some_and(|last| now.duration_since(last) < TASK_POLL_INTERVAL)
        {
            return Vec::new();
        }
        self.last_task_poll = Some(now);

        let mut finished = Vec::new();
        for pane_id in self
            .entries
            .values()
            .flat_map(|tab| tab.panes.iter().map(|pane| pane.backend.id))
            .collect::<Vec<_>>()
        {
            self.poll_pane(pane_id, threshold, now, &mut finished, true);
        }
        finished
    }

    /// Reads one pane's markers immediately, ignoring the normal poll interval.
    /// History keys use this so a command that started since the last poll is
    /// never mistaken for an idle prompt. The prompt snapshot is left to the
    /// regular poll; the fast path only needs the task state.
    pub fn refresh_task_state(
        &mut self,
        pane_id: u64,
        threshold: Option<Duration>,
        now: Instant,
    ) -> Vec<TaskFinished> {
        let pending = self.pane(pane_id).is_some_and(|pane| {
            pane.event_path.as_deref().is_some_and(|path| {
                std::fs::metadata(path)
                    .map(|metadata| metadata.len() != pane.event_offset)
                    .unwrap_or(false)
            })
        });
        if !pending {
            return Vec::new();
        }
        let mut finished = Vec::new();
        self.poll_pane(pane_id, threshold, now, &mut finished, false);
        finished
    }

    fn poll_pane(
        &mut self,
        pane_id: u64,
        threshold: Option<Duration>,
        now: Instant,
        finished: &mut Vec<TaskFinished>,
        refresh_prompt: bool,
    ) {
        // Keep block coordinates relative to the current scrollback so a
        // later command's output does not move older gutter dots.
        let mut output_changed = false;
        if let Some(pane) = self.pane_mut(pane_id) {
            // `last_content` is refreshed by the terminal view each frame;
            // avoid cloning the full grid just to read its history size.
            let (history, rows) = {
                let content = pane.backend.last_content();
                (content.grid.history_size(), screen_row_hashes(content))
            };
            output_changed = rows != pane.block_rows;
            let delta = block_scroll_delta(pane.block_history, &pane.block_rows, history, &rows);
            if delta != 0 {
                pane.blocks.shift_lines(delta as i32);
            }
            pane.block_history = history;
            pane.block_rows = rows;
            pane.block_scroll += delta;
        }
        // The shell writes the finish marker before printing the prompt.
        // Comparing the marker's write time with the last key press tells
        // whether the user typed at the fresh prompt before we read it.
        let marker_time = self.pane_mut(pane_id).and_then(|pane| {
            pane.event_path
                .as_deref()
                .and_then(|path| std::fs::metadata(path).ok())
                .and_then(|metadata| metadata.modified().ok())
        });
        let markers = self
            .pane_mut(pane_id)
            .map(read_task_markers)
            .unwrap_or_default();
        let mut saw_finish = false;
        for (index, marker) in markers.iter().enumerate() {
            match marker {
                CommandMarker::Started(command) => {
                    let name = command.clone().unwrap_or_else(|| "command".to_owned());
                    // The approved exec wrapper injects several lines that
                    // are not user commands; start_chat_task already
                    // registered the real command.
                    if is_exec_wrapper_line(&name) {
                        continue;
                    }
                    // Prompt-hook setup lines are shell input too; keep them
                    // out of suggestions.
                    if is_prompt_hook_setup_line(&name) {
                        continue;
                    }
                    if let Some(raw) = command.as_deref().filter(|raw| is_history_command(raw)) {
                        // Keep the raw text: a leading space still reaches
                        // `clean_command` so HIST_IGNORE_SPACE is honoured.
                        self.recent_commands.push(raw.to_owned());
                    }
                    self.start_block(pane_id, &name);
                    let keep_chat_timer = self
                        .pane_mut(pane_id)
                        .and_then(|pane| pane.task.as_ref())
                        .is_some_and(|task| task.from_chat && task.command.trim() == name.trim());
                    if !keep_chat_timer {
                        self.start_task(pane_id, name, false);
                    }
                }
                // Prompt boundaries are useful to shells without `C`/`D`
                // markers; block capture already keys off command markers.
                CommandMarker::PromptStart | CommandMarker::PromptEnd => {}
                CommandMarker::Cwd(path) => {
                    if let Some(pane) = self.pane_mut(pane_id) {
                        if pane.remote.is_none() && path.is_absolute() {
                            pane.verified_cwd = Some(path.clone());
                        }
                    }
                }
                CommandMarker::Finished(code) => {
                    let code = *code;
                    saw_finish = true;
                    if let Some(pane) = self.pane_mut(pane_id) {
                        // Keep the last prompt text; the cursor line may
                        // already contain a user keystroke at the new prompt.
                        // The match below only snapshots a fresh prompt with no
                        // later input.
                        pane.input_since_finish = input_after_marker(
                            pane.last_input,
                            marker_time,
                            pane.input_since_finish,
                        );
                    }
                    let next_command = markers[index + 1..].iter().find_map(|marker| {
                        let CommandMarker::Started(command) = marker else {
                            return None;
                        };
                        let command = command.clone().unwrap_or_else(|| "command".to_owned());
                        (!is_exec_wrapper_line(&command)).then_some(command)
                    });
                    self.finish_block(pane_id, code, next_command.as_deref());
                    if let Some(task) = self.finish_task(pane_id, code, now, threshold) {
                        finished.push(task);
                    }
                }
            }
        }
        // Keep a running test command's summary current without syncing or
        // re-scanning the grid for ordinary commands. Only plausible test
        // commands whose visible output changed are parsed, and only a bounded
        // tail of the output is collected.
        if output_changed {
            if let Some(pane) = self.pane_mut(pane_id) {
                if let Some(start) = pane.active_block {
                    let command = pane
                        .blocks
                        .block(start.id)
                        .map(|block| block.command.clone())
                        .unwrap_or_default();
                    if crate::test_results::command_looks_like_test_run(&command) {
                        let content = pane.backend.sync();
                        let (history, rows) = block_snapshot(content);
                        let delta = block_scroll_delta(
                            pane.block_history,
                            &pane.block_rows,
                            history,
                            &rows,
                        );
                        if delta != 0 {
                            pane.blocks.shift_lines(delta as i32);
                        }
                        pane.block_history = history;
                        pane.block_rows = rows;
                        pane.block_scroll += delta;
                        let cursor = content.grid.cursor.point.line.0;
                        let from = pane
                            .blocks
                            .block(start.id)
                            .and_then(|block| block.start_line)
                            .unwrap_or_else(|| block_start_line(content, &command, cursor))
                            .max(cursor.saturating_sub(LIVE_TEST_TAIL_LINES));
                        let lines = collect_block_lines(content, from, cursor);
                        let output = clean_block_output(lines, &command);
                        pane.blocks.update_streaming(start.id, output);
                    }
                }
            }
        }
        if refresh_prompt && !saw_finish {
            if let Some(pane) = self.pane_mut(pane_id) {
                if pane.notification_hooks && pane.task.is_none() {
                    let content = pane.backend.sync();
                    let current = prompt_line(content);
                    match pane.prompt_line.as_ref() {
                        // A stray key pressed and deleted again leaves the
                        // screen at the recorded prompt, so allow exec again
                        // without waiting for another command.
                        Some(expected) if current.text == expected.text => {
                            pane.input_since_finish = false;
                            pane.prompt_line = Some(current);
                        }
                        Some(_) if !pane.input_since_finish => {
                            // Refresh line/column after resize or background writes.
                            pane.prompt_line = Some(current);
                        }
                        None if !pane.input_since_finish => {
                            pane.prompt_line = Some(current);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn clear_tab_badges(&mut self, id: u64) {
        if let Some(tab) = self.entries.get_mut(&id) {
            for pane in tab.panes.iter_mut() {
                pane.badge = None;
            }
        }
    }

    /// Returns whether the updated pane is the visible one, so the caller can
    /// keep the OS window title in sync without background panes clobbering it.
    pub fn set_pane_title(&mut self, pane_id: u64, title: String) -> bool {
        let Some(tab_id) = self.tab_for_pane(pane_id) else {
            return false;
        };
        let active_tab = self.active == Some(tab_id);
        let Some(tab) = self.entries.get_mut(&tab_id) else {
            return false;
        };
        let Some(index) = tab.panes.iter().position(|pane| pane.backend.id == pane_id) else {
            return false;
        };
        tab.panes[index].title = title;
        pane_title_visible(active_tab, tab.active_pane, index)
    }

    pub fn tab_for_pane(&self, pane_id: u64) -> Option<u64> {
        self.entries.iter().find_map(|(id, tab)| {
            tab.panes
                .iter()
                .any(|pane| pane.backend.id == pane_id)
                .then_some(*id)
        })
    }

    pub fn pane_mut(&mut self, pane_id: u64) -> Option<&mut Pane> {
        self.entries
            .values_mut()
            .flat_map(|tab| tab.panes.iter_mut())
            .find(|pane| pane.backend.id == pane_id)
    }

    pub fn pane_running(&self, pane_id: u64) -> bool {
        self.entries
            .values()
            .flat_map(|tab| tab.panes.iter())
            .any(|pane| pane.backend.id == pane_id && pane.running)
    }

    pub fn has_pane(&self, pane_id: u64) -> bool {
        self.entries
            .values()
            .flat_map(|tab| tab.panes.iter())
            .any(|pane| pane.backend.id == pane_id)
    }

    /// Invalidates the idle-prompt snapshot when the user presses a key. Exec
    /// then refuses to inject until the screen matches the recorded empty prompt
    /// again, so a half-typed command can never be overwritten.
    pub fn note_user_input(&mut self, pane_id: u64) {
        if let Some(pane) = self.pane_mut(pane_id) {
            pane.input_since_finish = true;
            pane.last_input = Some(SystemTime::now());
        }
    }

    /// Whether the pane installed OSC 133 prompt hooks, so
    /// [`Self::pane_at_prompt`] can prove the shell is idle.
    pub fn prompt_hooks_active(&self, pane_id: u64) -> bool {
        self.pane(pane_id)
            .is_some_and(|pane| pane.notification_hooks)
    }

    /// Best-effort idle check from the OSC 133 command markers consumed by
    /// [`Self::poll_tasks`]. Without notification hooks no markers are emitted,
    /// so the shell cannot be proven idle and exec refuses to inject keystrokes.
    /// The recorded prompt line must still match too, so a user's half-typed
    /// command is never overwritten by an automatically allowed command.
    pub fn pane_at_prompt(&mut self, pane_id: u64) -> bool {
        self.pane_at_prompt_inner(pane_id, true)
    }

    /// Like [`Self::pane_at_prompt`], but ignores the "input since finish"
    /// flag. Only use this while an egui modal owns the keyboard: its
    /// keystrokes never reach the PTY but still set that flag. The prompt line
    /// and task checks still catch a busy shell or a partly typed command.
    pub fn pane_at_prompt_from_modal(&mut self, pane_id: u64) -> bool {
        self.pane_at_prompt_inner(pane_id, false)
    }

    fn pane_at_prompt_inner(&mut self, pane_id: u64, require_no_input: bool) -> bool {
        let Some(pane) = self.pane_mut(pane_id) else {
            return false;
        };
        if !pane.notification_hooks
            || pane.task.is_some()
            || (require_no_input && pane.input_since_finish)
        {
            return false;
        }
        let Some(expected) = pane.prompt_line.clone() else {
            return false;
        };
        let content = pane.backend.sync();
        prompt_line(content) == expected
    }

    pub fn pane_shell(&self, pane_id: u64) -> Option<&str> {
        self.entries
            .values()
            .flat_map(|tab| tab.panes.iter())
            .find(|pane| pane.backend.id == pane_id)
            .map(|pane| pane.shell.as_str())
    }

    /// Text before the cursor for ghost suggestions. Returning `None` while a
    /// command or a full-screen app is running keeps suggestions out of TUIs
    /// and interactive prompts. The grid is not re-synced here:
    /// `TerminalView::show` already refreshed `last_content`, so this reads the
    /// last rendered frame instead of cloning the whole grid a second time.
    ///
    /// Unlike the `Ctrl+R` path, this rejects a line where the cursor sits in
    /// the middle of the command. A character at the cursor or immediately
    /// after it counts as mid-line editing; a right prompt farther to the
    /// right does not suppress the suggestion.
    pub fn pane_ghost_input_line(&self, pane_id: u64) -> Option<String> {
        // Without prompt hooks `pane.task` is never populated, so a foreground
        // command cannot be detected. Keep suggestions off instead of risking
        // stale ghost text or writes into a running process.
        if !self.pane(pane_id)?.notification_hooks {
            return None;
        }
        self.pane_input_line_inner(pane_id, true)
    }

    /// Whether history search may run in this pane: prompt hooks are active,
    /// no command is running and the pane is not showing a full-screen
    /// application.
    pub fn pane_history_available(&self, pane_id: u64) -> bool {
        self.pane(pane_id).is_some_and(|pane| {
            pane.notification_hooks
                && history_input_allowed(
                    pane.task.is_some(),
                    pane.backend.last_content().terminal_mode,
                )
        })
    }

    /// Current shell input line with the recorded left prompt removed. Returns
    /// `None` while a command is running, in a full-screen app, or when the
    /// cursor is not at the end of the editable line.
    pub fn pane_command_input_line(&self, pane_id: u64) -> Option<String> {
        let line = self.pane_ghost_input_line(pane_id)?;
        let prefix = self.pane_prompt_prefix(pane_id)?;
        line.strip_prefix(&prefix).map(str::to_owned)
    }

    fn pane_input_line_inner(&self, pane_id: u64, require_end: bool) -> Option<String> {
        let pane = self.pane(pane_id)?;
        let content = pane.backend.last_content();
        if !history_input_allowed(pane.task.is_some(), content.terminal_mode) {
            return None;
        }
        let cursor = content.grid.cursor.point;
        // A long command wraps onto continuation rows marked by WRAPLINE on
        // the last cell of the preceding row. Start from the first row of the
        // logical line so the full typed command is reconstructed.
        let top = content.grid.topmost_line().0;
        let last_column = content.grid.last_column();
        let mut start_line = cursor.line.0;
        while start_line > top {
            let previous = start_line - 1;
            if content.grid[Line(previous)][last_column]
                .flags
                .contains(Flags::WRAPLINE)
            {
                start_line = previous;
            } else {
                break;
            }
        }
        let cells = content.grid.display_iter().map(|indexed| {
            (
                indexed.point.line.0,
                indexed.point.column.0,
                indexed.c,
                indexed
                    .cell
                    .flags
                    .contains(alacritty_terminal::term::cell::Flags::WIDE_CHAR_SPACER),
            )
        });
        if start_line == cursor.line.0 {
            input_line_from_cells(cursor.line.0, cursor.column.0, cells, require_end)
        } else {
            input_line_from_wrapped_cells(
                start_line,
                cursor.line.0,
                cursor.column.0,
                cells,
                require_end,
            )
        }
    }

    fn pane(&self, pane_id: u64) -> Option<&Pane> {
        self.entries
            .values()
            .flat_map(|tab| tab.panes.iter())
            .find(|pane| pane.backend.id == pane_id)
    }

    /// Drains commands observed by the shell hooks since the last poll.
    pub fn take_recent_commands(&mut self) -> Vec<String> {
        std::mem::take(&mut self.recent_commands)
    }

    /// Prompt text recorded at the last idle prompt.
    #[allow(dead_code)]
    pub fn pane_prompt(&self, pane_id: u64) -> Option<String> {
        self.entries
            .values()
            .flat_map(|tab| tab.panes.iter())
            .find(|pane| pane.backend.id == pane_id)
            .and_then(|pane| pane.prompt_line.as_ref().map(|line| line.text.clone()))
    }

    /// Left prompt recorded at the last idle prompt. Unlike a full prompt line
    /// this stops at the cursor, so a right prompt is not included and can be
    /// stripped from the typed command before matching history.
    pub fn pane_prompt_prefix(&self, pane_id: u64) -> Option<String> {
        self.entries
            .values()
            .flat_map(|tab| tab.panes.iter())
            .find(|pane| pane.backend.id == pane_id)
            .and_then(|pane| pane.prompt_line.as_ref().map(|line| line.prefix.clone()))
    }

    pub fn pane_title(&self, pane_id: u64) -> Option<&str> {
        self.entries
            .values()
            .flat_map(|tab| tab.panes.iter())
            .find(|pane| pane.backend.id == pane_id)
            .map(|pane| pane.title.as_str())
    }

    /// Working directory reported by the shell's prompt hook. This is separate
    /// from the advisory OSC title and is absent until the shell reports it.
    pub fn pane_verified_cwd(&self, pane_id: u64) -> Option<&Path> {
        self.entries
            .values()
            .flat_map(|tab| tab.panes.iter())
            .find(|pane| pane.backend.id == pane_id)
            .filter(|pane| pane.remote.is_none())
            .and_then(|pane| pane.verified_cwd.as_deref())
    }

    pub fn active_pane_id(&self) -> Option<u64> {
        let tab = self.active_tab()?;
        tab.panes.get(tab.active_pane).map(|pane| pane.backend.id)
    }

    pub fn active_log_follow_active(&self) -> bool {
        self.active_pane_id()
            .and_then(|id| self.pane(id))
            .is_some_and(|pane| pane.log_follow.is_active())
    }

    /// Source and loaded state of the active pane's project environment.
    pub fn active_environment(&self) -> Option<&ActiveEnvironment> {
        let tab = self.active_tab()?;
        tab.panes
            .get(tab.active_pane.min(tab.panes.len().saturating_sub(1)))
            .and_then(|pane| pane.environment.as_ref())
    }

    #[allow(dead_code)] // Used by the binary crate; the library crate compiles tabs without it.
    pub(crate) fn pane_exec_environment(&self, pane_id: u64) -> Option<&LoadedEnvironment> {
        self.pane(pane_id)
            .and_then(|pane| pane.exec_environment.as_ref())
    }

    pub fn pane_position(&self) -> Option<(usize, usize)> {
        let tab = self.active_tab()?;
        let position = tab
            .layout
            .pane_indices()
            .iter()
            .position(|index| *index == tab.active_pane)
            .unwrap_or(tab.active_pane);
        Some((position + 1, tab.panes.len()))
    }

    pub fn toggle_broadcast(&mut self) -> bool {
        let Some(tab) = self.active.and_then(|id| self.entries.get_mut(&id)) else {
            return false;
        };
        tab.broadcast = !tab.broadcast;
        tab.broadcast
    }

    pub fn set_broadcast(&mut self, enabled: bool) -> bool {
        let Some(tab) = self.active.and_then(|id| self.entries.get_mut(&id)) else {
            return false;
        };
        tab.broadcast = enabled;
        tab.broadcast
    }

    pub fn broadcast_active(&self) -> bool {
        self.active_tab().is_some_and(|tab| tab.broadcast)
    }

    /// Chat visibility is per tab so opening a chat in one tab does not change
    /// the view in another.
    pub fn chat_open(&self) -> bool {
        self.active_tab().is_some_and(|tab| tab.chat_open)
    }

    pub fn set_chat_open(&mut self, open: bool) {
        if let Some(tab) = self.active_tab_mut() {
            tab.chat_open = open;
        }
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.active.and_then(|id| self.entries.get(&id))
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.active.and_then(|id| self.entries.get_mut(&id))
    }

    /// Compat: old code addressed tabs by id with a direct backend field.
    /// New model keys tabs by first pane id; panes have their own ids.
    /// Accepts either a tab id or any pane id in that tab.
    pub fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
        if self.entries.contains_key(&id) {
            return self.entries.get_mut(&id);
        }
        let tab_id = self.tab_for_pane(id)?;
        self.entries.get_mut(&tab_id)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn try_iter(&self) -> impl Iterator<Item = (u64, PtyEvent)> + '_ {
        self.events.try_iter()
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingHookStep {
    Wait(Duration),
    Retry,
    Fallback,
}

/// Startup, prompt, and retry state evaluated by [`pending_hook_step`].
struct PendingHookState {
    wrapper_started: bool,
    rc_started: bool,
    prompt_visible: bool,
    prompt_empty: bool,
    busy: bool,
    retries: u8,
}

/// Decides when a pending zsh hook check waits, retries, or types the PTY
/// fallback. A starting wrapper gets time for slow user startup files; once
/// `.zshrc` has begun, an early theme prompt still retries until hooks load
/// or the `.zshrc` finishes. The prompt fallback only runs when `.zshrc` never
/// began (a bypassed wrapper or a user config that disabled RCS), with a
/// bounded startup window for unusual prompts.
fn pending_hook_step(now: Instant, deadline: Instant, state: PendingHookState) -> PendingHookStep {
    if now < deadline {
        return PendingHookStep::Wait(deadline.saturating_duration_since(now));
    }
    if state.busy {
        return PendingHookStep::Retry;
    }
    if state.rc_started {
        // `.zshrc` is still running, even if the prompt is already visible
        // (for example a theme's instant prompt). Wait for startup to finish.
        return PendingHookStep::Retry;
    }
    if state.prompt_visible {
        return if state.prompt_empty {
            PendingHookStep::Fallback
        } else {
            PendingHookStep::Retry
        };
    }
    if state.wrapper_started {
        // Slow user startup files are still running; hooks will follow.
        return PendingHookStep::Retry;
    }
    if state.retries < ZSH_WRAPPER_MAX_STARTUP_RETRIES {
        PendingHookStep::Retry
    } else {
        PendingHookStep::Fallback
    }
}

/// Returns whether the shell prompt is visible on the cursor row and whether
/// the row has nothing typed after it. Prompt visibility uses cells before the
/// cursor, while emptiness checks the full captured row so moving the cursor
/// back to the prompt cannot hide a half-typed command.
fn cursor_prompt_state(pane: &mut Pane) -> (bool, bool) {
    let content = pane.backend.sync();
    prompt_state(content)
}

fn prompt_state(content: &RenderableContent) -> (bool, bool) {
    let line = prompt_line(content);
    let prefix = line.prefix.trim_end();
    let with_space = format!("{prefix} ");
    let visible = crate::blocks::split_prompt(prefix).is_some()
        || crate::blocks::split_prompt(&with_space).is_some();
    let empty = crate::blocks::is_prompt_only_line(&line.text);
    (visible, empty)
}

#[derive(Debug, PartialEq, Eq)]
struct RestoredPane {
    cwd: Option<PathBuf>,
    remote: Option<RemoteSession>,
    live_session: Option<LiveSession>,
    title: Option<String>,
    bookmarks: Vec<CommandBlock>,
}

#[derive(Debug, PartialEq)]
struct RestoredTab {
    panes: Vec<RestoredPane>,
    layout: PaneTree,
    active_pane: usize,
}

/// Builds the layout to restore without touching the live tabs. Besides making
/// the success path testable, this clamps saved indices and keeps a tab without
/// panes from creating an empty tab.
fn restore_plan(workspace: &Workspace) -> Vec<RestoredTab> {
    let mut tabs = Vec::new();
    for snapshot in &workspace.tabs {
        let Some(first) = snapshot.panes.first() else {
            continue;
        };
        let mut panes = vec![RestoredPane {
            // Older snapshots may only have the tab-level directory.
            cwd: if first.remote.is_none() {
                snapshot_cwd(first.cwd.as_deref()).or_else(|| snapshot_cwd(snapshot.cwd.as_deref()))
            } else {
                None
            },
            remote: first.remote.clone(),
            live_session: if first.remote.is_none() {
                first.live_session.clone()
            } else {
                None
            },
            title: first.title.clone().filter(|title| !title.is_empty()),
            bookmarks: first.bookmarks.clone(),
        }];
        for pane_snapshot in snapshot.panes.iter().skip(1).take(MAX_PANES - 1) {
            panes.push(RestoredPane {
                cwd: if pane_snapshot.remote.is_none() {
                    snapshot_cwd(pane_snapshot.cwd.as_deref())
                } else {
                    None
                },
                remote: pane_snapshot.remote.clone(),
                live_session: if pane_snapshot.remote.is_none() {
                    pane_snapshot.live_session.clone()
                } else {
                    None
                },
                title: pane_snapshot
                    .title
                    .clone()
                    .filter(|title| !title.is_empty()),
                bookmarks: pane_snapshot.bookmarks.clone(),
            });
        }
        let pane_count = panes.len();
        let layout = snapshot
            .layout
            .sanitized(pane_count)
            .unwrap_or_else(|| PaneTree::even_split(SplitAxis::Vertical, pane_count));
        tabs.push(RestoredTab {
            active_pane: restored_active_pane(snapshot.active_pane, pane_count),
            layout,
            panes,
        });
    }
    tabs
}

fn cleanup_live_hook_dir(session: Option<&LiveSession>) {
    if let Some(hook_dir) = session.and_then(|session| session.hook_dir.as_deref()) {
        cleanup_hook_dir_name(hook_dir);
    }
}

/// Best-effort termination of a live session when its pane is explicitly
/// closed. Normal app exit and workspace switches use `clear`, which leaves
/// sessions running so they can be reattached from the restored layout.
fn kill_live_session(session: &LiveSession) {
    match LiveSessionHost::detect() {
        Ok(host) => {
            if let Err(err) = host.kill_session(session) {
                log::warn!("failed to close live session {}: {err}", session.name);
            }
        }
        Err(err) => log::warn!(
            "could not resolve tmux to close live session {}: {err}",
            session.name
        ),
    }
}

/// Terminates detached live sessions recorded in a saved workspace that is
/// being discarded, so deleting the layout cannot leave unreachable tmux
/// sessions. Sessions still attached by another repterm instance are left
/// alone rather than terminating that instance's running processes.
#[allow(dead_code)] // Called by the app binary, which is separate from the headless lib target.
pub(crate) fn kill_live_sessions_in_workspace(workspace: &Workspace) {
    let Ok(host) = LiveSessionHost::detect() else {
        return;
    };
    for tab in &workspace.tabs {
        for pane in &tab.panes {
            if let Some(session) = pane.live_session.as_ref() {
                match host.inspect(session) {
                    Ok(crate::live_session::LiveSessionState::Detached) => {
                        kill_live_session(session);
                        cleanup_live_hook_dir(Some(session));
                    }
                    Ok(crate::live_session::LiveSessionState::Missing) => {
                        cleanup_live_hook_dir(Some(session));
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Stages every spawn in `pending` and only swaps it into `tabs` once all of
/// them succeed. A transient PTY failure therefore cannot destroy the current
/// layout or leave a partially restored workspace behind.
fn restore_transactional(
    tabs: &mut Tabs,
    workspace: &Workspace,
    prompt_hooks: bool,
    mut spawn: impl FnMut(
        &mut Tabs,
        Option<PathBuf>,
        Option<RemoteSession>,
        Option<LiveSession>,
        bool,
    ) -> Result<Pane, BoxError>,
) -> Result<(), BoxError> {
    let mut pending: Vec<(u64, Tab)> = Vec::new();
    // Every pane spawned during staging, including panes of a tab that is
    // still being built when a later spawn fails.
    let mut staged_files: Vec<(Option<PathBuf>, Option<PathBuf>)> = Vec::new();
    // Newly created live sessions from staged panes, killed if staging fails.
    let mut staged_live_sessions: Vec<LiveSession> = Vec::new();
    let mut stage = || -> Result<(), BoxError> {
        for restored in restore_plan(workspace) {
            let mut panes = restored.panes.into_iter();
            let Some(first) = panes.next() else {
                continue;
            };
            let mut pane = spawn(
                tabs,
                first.cwd,
                first.remote,
                first.live_session,
                prompt_hooks,
            )?;
            staged_files.push((pane.event_path.clone(), pane.setup_dir.clone()));
            if pane.live_session_created {
                if let Some(session) = pane.live_session.as_ref() {
                    staged_live_sessions.push(session.clone());
                }
            }
            if let Some(title) = first.title.filter(|_| pane.remote.is_none()) {
                pane.title = title;
            }
            pane.blocks.restore_bookmarks(first.bookmarks);
            let mut tab = Tab {
                panes: vec![pane],
                layout: restored.layout,
                active_pane: 0,
                broadcast: false,
                chat_open: false,
            };
            for restored_pane in panes {
                let mut pane = spawn(
                    tabs,
                    restored_pane.cwd,
                    restored_pane.remote,
                    restored_pane.live_session,
                    prompt_hooks,
                )?;
                staged_files.push((pane.event_path.clone(), pane.setup_dir.clone()));
                if pane.live_session_created {
                    if let Some(session) = pane.live_session.as_ref() {
                        staged_live_sessions.push(session.clone());
                    }
                }
                if let Some(title) = restored_pane.title.filter(|_| pane.remote.is_none()) {
                    pane.title = title;
                }
                pane.blocks.restore_bookmarks(restored_pane.bookmarks);
                tab.panes.push(pane);
            }
            tab.active_pane = restored.active_pane;
            let id = tab.panes[0].backend.id;
            pending.push((id, tab));
        }
        if pending.is_empty() {
            let pane = spawn(tabs, None, None, None, prompt_hooks)?;
            staged_files.push((pane.event_path.clone(), pane.setup_dir.clone()));
            if pane.live_session_created {
                if let Some(session) = pane.live_session.as_ref() {
                    staged_live_sessions.push(session.clone());
                }
            }
            let id = pane.backend.id;
            pending.push((
                id,
                Tab {
                    panes: vec![pane],
                    layout: PaneTree::pane(0),
                    active_pane: 0,
                    broadcast: false,
                    chat_open: false,
                },
            ));
        }
        Ok(())
    };
    if let Err(err) = stage() {
        for (event_path, setup_dir) in &staged_files {
            cleanup_pane_files(event_path.as_deref(), setup_dir.as_deref());
        }
        for session in &staged_live_sessions {
            kill_live_session(session);
        }
        return Err(err);
    }
    tabs.clear();
    let mut ids = Vec::with_capacity(pending.len());
    for (id, tab) in pending {
        ids.push(id);
        tabs.entries.insert(id, tab);
    }
    tabs.active = restored_active_tab(workspace.active_tab, ids.len()).map(|index| ids[index]);
    Ok(())
}

impl Tab {
    pub fn backend_mut(&mut self) -> &mut TerminalBackend {
        &mut self.panes[self.active_pane].backend
    }

    pub fn title(&self) -> &str {
        self.panes
            .get(self.active_pane)
            .map(|pane| pane.title.as_str())
            .unwrap_or("shell")
    }
}

/// History input is only safe at a normal shell prompt, never while a command
/// is running or an application owns the alternate screen.
fn history_input_allowed(in_task: bool, terminal_mode: alacritty_terminal::term::TermMode) -> bool {
    !in_task && !terminal_mode.contains(alacritty_terminal::term::TermMode::ALT_SCREEN)
}

/// Commands that should be offered as history suggestions. Empty markers and
/// the prompt hooks' own setup lines are skipped, and a leading space is kept
/// so the caller can honour `HIST_IGNORE_SPACE`.
fn is_history_command(command: &str) -> bool {
    !command.trim().is_empty() && !is_internal_history_command(command)
}

/// Returns whether a command is internal shell scaffolding that must stay out
/// of history and suggestions: the approved-exec wrapper or prompt-hook setup.
pub(crate) fn is_internal_history_command(command: &str) -> bool {
    is_exec_wrapper_line(command) || is_prompt_hook_setup_line(command)
}

/// Extracts the text before the cursor from terminal cells. Wide characters
/// occupy one string character but two cells, so the spacer cell is skipped.
/// With `require_end`, non-whitespace text at or immediately beside the cursor
/// marks mid-line editing and returns `None`. Text farther right (a right
/// prompt) is ignored.
fn input_line_from_cells<I>(
    cursor_line: i32,
    cursor_column: usize,
    cells: I,
    require_end: bool,
) -> Option<String>
where
    I: IntoIterator<Item = (i32, usize, char, bool)>,
{
    input_line_from_wrapped_cells(cursor_line, cursor_line, cursor_column, cells, require_end)
}

/// Like [`input_line_from_cells`], but joins every physical row from
/// `start_line` through `cursor_line` so a wrapped command is returned whole.
fn input_line_from_wrapped_cells<I>(
    start_line: i32,
    cursor_line: i32,
    cursor_column: usize,
    cells: I,
    require_end: bool,
) -> Option<String>
where
    I: IntoIterator<Item = (i32, usize, char, bool)>,
{
    let mut cells: Vec<(i32, usize, char)> = cells
        .into_iter()
        .filter(|(line_index, _, _, spacer)| {
            *line_index >= start_line && *line_index <= cursor_line && !*spacer
        })
        .map(|(line_index, column, ch, _)| (line_index, column, ch))
        .collect();
    cells.sort_unstable_by_key(|(line_index, column, _)| (*line_index, *column));
    if require_end {
        let after_cursor = cursor_column.saturating_add(1);
        let editing_near_cursor = cells.iter().any(|(line_index, column, ch)| {
            *line_index == cursor_line
                && *column >= cursor_column
                && *column <= after_cursor
                && !ch.is_whitespace()
        });
        if editing_near_cursor {
            return None;
        }
    }
    Some(
        cells
            .into_iter()
            .filter(|(line_index, column, _)| {
                *line_index < cursor_line || (*line_index == cursor_line && *column < cursor_column)
            })
            .map(|(_, _, ch)| ch)
            .collect(),
    )
}

fn snapshot_cwd(cwd: Option<&str>) -> Option<PathBuf> {
    cwd.map(PathBuf::from).filter(|path| path.is_dir())
}

fn evaluate_finished_task(
    task: &RunningTask,
    tab_id: u64,
    tab_number: usize,
    code: Option<i32>,
    now: Instant,
    threshold: Option<Duration>,
    focused: bool,
) -> Option<(TaskFinished, Option<TaskBadge>)> {
    let threshold = threshold?;
    let elapsed = now.saturating_duration_since(task.started);
    if elapsed < threshold {
        return None;
    }
    let finished = TaskFinished {
        tab_id,
        tab_number,
        command: task.command.clone(),
        code,
        elapsed,
        focused,
        detail: None,
    };
    if !finished.should_notify() {
        return None;
    }
    let badge = (!focused).then(|| TaskBadge::from_exit_code(code));
    Some((finished, badge))
}

fn prompt_line(content: &RenderableContent) -> PromptLine {
    let point = content.grid.cursor.point;
    // Capture the whole row, not only the prefix before the cursor. A user
    // who types a command and moves the cursor left would otherwise look like
    // an empty prompt, and exec would overwrite the half-typed line.
    let width = content.grid.columns().max(point.column.0 + 1);
    let mut cells = vec![' '; width];
    let mut prefix_cells: Vec<(usize, char)> = Vec::new();
    for indexed in content.grid.display_iter() {
        if indexed.point.line == point.line {
            if let Some(cell) = cells.get_mut(indexed.point.column.0) {
                *cell = indexed.c;
            }
            if indexed.point.column.0 < point.column.0
                && !indexed
                    .cell
                    .flags
                    .contains(alacritty_terminal::term::cell::Flags::WIDE_CHAR_SPACER)
            {
                prefix_cells.push((indexed.point.column.0, indexed.c));
            }
        }
    }
    prefix_cells.sort_unstable_by_key(|(column, _)| *column);
    let text: String = cells.into_iter().collect();
    PromptLine {
        line: point.line.0,
        column: point.column.0,
        text: text.trim_end().to_owned(),
        prefix: prefix_cells.into_iter().map(|(_, ch)| ch).collect(),
    }
}

/// Returns the last row that belongs to a finished block. When the marker batch
/// already contains the next command, that command's echo row (and everything
/// after it) is excluded so a fast follow-up is not absorbed into the previous
/// block.
fn block_end_line(content: &RenderableContent, next_command: Option<&str>, cursor: i32) -> i32 {
    match next_command {
        Some(next) => command_echo_lines(content, next, cursor)
            .map(|(echo_start, _)| cursor.min(echo_start.saturating_sub(1)))
            // The next echo was not found; keep the cursor bound instead of
            // subtracting rows blindly from the fallback.
            .unwrap_or(cursor),
        None => cursor,
    }
}

/// Finds the row where the shell echoed the command and returns the first
/// output line (the echo row plus one). Scanning the grid instead of trusting
/// the poll-time cursor keeps capture correct when a command starts and
/// finishes between marker polls.
fn block_start_line(content: &RenderableContent, command: &str, fallback: i32) -> i32 {
    command_echo_lines(content, command, fallback)
        // The command echo can span several wrapped rows; output starts after
        // the last one.
        .map(|(_, echo_end)| echo_end + 1)
        .unwrap_or(fallback)
}

/// Finds the nearest physical row range at or before `fallback` where the shell
/// echoed `command` at a prompt. Scanning backwards returns the most recent
/// occurrence, so running the same command twice binds each block to its own
/// run, and long sessions avoid building strings for every older row. Rows
/// joined by the terminal's wrap flag are combined before matching, so a
/// command longer than the pane width still matches.
fn command_echo_lines(
    content: &RenderableContent,
    command: &str,
    fallback: i32,
) -> Option<(i32, i32)> {
    let command = command.trim();
    if command.is_empty() {
        return None;
    }
    let top = content.grid.topmost_line().0;
    let last_column = content.grid.last_column();
    let columns = content.grid.columns();
    let mut line = fallback.min(content.grid.bottommost_line().0);
    while line >= top {
        let echo_end = line;
        // Walk up while the previous row wraps into the current one so wrapped
        // command echoes are matched as a single line.
        let mut echo_start = line;
        while echo_start > top {
            let previous = echo_start - 1;
            if content.grid[Line(previous)][last_column]
                .flags
                .contains(Flags::WRAPLINE)
            {
                echo_start -= 1;
            } else {
                break;
            }
        }
        let mut text = String::new();
        for echo_line in echo_start..=echo_end {
            let row = &content.grid[Line(echo_line)];
            for column in 0..columns {
                text.push(row[Column(column)].c);
            }
        }
        if echoed_command(&text, command) {
            return Some((echo_start, echo_end));
        }
        line = echo_start - 1;
    }
    None
}

/// Whether a row looks like the shell echoing `command` at a prompt.
fn echoed_command(text: &str, command: &str) -> bool {
    let text = text.trim();
    if let Some((_, rest)) = crate::blocks::split_prompt(text) {
        return rest.trim() == command;
    }
    let Some(prefix) = text.strip_suffix(command) else {
        return false;
    };
    let prefix = prefix.trim_end();
    if prefix.is_empty() {
        return true;
    }
    let prompt_end = prefix
        .chars()
        .last()
        .is_some_and(|ch| matches!(ch, '$' | '#' | '%' | '>' | '❯' | 'λ'));
    // Shells such as fish use a `>` prompt that the generic detector does not
    // parse; require a recognizable path or user/host prefix as well.
    prompt_end
        && ['@', ':', '~', '/']
            .iter()
            .any(|marker| prefix.contains(*marker))
}

/// Collects the row fingerprints and history size used to track scrolling.
fn block_snapshot(content: &RenderableContent) -> (usize, Vec<u64>) {
    (content.grid.history_size(), screen_row_hashes(content))
}

/// Advances the monotonic scroll offset by the number of lines the grid has
/// scrolled since the previous snapshot. Before the scrollback cap, the change
/// in `history_size` is exact. Once the cap is reached `history_size` stops
/// changing while alacritty keeps rotating rows, so recover the shift by
/// matching the live screen against the previous one.
fn block_scroll_delta(prev_history: usize, prev_rows: &[u64], history: usize, rows: &[u64]) -> i64 {
    if history > prev_history {
        // Growth in `history_size` normally equals the scroll amount, but the
        // poll that first reaches the cap can hide the overflow. Aligning the
        // live screen recovers scroll that happened past the cap in the same
        // interval, so take whichever count is larger.
        let by_history = (history - prev_history) as i64;
        let by_screen = screen_scroll_delta(prev_rows, rows) as i64;
        return by_history.max(by_screen);
    }
    if history < prev_history {
        return history as i64 - prev_history as i64;
    }
    screen_scroll_delta(prev_rows, rows) as i64
}

/// Hashes the visible screen rows (line 0 through the last screen line) so a
/// capped-scrollback rotation can be detected without cloning the whole grid.
fn screen_row_hashes(content: &RenderableContent) -> Vec<u64> {
    let screen = content.grid.screen_lines();
    let columns = content.grid.columns();
    (0..screen as i32)
        .map(|line| {
            let row = &content.grid[Line(line)];
            let mut hash = 0xcbf2_9ce4_8422_2325u64;
            for column in 0..columns {
                hash ^= u64::from(row[Column(column)].c as u32);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            hash
        })
        .collect()
}

/// Returns how many rows the live screen shifted up between two snapshots.
/// Content moves up as new output scrolls in, so current row `i` matches
/// previous row `i + shift`. Only a shift that aligns every overlapping row is
/// accepted, which avoids treating a redrawn prompt as a scroll.
fn screen_scroll_delta(prev: &[u64], current: &[u64]) -> usize {
    let len = prev.len().min(current.len());
    if len < 2 || prev[..len] == current[..len] {
        return 0;
    }
    for shift in 1..len {
        let overlap = len - shift;
        if overlap < 2 {
            break;
        }
        if (0..overlap).all(|index| prev[index + shift] == current[index]) {
            return shift;
        }
    }
    0
}

/// Collects full rows between two absolute grid lines, including scrollback.
/// Rows above the retained history are clamped rather than rejected.
fn collect_block_lines(content: &RenderableContent, from: i32, to: i32) -> Vec<String> {
    if to < from {
        return Vec::new();
    }
    let top = content.grid.topmost_line().0.max(from);
    let mut rows: BTreeMap<i32, Vec<char>> = BTreeMap::new();
    // `iter_from` starts *after* its point, so begin at the previous row's
    // last column to include column zero of the first row.
    let start = Point::new(Line(top.saturating_sub(1)), content.grid.last_column());
    for indexed in content.grid.iter_from(start) {
        if indexed.point.line.0 > to {
            break;
        }
        rows.entry(indexed.point.line.0)
            .or_default()
            .push(indexed.c);
    }
    rows.into_values()
        .map(|chars| chars.into_iter().collect::<String>().trim_end().to_owned())
        .collect()
}

/// Drops the command echo and any prompt that raced ahead of the finish marker,
/// then trims blank rows from both ends.
fn clean_block_output(mut lines: Vec<String>, command: &str) -> String {
    while lines
        .last()
        .is_some_and(|line| line.trim().is_empty() || crate::blocks::is_prompt_only_line(line))
    {
        lines.pop();
    }
    if let Some(first) = lines.first() {
        let echoed = crate::blocks::split_prompt(first)
            .map(|(_, rest)| rest.trim() == command.trim())
            .unwrap_or(false);
        if echoed || first.trim() == command.trim() {
            lines.remove(0);
        }
    }
    lines.join("\n").trim_matches('\n').to_owned()
}

/// Text on the grid line that currently holds the cursor. Authentication
/// prompts are written without a trailing newline, so this is where OpenSSH
/// waits for a password, passphrase or host-key answer.
fn terminal_cursor_line(pane: &mut Pane) -> String {
    let content = pane.backend.sync();
    let line = content.grid.cursor.point.line;
    let row = &content.grid[line];
    (0..content.grid.columns())
        .map(|column| row[Column(column)].c)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

fn terminal_error_line(pane: &mut Pane) -> Option<String> {
    let content = pane.backend.sync();
    let mut lines: BTreeMap<i32, String> = BTreeMap::new();
    for indexed in content.grid.display_iter() {
        lines
            .entry(indexed.point.line.0)
            .or_default()
            .push(indexed.c);
    }
    let lines: Vec<String> = lines
        .into_values()
        .map(|line| line.trim_end().to_owned())
        .collect();
    first_error_line(&lines)
}

pub fn select_active_after_removal(ids: &[u64], removed: u64, current: Option<u64>) -> Option<u64> {
    if ids.is_empty() {
        return None;
    }
    if current != Some(removed) {
        return current.filter(|id| ids.contains(id));
    }
    match ids.binary_search(&removed) {
        Ok(index) => ids
            .get(index + 1)
            .or_else(|| ids.get(index.wrapping_sub(1)))
            .copied(),
        Err(index) => ids
            .get(index)
            .or_else(|| ids.get(index.wrapping_sub(1)))
            .copied(),
    }
}

pub fn select_relative(ids: &[u64], current: Option<u64>, delta: isize) -> Option<u64> {
    if ids.is_empty() {
        return None;
    }
    let index = current
        .and_then(|id| ids.binary_search(&id).ok())
        .unwrap_or(0);
    let next = (index as isize + delta).rem_euclid(ids.len() as isize) as usize;
    ids.get(next).copied()
}

fn active_pane_after_removal(active: usize, removed: usize, remaining: usize) -> usize {
    if remaining == 0 {
        return 0;
    }
    let active = if removed < active { active - 1 } else { active };
    active.min(remaining - 1)
}

fn can_add_pane(count: usize) -> bool {
    count < MAX_PANES
}

fn restored_active_tab(active_tab: usize, tab_count: usize) -> Option<usize> {
    (tab_count > 0).then(|| active_tab.min(tab_count - 1))
}

fn restored_active_pane(active_pane: usize, pane_count: usize) -> usize {
    active_pane.min(pane_count.saturating_sub(1))
}

fn pane_close_removes_tab(count: usize) -> bool {
    count <= 1
}

fn pane_title_visible(active_tab: bool, active_pane: usize, pane_index: usize) -> bool {
    active_tab && active_pane == pane_index
}

#[cfg(test)]
mod tests;
