use super::chat::ChatStore;
use super::history_palette::HistoryState;
use super::palette::PaletteState;
use super::project_env::ProjectEnvState;
use super::search::SearchState;
use super::settings::SettingsForm;
use super::{command_explain, container_panel, ports_panel, problems, system_panel, App};
use crate::fonts::FontCatalog;
use crate::llm::new_session_id;
use crate::persistence::{self, SessionState};
use crate::session::SessionStats;
use crate::tabs::Tabs;
use crate::theme;
use std::collections::{HashMap, HashSet};

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        cli_workspace: Option<String>,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let settings = crate::settings::load();
        // Command blocks rely on the same OSC prompt hooks as execute mode and
        // notifications, so install them for every supported shell.
        let prompt_hooks = true;
        let load_report = if settings.remember_session {
            persistence::load_report()
        } else {
            persistence::SessionLoadReport::default()
        };
        let mut session_warning = (!load_report.warnings.is_empty()).then(|| {
            load_report
                .warnings
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        });
        let loaded = load_report.state;
        let mut session = loaded.clone().unwrap_or_else(SessionState::new);
        let workspace = cli_workspace
            .or_else(|| Some(session.active_workspace.clone()))
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| persistence::DEFAULT_WORKSPACE.to_owned());
        session.active_workspace = workspace.clone();
        if settings.remember_session {
            if let Err(err) = persistence::set_active_workspace(&workspace) {
                log::warn!("failed to save active workspace: {err}");
            }
        }

        let mut tabs = Tabs::new();
        tabs.set_terminal_images(settings.terminal_images);
        // Hold a lock for the whole process so a second instance can tell a
        // live workspace from a crashed one and so two `--workspace` instances
        // never mark each other's autosaves as crashes. A busy lock suppresses
        // crash detection and autosave because another instance owns the file.
        let mut another_instance = false;
        let instance_lock = if settings.remember_session {
            match persistence::lock_workspace(&workspace) {
                Ok(lock) => {
                    another_instance = lock.is_none();
                    lock
                }
                Err(err) => {
                    log::warn!("failed to lock session workspace: {err}");
                    None
                }
            }
        } else {
            None
        };
        // Only the workspace owner may attach or create live sessions; a
        // second instance must stay layout-only instead of adopting and later
        // closing another instance's tmux sessions.
        let live_sessions =
            settings.live_sessions && settings.remember_session && instance_lock.is_some();
        tabs.set_live_sessions(live_sessions);
        let mut crash_snapshot = loaded
            .as_ref()
            .filter(|state| !another_instance && persistence::needs_recovery(state, &workspace))
            .cloned();
        let mut restore_failed = false;
        if crash_snapshot.is_none() {
            if let Some(snapshot) = session.workspaces.get(&workspace).cloned() {
                // Disabled live sessions: we own this workspace, so close the
                // detached tmux sessions before restore drops their metadata.
                if !live_sessions && instance_lock.is_some() {
                    crate::tabs::kill_live_sessions_in_workspace(&snapshot);
                }
                if let Err(err) = tabs.restore(&cc.egui_ctx, &snapshot, prompt_hooks) {
                    log::error!("failed to restore session: {err}");
                    restore_failed = true;
                }
            }
        }
        if restore_failed {
            // The restore is transactional, so the saved layout is still intact.
            // Keep it recoverable and suppress autosave until the user retries
            // or discards; otherwise the blank fallback tab would overwrite it.
            crash_snapshot = Some(session.clone());
        }
        if tabs.is_empty() {
            // A crash-recovery fallback shell is temporary and is discarded if
            // the user later restores the saved workspace, so it must not
            // create an untracked live session.
            tabs.set_live_sessions(live_sessions && crash_snapshot.is_none());
            tabs.add(&cc.egui_ctx, prompt_hooks)?;
            tabs.set_live_sessions(live_sessions && crash_snapshot.is_none());
        }
        let live_notices = tabs.take_live_session_notices();
        if !live_notices.is_empty() {
            let warning = live_notices.join("\n");
            match &mut session_warning {
                Some(existing) => {
                    existing.push('\n');
                    existing.push_str(&warning);
                }
                None => session_warning = Some(warning),
            }
        }
        let (probe_tx, probe_rx) = std::sync::mpsc::channel();
        let (branch_tx, branch_rx) = std::sync::mpsc::channel();
        let (diff_tx, diff_rx) = std::sync::mpsc::channel();
        let (notification_focus_tx, notification_focus_rx) = std::sync::mpsc::channel();
        let themes = theme::load_all();
        let theme = theme::find(&themes, &settings.theme);
        let chats = ChatStore::from_ids(&tabs.ids());
        let mut app = Self {
            tabs,
            repo: None,
            repo_path: None,
            probe_tx,
            probe_rx,
            probing: false,
            last_probe: None,
            picker: None,
            branch_tx,
            branch_rx,
            changes: HashMap::new(),
            diff_tx,
            diff_rx,
            chats,
            chat_focus: false,
            settings: settings.clone(),
            themes,
            theme,
            fonts: FontCatalog::load(),
            applied_font: None,
            settings_open: false,
            settings_form: SettingsForm::from_settings(&settings),
            settings_snapshot: None,
            notification_focus_tx,
            notification_focus_rx,
            session_id: new_session_id(),
            inline_agent_open: false,
            agent_conversation: false,
            agent_pane: None,
            agent_typed: String::new(),
            agent_output_committed: false,
            agent_history: Vec::new(),
            model_rx: None,
            model_cancel: None,
            model_list: None,
            model_error: None,
            models_loading: false,
            allowed_tools: HashSet::new(),
            allowed_tools_raw: None,
            allowed_tools_tab: None,
            copy_toast: None,
            stats: SessionStats::new(),
            pane_prefix: false,
            pending_close_pane: None,
            pending_command_preview: None,
            search: SearchState::default(),
            search_anchor: None,
            problems: problems::ProblemsState::default(),
            session,
            workspace,
            crash_snapshot,
            restore_failed,
            lock_notice: None,
            session_warning,
            instance_lock,
            last_autosave: None,
            exit_saved: false,
            palette: PaletteState::default(),
            history: HistoryState::new(settings.history_suggestions),
            workflows: crate::workflows::load_all(),
            workflow_preview: None,
            ssh_picker: None,
            system: system_panel::SystemState::new(),
            command_explain: command_explain::CommandExplainState::new(),
            ports: ports_panel::PortsState::new(),
            containers: container_panel::ContainerState::new(),
            project_env: ProjectEnvState::new(),
            recordings: HashMap::new(),
            recording_review: None,
            recording_notice: None,
            git_jobs: crate::jobs::SingleWorker::new(
                "repterm-git",
                crate::jobs::GIT_QUEUE_CAPACITY,
            ),
            jobs: crate::jobs::JobPool::new(
                "repterm-job",
                crate::jobs::TASK_WORKERS,
                crate::jobs::TASK_QUEUE_CAPACITY,
            ),
            frame_trace: super::FrameTrace::from_env(),
        };
        app.apply_appearance(&cc.egui_ctx);
        Ok(app)
    }
}
