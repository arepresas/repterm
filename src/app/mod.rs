mod block_ui;
mod chat;
mod chat_ui;
mod context;
mod exec_run;
mod footer;
mod git_panel;
mod history_palette;
mod keymap;
mod palette;
mod problems;
mod search;
mod settings;
mod system_panel;
mod tools_turn;
mod workflow_ui;

pub use chat::ChatState;
#[allow(unused_imports)]
pub use tools_turn::{PermissionDecision, PermissionRequest, ToolTurn};

use crate::events::{classify, Action};
use crate::fonts::FontCatalog;
use crate::gitinfo::{expand_home, BranchInfo, RepoStatus};
use crate::llm::new_session_id;
use crate::notifications::{self, TaskBadge};
use crate::persistence::{self, PaneSnapshot, SessionState, TabSnapshot, Workspace};
use crate::session::SessionStats;
use crate::settings::{CursorStyle, Settings};
use crate::tabs::{SplitAxis, Tabs};
use crate::theme::{self, Theme};
use crate::tools::PermissionKey;
use crate::workflows::Workflow;
use alacritty_terminal::grid::Dimensions;
use egui_term::{CursorStyle as TerminalCursorStyle, FontSettings, TerminalFont, TerminalView};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Receiver;

use footer::FOOTER_MIN_WIDTH;
use git_panel::{show_repo_bar, ChangesState, DiffKey, Picker};
use history_palette::{paint_ghost, HistoryState};
use keymap::{
    apply_action, clipboard_shortcut_events, close_pane, close_tab, ctrl_backspace_bindings,
    is_clipboard_paste_shortcut, read_clipboard,
};
use palette::PaletteState;
use search::{SearchState, MAX_SEARCH_MATCHES, SEARCH_DEBOUNCE};
use settings::SettingsForm;
use tools_turn::permission_pending;

const TAB_TITLE_CHARS: usize = 32;
const SESSION_AUTOSAVE: std::time::Duration = std::time::Duration::from_secs(10);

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
    chat: ChatState,
    chat_focus: bool,
    settings: Settings,
    themes: Vec<Theme>,
    theme: Theme,
    fonts: FontCatalog,
    applied_font: Option<String>,
    settings_open: bool,
    settings_form: SettingsForm,
    settings_snapshot: Option<Settings>,
    settings_include_terminal: bool,
    settings_send_session_id: bool,
    settings_selection_shift: bool,
    settings_show_footer: bool,
    settings_notify_threshold: Option<u64>,
    settings_focus_on_click: bool,
    settings_save_error: Option<String>,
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
    search: SearchState,
    search_anchor: Option<egui::Rect>,
    problems: problems::ProblemsState,
    session: SessionState,
    workspace: String,
    crash_snapshot: Option<SessionState>,
    restore_failed: bool,
    lock_notice: Option<String>,
    instance_lock: Option<std::fs::File>,
    last_autosave: Option<std::time::Instant>,
    exit_saved: bool,
    palette: PaletteState,
    history: HistoryState,
    workflows: Vec<Workflow>,
    workflow_preview: Option<workflow_ui::WorkflowPreview>,
    system: system_panel::SystemState,
}
impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let settings = crate::settings::load();
        // Command blocks rely on the same OSC prompt hooks as execute mode and
        // notifications, so install them for every supported shell.
        let prompt_hooks = true;
        let cli_workspace = persistence::workspace_from_args(
            std::env::args_os()
                .skip(1)
                .filter_map(|arg| arg.into_string().ok()),
        );
        let loaded = settings.remember_session.then(persistence::load).flatten();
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
        let mut crash_snapshot = loaded
            .as_ref()
            .filter(|state| !another_instance && persistence::needs_recovery(state, &workspace))
            .cloned();
        let mut restore_failed = false;
        if crash_snapshot.is_none() {
            if let Some(snapshot) = session.workspaces.get(&workspace).cloned() {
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
            tabs.add(&cc.egui_ctx, prompt_hooks)?;
        }
        let (probe_tx, probe_rx) = std::sync::mpsc::channel();
        let (branch_tx, branch_rx) = std::sync::mpsc::channel();
        let (diff_tx, diff_rx) = std::sync::mpsc::channel();
        let (notification_focus_tx, notification_focus_rx) = std::sync::mpsc::channel();
        let themes = theme::load_all();
        let theme = theme::find(&themes, &settings.theme);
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
            chat: ChatState::new(),
            chat_focus: false,
            settings: settings.clone(),
            themes,
            theme,
            fonts: FontCatalog::load(),
            applied_font: None,
            settings_open: false,
            settings_form: SettingsForm::from_settings(&settings),
            settings_snapshot: None,
            settings_include_terminal: settings.include_terminal_context,
            settings_send_session_id: settings.send_session_id,
            settings_selection_shift: settings.selection_requires_shift,
            settings_show_footer: settings.show_footer,
            settings_notify_threshold: settings.notify_threshold_secs,
            settings_focus_on_click: settings.focus_on_notification_click,
            settings_save_error: None,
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
            search: SearchState::default(),
            search_anchor: None,
            problems: problems::ProblemsState::default(),
            session,
            workspace,
            crash_snapshot,
            restore_failed,
            lock_notice: None,
            instance_lock,
            last_autosave: None,
            exit_saved: false,
            palette: PaletteState::default(),
            history: HistoryState::new(settings.history_suggestions),
            workflows: crate::workflows::load_all(),
            workflow_preview: None,
            system: system_panel::SystemState::new(),
        };
        app.apply_appearance(&cc.egui_ctx);
        Ok(app)
    }

    fn apply_appearance(&mut self, ctx: &egui::Context) {
        self.theme = theme::find(&self.themes, &self.settings.theme);
        let visuals = self.theme.visuals();
        let font = egui::FontId::monospace(self.settings.font_size);
        ctx.all_styles_mut(|style| {
            style.visuals = visuals.clone();
            style
                .text_styles
                .insert(egui::TextStyle::Monospace, font.clone());
        });

        if self.applied_font.as_deref() != Some(self.settings.font_family.as_str()) {
            self.fonts.apply(ctx, &self.settings.font_family);
            self.applied_font = Some(self.settings.font_family.clone());
        }
    }

    fn terminal_font(&self) -> TerminalFont {
        TerminalFont::new(FontSettings {
            font_type: egui::FontId::monospace(self.settings.font_size),
            line_height: self.settings.line_height,
            ligatures: self.settings.ligatures,
        })
    }

    fn terminal_cursor(&self) -> (TerminalCursorStyle, bool) {
        let style = match self.settings.cursor_style {
            CursorStyle::Block => TerminalCursorStyle::Block,
            CursorStyle::Beam => TerminalCursorStyle::Beam,
            CursorStyle::Underline => TerminalCursorStyle::Underline,
        };
        (style, self.settings.cursor_blink)
    }
    fn add_tab(&mut self, ctx: &egui::Context) {
        let prompt_hooks = self.prompt_hooks_enabled();
        if let Err(err) = self.tabs.add(ctx, prompt_hooks) {
            log::error!("failed to add tab: {err}");
        }
    }
    fn active_cwd(&self) -> Option<String> {
        let id = self.tabs.active()?;
        let title = self.tabs.title(id)?;
        pane_cwd_from_title(title, std::env::var("HOME").ok().as_deref())
            .map(|path| path.to_string_lossy().into_owned())
    }

    /// Prompt OSC 133 hooks feed command blocks, exec capture, and
    /// notifications. Command blocks are always available, so the hooks are
    /// installed even when desktop notifications and execute mode are off.
    fn prompt_hooks_enabled(&self) -> bool {
        true
    }

    fn palette_available(&self) -> bool {
        palette_available(
            self.crash_snapshot.is_some(),
            self.chat.rx.is_some(),
            self.chat.turn.is_some(),
            self.inline_agent_open,
            self.agent_conversation,
            self.settings_open,
        )
    }

    fn snapshot_workspace(&self) -> Workspace {
        let home = std::env::var("HOME").ok();
        let ids = self.tabs.ids();
        let active_tab = self
            .tabs
            .active()
            .and_then(|id| ids.iter().position(|candidate| *candidate == id))
            .unwrap_or(0);
        let mut tabs = Vec::new();
        for id in ids {
            let Some(tab) = self.tabs.tab(id) else {
                continue;
            };
            let mut panes = Vec::new();
            let mut primary_cwd = None;
            for (index, pane) in tab.panes.iter().enumerate() {
                let safe = |path: &std::path::PathBuf| {
                    path.is_dir() && !persistence::contains_secret(&path.to_string_lossy())
                };
                let cwd = pane_cwd_from_title(&pane.title, home.as_deref())
                    .filter(safe)
                    .or_else(|| pane.cwd.clone().filter(safe))
                    .map(|path| path.to_string_lossy().into_owned());
                if index == tab.active_pane {
                    primary_cwd = cwd.clone();
                }
                panes.push(PaneSnapshot {
                    cwd,
                    title: safe_title(&pane.title),
                    bookmarks: pane.blocks.bookmarks().cloned().collect(),
                });
            }
            tabs.push(TabSnapshot {
                cwd: primary_cwd,
                title: safe_title(tab.title()),
                panes,
                split: tab.split,
                active_pane: tab.active_pane,
            });
        }
        Workspace { tabs, active_tab }
    }

    fn store_current_workspace(&mut self) {
        let workspace = self.snapshot_workspace();
        self.session
            .workspaces
            .insert(self.workspace.clone(), workspace);
        self.session.active_workspace = self.workspace.clone();
    }

    /// Acquires the lifetime lock lazily so enabling "Remember session" in the
    /// settings dialog also starts persisting. A busy lock means another
    /// instance owns this workspace, so autosave stays paused.
    fn acquire_instance_lock(&mut self) -> bool {
        if self.instance_lock.is_some() {
            return true;
        }
        if !self.settings.remember_session {
            return false;
        }
        match persistence::lock_workspace(&self.workspace) {
            Ok(Some(lock)) => {
                self.instance_lock = Some(lock);
                self.lock_notice = None;
                true
            }
            Ok(None) => {
                log::warn!(
                    "workspace {} is open in another repterm instance; session autosave is paused",
                    self.workspace
                );
                self.lock_notice = Some(self.workspace.clone());
                false
            }
            Err(err) => {
                log::warn!("failed to lock session workspace: {err}");
                false
            }
        }
    }

    fn write_session(&mut self, clean_exit: bool) {
        let remember = self
            .settings_snapshot
            .as_ref()
            .map_or(self.settings.remember_session, |saved| {
                saved.remember_session
            });
        self.store_current_workspace();
        if !remember {
            return;
        }
        self.acquire_instance_lock();
        if self.instance_lock.is_none() {
            return;
        }
        self.session
            .clean
            .insert(self.workspace.clone(), clean_exit);
        let Some(workspace) = self.session.workspaces.get(&self.workspace) else {
            return;
        };
        if let Err(err) = persistence::save_workspace(&self.workspace, workspace, clean_exit) {
            log::warn!("failed to save session: {err}");
        }
    }

    fn autosave_session(&mut self, ctx: &egui::Context) {
        let remember = self
            .settings_snapshot
            .as_ref()
            .map_or(self.settings.remember_session, |saved| {
                saved.remember_session
            });
        if !remember || self.crash_snapshot.is_some() || self.exit_saved {
            return;
        }
        let now = std::time::Instant::now();
        if let Some(last) = self.last_autosave {
            let elapsed = now.duration_since(last);
            if elapsed < SESSION_AUTOSAVE {
                ctx.request_repaint_after(SESSION_AUTOSAVE - elapsed);
                return;
            }
        }
        self.last_autosave = Some(now);
        self.write_session(false);
        ctx.request_repaint_after(SESSION_AUTOSAVE);
    }

    pub(super) fn restore_workspace(&mut self, ctx: &egui::Context, name: &str) -> bool {
        let target = self
            .session
            .workspaces
            .get(name)
            .cloned()
            .unwrap_or_default();
        let prompt_hooks = self.prompt_hooks_enabled();
        if let Err(err) = self.tabs.restore(ctx, &target, prompt_hooks) {
            log::error!("failed to restore workspace {name}: {err}");
            ctx.request_repaint();
            return false;
        }
        self.workspace = name.to_owned();
        self.session.active_workspace = name.to_owned();
        if self.settings.remember_session {
            if let Err(err) = persistence::set_active_workspace(name) {
                log::warn!("failed to save active workspace: {err}");
            }
        }
        if self.chat.rx.is_some()
            || self.chat.turn.is_some()
            || self.chat.running_exec.is_some()
            || self.chat.pending_exec.is_some()
        {
            self.cancel_chat(ctx);
        }
        self.chat.turn = None;
        self.agent_pane = None;
        self.inline_agent_open = false;
        self.agent_conversation = false;
        self.agent_output_committed = false;
        self.agent_typed.clear();
        self.last_probe = None;
        self.changes.clear();
        self.last_autosave = None;
        ctx.request_repaint();
        true
    }

    pub(super) fn switch_workspace(&mut self, ctx: &egui::Context, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() || name == self.workspace || self.crash_snapshot.is_some() {
            return true;
        }
        // Persist the workspace being left as a clean snapshot before moving
        // the lock to the target workspace file.
        self.write_session(true);
        self.instance_lock = None;
        if !self.restore_workspace(ctx, name) {
            log::error!("failed to switch to workspace {name}");
            self.acquire_instance_lock();
            return false;
        }
        self.acquire_instance_lock();
        true
    }

    fn show_lock_notice(&mut self, ui: &mut egui::Ui) {
        let Some(name) = self.lock_notice.clone() else {
            return;
        };
        ui.horizontal(|ui| {
            ui.weak(format!(
                "Workspace {name} is open in another instance; changes will not be saved."
            ));
            if ui.small_button("Dismiss").clicked() {
                self.lock_notice = None;
            }
        });
    }

    fn show_crash_banner(&mut self, ui: &mut egui::Ui) {
        let Some(snapshot) = self.crash_snapshot.as_ref() else {
            return;
        };
        let workspace_count = snapshot.workspaces.len();
        let tab_count: usize = snapshot
            .workspaces
            .values()
            .map(|workspace| workspace.tabs.len())
            .sum();
        let mut restore = false;
        let mut discard = false;
        let restore_failed = self.restore_failed;
        egui::Panel::top("crash-recovery").show(ui, |ui| {
            ui.horizontal(|ui| {
                if restore_failed {
                    ui.colored_label(
                        self.theme.warn(),
                        "Previous session could not be restored.",
                    );
                    ui.label(format!(
                        "{tab_count} tab(s) in {workspace_count} workspace(s). The saved layout was kept; retry or discard it."
                    ));
                } else {
                    ui.colored_label(self.theme.warn(), "Previous session crashed.");
                    ui.label(format!(
                        "{tab_count} tab(s) in {workspace_count} workspace(s). Saved commands are not re-run."
                    ));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Discard").clicked() {
                        discard = true;
                    }
                    if ui.button("Restore").clicked() {
                        restore = true;
                    }
                });
            });
        });
        if restore {
            if let Some(state) = self.crash_snapshot.clone() {
                let name = if state.workspaces.contains_key(&self.workspace) {
                    self.workspace.clone()
                } else {
                    state.active_workspace.clone()
                };
                self.instance_lock = None;
                let previous = std::mem::replace(&mut self.session, state);
                if self.restore_workspace(ui.ctx(), &name) {
                    self.crash_snapshot = None;
                    self.restore_failed = false;
                } else {
                    // Leave the crash snapshot in place so the user can retry.
                    self.session = previous;
                }
                self.acquire_instance_lock();
            }
        } else if discard {
            self.crash_snapshot = None;
            self.restore_failed = false;
            self.session.workspaces.remove(&self.workspace);
            self.session.clean.remove(&self.workspace);
            self.session.active_workspace = self.workspace.clone();
            self.write_session(false);
            self.last_autosave = Some(std::time::Instant::now());
            ui.ctx().request_repaint();
        }
    }

    fn split_pane(&mut self, ctx: &egui::Context, axis: SplitAxis) {
        let cwd = self
            .active_cwd()
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_dir());
        if let Err(err) = self.tabs.split(ctx, axis, cwd, self.prompt_hooks_enabled()) {
            log::error!("failed to split pane: {err}");
        }
    }

    fn close_active_pane(&mut self, ctx: &egui::Context) {
        if let Some(id) = self.tabs.active_pane_id() {
            if self.tabs.pane_running(id) {
                self.pending_close_pane = Some(id);
            } else {
                close_pane(ctx, &mut self.tabs, id);
            }
        }
    }

    fn show_close_pane_confirm(&mut self, ctx: &egui::Context) {
        let Some(id) = self.pending_close_pane else {
            return;
        };
        let title = self.tabs.pane_title(id).unwrap_or("shell").to_owned();
        let mut confirm = false;
        let mut cancel = false;
        let modal = egui::Modal::new(egui::Id::unique("repterm-close-pane")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.strong("Close pane with a running process?");
            ui.add_space(6.0);
            ui.label(format!(
                "A process is still running in “{title}”. Closing the pane will end it."
            ));
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Close pane").clicked() {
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
            self.pending_close_pane = None;
            close_pane(ctx, &mut self.tabs, id);
        } else if cancel {
            self.pending_close_pane = None;
        }
    }

    fn handle_pane_prefix(&mut self, ctx: &egui::Context) {
        let none = egui::Modifiers::NONE;
        let key = ctx.input_mut(|input| {
            let key = [
                egui::Key::V,
                egui::Key::H,
                egui::Key::X,
                egui::Key::B,
                egui::Key::ArrowLeft,
                egui::Key::ArrowUp,
                egui::Key::ArrowRight,
                egui::Key::ArrowDown,
                egui::Key::Escape,
            ]
            .into_iter()
            .find(|key| input.consume_key(none, *key))?;
            let text = match key {
                egui::Key::V => Some("v"),
                egui::Key::H => Some("h"),
                egui::Key::X => Some("x"),
                egui::Key::B => Some("b"),
                _ => None,
            };
            if let Some(text) = text {
                if let Some(index) = input.events.iter().position(|event| {
                    matches!(event, egui::Event::Text(value) if value.eq_ignore_ascii_case(text))
                }) {
                    input.events.remove(index);
                }
            }
            Some(key)
        });
        match key {
            Some(egui::Key::V) => self.split_pane(ctx, SplitAxis::Vertical),
            Some(egui::Key::H) => self.split_pane(ctx, SplitAxis::Horizontal),
            Some(egui::Key::X) => self.close_active_pane(ctx),
            Some(egui::Key::B) => {
                self.tabs.toggle_broadcast();
            }
            Some(egui::Key::ArrowLeft | egui::Key::ArrowUp) => {
                self.tabs.select_pane_relative(-1);
            }
            Some(egui::Key::ArrowRight | egui::Key::ArrowDown) => {
                self.tabs.select_pane_relative(1);
            }
            _ => {}
        }
    }

    fn handle_search_keys(&mut self, ctx: &egui::Context, can_open: bool) {
        let mut requested = None;
        if can_open || self.search.open {
            // Match the more specific shortcut first: consume_key ignores an
            // extra Shift when matching, so Cmd+Shift+F would also match Cmd+F.
            if ctx.input_mut(|input| {
                input.consume_key(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::F,
                )
            }) {
                requested = Some(true);
            } else if ctx
                .input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::F))
            {
                requested = Some(false);
            }
        }
        if let Some(regex) = requested {
            ctx.input_mut(|input| {
                input.events.retain(|event| {
                    !matches!(event, egui::Event::Text(text) if text.eq_ignore_ascii_case("f"))
                });
            });
            if self.search.open {
                if self.search.regex != regex {
                    self.search.regex = regex;
                    self.search.query_changed();
                }
                self.search.focus_requested = true;
            } else {
                self.search.open(regex);
            }
            ctx.request_repaint();
        }

        if self.search.open {
            if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                self.search.close();
                ctx.request_repaint();
                return;
            }
            if ctx.input_mut(|input| input.consume_key(egui::Modifiers::SHIFT, egui::Key::Enter)) {
                if self.search.dirty {
                    self.search.force();
                } else {
                    self.search.navigate(-1);
                }
                ctx.request_repaint();
            } else if ctx
                .input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
            {
                if self.search.dirty {
                    self.search.force();
                } else {
                    self.search.navigate(1);
                }
                ctx.request_repaint();
            }
            if ctx.input_mut(|input| input.consume_key(egui::Modifiers::SHIFT, egui::Key::F3)) {
                if self.search.dirty {
                    self.search.force();
                } else {
                    self.search.navigate(-1);
                }
                ctx.request_repaint();
            } else if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::F3))
            {
                if self.search.dirty {
                    self.search.force();
                } else {
                    self.search.navigate(1);
                }
                ctx.request_repaint();
            }
        } else if can_open
            && !self.search.query.is_empty()
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::F3))
        {
            self.search.open(self.search.regex);
            self.search.force();
            ctx.request_repaint();
        }
    }

    fn update_search(&mut self, ctx: &egui::Context) {
        if !self.search.open {
            return;
        }
        let Some(pane_id) = self.tabs.active_pane_id() else {
            return;
        };
        if self.search.pane_id != Some(pane_id) {
            self.search.pane_id = Some(pane_id);
            self.search.current = 0;
            self.search.clear_results();
            self.search.mark_dirty();
        }

        // A resize/reflow rewraps the grid and moves absolute line and column
        // coordinates, so stored match points would otherwise keep pointing at
        // different text. Output events do not fire for resizes.
        let geometry = self.tabs.pane_mut(pane_id).map(|pane| {
            let content = pane.backend.last_content();
            (content.grid.columns(), content.grid.screen_lines())
        });
        if let Some((columns, screen_lines)) = geometry {
            if self.search.grid_columns != columns || self.search.grid_screen_lines != screen_lines
            {
                self.search.grid_columns = columns;
                self.search.grid_screen_lines = screen_lines;
                self.search.mark_dirty();
            }
        }

        // Deliver a completed background search, dropping results computed for
        // an older query, option set or terminal snapshot.
        let mut received = None;
        if let Some(receiver) = self.search.receiver.take() {
            match receiver.try_recv() {
                Ok(result) => received = Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.search.receiver = Some(receiver);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.search.pending = false;
                }
            }
        }
        if let Some((generation, result)) = received {
            self.search.pending = false;
            if generation == self.search.generation {
                match result {
                    Ok(result) => self.search.set_results(pane_id, result),
                    Err(error) => self.search.set_error(pane_id, error),
                }
            }
        }

        if self.search.query.is_empty() {
            self.search.clear_results();
        } else if self.search.dirty && !self.search.pending {
            let due = self
                .search
                .last_edit
                .is_none_or(|edited| edited.elapsed() >= SEARCH_DEBOUNCE);
            if due {
                let query = self.search.query.clone();
                let regex = self.search.regex;
                let case_sensitive = self.search.case_sensitive;
                let whole_word = self.search.whole_word;
                let generation = self.search.generation;
                let ctx = ctx.clone();
                let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let worker_cancel = cancel.clone();
                let (sender, receiver) = std::sync::mpsc::channel();
                let spawned = self.tabs.pane_mut(pane_id).map(|pane| {
                    pane.backend.search_async(
                        query,
                        regex,
                        case_sensitive,
                        whole_word,
                        MAX_SEARCH_MATCHES,
                        worker_cancel,
                        move |result| {
                            let _ = sender.send((generation, result));
                            ctx.request_repaint();
                        },
                    )
                });
                match spawned {
                    Some(Ok(())) => {
                        self.search.cancel = Some(cancel);
                        self.search.receiver = Some(receiver);
                        self.search.pending = true;
                        self.search.dirty = false;
                        self.search.last_edit = None;
                    }
                    Some(Err(error)) => self.search.set_error(pane_id, error.to_string()),
                    None => {}
                }
            } else if let Some(edited) = self.search.last_edit {
                ctx.request_repaint_after(SEARCH_DEBOUNCE.saturating_sub(edited.elapsed()));
            }
        }
        if let Some(point) = self.search.scroll_request.take() {
            if let Some(pane) = self.tabs.pane_mut(pane_id) {
                pane.backend.scroll_to_line(point.line.0);
            }
        }
    }

    fn show_search_bar(&mut self, ctx: &egui::Context) {
        if !self.search.open || self.tabs.chat_open() || self.settings_open {
            return;
        }
        let mut query_changed = false;
        let mut toggle_case = false;
        let mut toggle_regex = false;
        let mut toggle_word = false;
        let mut close = false;
        let mut refocus = false;
        let area =
            egui::Area::new(egui::Id::unique("repterm-search")).order(egui::Order::Foreground);
        let area = if let Some(rect) = self.search_anchor {
            let width = (rect.width() - 16.0).clamp(120.0, 430.0);
            let pos = egui::Pos2::new(
                (rect.right() - width - 8.0).max(rect.left() + 8.0),
                rect.top() + 8.0,
            );
            area.fixed_pos(pos).constrain_to(rect)
        } else {
            area.anchor(egui::Align2::RIGHT_TOP, egui::vec2(-14.0, 84.0))
        };
        area.show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.search.query)
                            .desired_width(220.0)
                            .hint_text("Find in scrollback"),
                    );
                    if self.search.focus_requested {
                        response.request_focus();
                        self.search.focus_requested = false;
                    }
                    if response.changed() {
                        query_changed = true;
                    }
                    if ui
                        .selectable_label(self.search.case_sensitive, "Aa")
                        .on_hover_text("Match case")
                        .clicked()
                    {
                        toggle_case = true;
                    }
                    if ui
                        .selectable_label(self.search.regex, ".*")
                        .on_hover_text("Use regular expression")
                        .clicked()
                    {
                        toggle_regex = true;
                    }
                    if ui
                        .selectable_label(self.search.whole_word, "W")
                        .on_hover_text("Whole word")
                        .clicked()
                    {
                        toggle_word = true;
                    }
                    ui.label(self.search.counter());
                    if ui.button("×").on_hover_text("Close (Esc)").clicked() {
                        close = true;
                    }
                    if self.search.error.is_some() {
                        ui.colored_label(ui.visuals().error_fg_color, "invalid regex");
                    }
                });
            });
        });
        if query_changed {
            self.search.query_changed();
            refocus = true;
        }
        if toggle_case {
            self.search.case_sensitive = !self.search.case_sensitive;
            self.search.query_changed();
            refocus = true;
        }
        if toggle_regex {
            self.search.regex = !self.search.regex;
            self.search.query_changed();
            refocus = true;
        }
        if toggle_word {
            self.search.whole_word = !self.search.whole_word;
            self.search.query_changed();
            refocus = true;
        }
        if refocus {
            self.search.focus_requested = true;
            ctx.request_repaint();
            ctx.request_repaint_after(SEARCH_DEBOUNCE);
        }
        if close {
            self.search.close();
            ctx.request_repaint();
        }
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
        for task in self.tabs.poll_tasks(threshold, std::time::Instant::now()) {
            self.notify_task(task);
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

fn tab_row(
    ui: &egui::Ui,
    title: &str,
    badge: Option<TaskBadge>,
    theme: &Theme,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    if let Some(badge) = badge {
        let color = if badge.is_failure() {
            theme.del()
        } else {
            theme.add()
        };
        job.append("● ", 0.0, text_format(ui, color));
    }
    job.append(title, 0.0, text_format(ui, ui.visuals().text_color()));
    job
}

fn text_format(ui: &egui::Ui, color: egui::Color32) -> egui::TextFormat {
    egui::TextFormat {
        font_id: egui::TextStyle::Body.resolve(ui.style()),
        color,
        ..Default::default()
    }
}

/// Single-quote a path for `sh -c`/`bash -c` injection.
pub(super) fn shell_quote(path: &std::path::Path) -> String {
    format!(
        "'{}'",
        path.as_os_str().to_string_lossy().replace('\'', "'\\''")
    )
}

fn pane_cwd_from_title(title: &str, home: Option<&str>) -> Option<std::path::PathBuf> {
    expand_home(&tab_label(title), home).map(std::path::PathBuf::from)
}

/// Some shells put the current command in the title, so titles get the same
/// credential filter before they reach disk.
fn safe_title(title: &str) -> Option<String> {
    let title = title.trim();
    (!title.is_empty() && !persistence::contains_secret(title)).then(|| title.to_owned())
}

fn tab_label(title: &str) -> String {
    let title = title.trim();
    let Some(host_path) = title.split_once('@').map(|(_, rest)| rest) else {
        return title.to_owned();
    };
    let Some((_, path)) = host_path.split_once(':') else {
        return title.to_owned();
    };
    let path = path.trim();
    if path.is_empty() {
        title.to_owned()
    } else {
        path.to_owned()
    }
}

fn clip_title(title: &str, max_chars: usize) -> String {
    let count = title.chars().count();
    if count <= max_chars {
        return title.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let tail: String = title.chars().skip(count - keep).collect();
    format!("…{tail}")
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
        let ctx = ui.ctx().clone();
        let ctx = &ctx;
        self.apply_appearance(ctx);
        if ctx.input(|i| i.viewport().close_requested()) {
            if !self.exit_saved {
                if self.crash_snapshot.is_none() {
                    self.write_session(true);
                }
                self.exit_saved = true;
            }
            self.tabs.clear();
        }
        self.show_crash_banner(ui);
        self.show_lock_notice(ui);

        // Capture the shell prompt state only when a palette shortcut is
        // actually pressed. `pane_at_prompt` clones the terminal grid, so it
        // must not run every frame. This happens before the invalidation below
        // marks the pane busy for the same key press, so opening the palette
        // does not itself make the shell look dirty.
        let ctrl_k_pressed = ctx.input(|i| {
            i.modifiers.command
                && !i.modifiers.shift
                && !i.modifiers.alt
                && i.key_pressed(egui::Key::K)
        });
        let ctrl_shift_p_pressed =
            ctx.input(|i| i.modifiers.command && i.modifiers.shift && i.key_pressed(egui::Key::P));
        let pre_key_prompt = if ctrl_k_pressed || ctrl_shift_p_pressed {
            self.tabs.active_pane_id().map(|id| {
                let at_prompt = self.tabs.pane_at_prompt(id);
                (id, at_prompt)
            })
        } else {
            None
        };
        let ctrl_k_at_prompt =
            ctrl_k_pressed && pre_key_prompt.is_some_and(|(_, at_prompt)| at_prompt);

        // Invalidate the idle-prompt snapshot before the tool loop runs: a key
        // pressed in the same frame must mark the active pane busy before
        // start_exec can inject the wrapper. Over-marking (e.g. keys typed
        // into the chat box) only pauses exec until the prompt screen matches
        // again, while under-marking would corrupt a foreground process.
        if user_input_event(ctx) {
            if let Some(pane_id) = self.tabs.active_pane_id() {
                self.tabs.note_user_input(pane_id);
            }
        }
        self.expire_tool_grants();
        self.poll_chat(ctx);
        self.commit_agent_output();

        // A code-block approval is bound to the pane it displayed. If the user
        // changes tabs while the card is open, deny it instead of running the
        // command in a different directory.
        let pending_exec_orphaned = self.chat.pending_exec.as_ref().is_some_and(|pending| {
            !self.tabs.has_pane(pending.pane_id)
                || self.tabs.tab_for_pane(pending.pane_id) != self.tabs.active()
                || self.tabs.active_pane_id() != Some(pending.pane_id)
        });
        if pending_exec_orphaned {
            self.deny_pending_exec(ctx);
        }

        let pending_exec = self.chat.pending_exec.is_some();
        let permission_pending = permission_pending(self.chat.turn.as_ref()) || pending_exec;
        let pending_close = self.pending_close_pane.is_some();
        let workflow_preview_open = self.workflow_preview.is_some();
        let system_open = self.system.open;

        let search_can_open = !self.tabs.chat_open()
            && !self.settings_open
            && self.picker.is_none()
            && !self.palette.open
            && !self.history.palette.open
            && !workflow_preview_open
            && !system_open
            && !permission_pending
            && !pending_close
            && self.tabs.active().is_some();
        if self.search.open
            && (self.tabs.chat_open()
                || self.settings_open
                || self.picker.is_some()
                || self.palette.open
                || self.history.palette.open
                || workflow_preview_open
                || system_open
                || permission_pending
                || pending_close)
        {
            self.search.close();
        }
        self.handle_search_keys(ctx, search_can_open);
        self.update_search(ctx);
        let search_open = self.search.open;

        if !self.settings_open
            && !permission_pending
            && !pending_close
            && !workflow_preview_open
            && !system_open
        {
            // Keep Ctrl+Shift+P as the always-on palette shortcut. Only claim
            // Ctrl+K at an empty shell prompt (or while the palette is open)
            // so readline/TUI Ctrl+K keep editing instead of opening the UI.
            // The shifted binding is checked first because consume_key ignores
            // extra Shift/Alt modifiers.
            let palette_open = self.palette.open;
            let ctrl_k_allowed = ctrl_k_shortcut_allowed(
                palette_open,
                self.palette_available(),
                ctrl_k_at_prompt,
                self.tabs.chat_open(),
                search_open,
                self.picker.is_some(),
                self.history.palette.open,
            );
            let typed = if ctx.input_mut(|i| {
                i.consume_key(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::P,
                )
            }) {
                Some("p")
            } else if ctrl_k_allowed
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::K))
            {
                Some("k")
            } else {
                None
            };
            if let Some(typed) = typed {
                ctx.input_mut(|input| {
                    input.events.retain(|event| {
                        !matches!(
                            event,
                            egui::Event::Text(text)
                                if text.eq_ignore_ascii_case(typed)
                        )
                    });
                });
                if self.palette.open {
                    self.palette.open = false;
                } else {
                    self.open_palette(ctx, pre_key_prompt);
                }
            }
        }

        let terminal_focused = !self.tabs.chat_open()
            && !self.settings_open
            && self.picker.is_none()
            && !permission_pending
            && !pending_close
            && !search_open
            && !self.palette.open
            && !self.history.palette.open
            && !workflow_preview_open
            && !system_open
            && self.tabs.active().is_some();
        let ghost = self.handle_history_keys(ctx, terminal_focused);
        let needs_clipboard = ctx.input(|input| {
            input.events.iter().any(is_clipboard_paste_shortcut)
                && !input
                    .events
                    .iter()
                    .any(|event| matches!(event, egui::Event::Paste(_)))
        });
        let clipboard_text = if needs_clipboard {
            match read_clipboard() {
                Ok(text) => Some(text),
                Err(err) => {
                    log::warn!("clipboard read failed: {err}");
                    None
                }
            }
        } else {
            None
        };
        ctx.input_mut(|input| {
            input.events = clipboard_shortcut_events(
                std::mem::take(&mut input.events),
                terminal_focused,
                clipboard_text,
            );
        });
        if terminal_focused && user_input_event(ctx) {
            if let Some(pane_id) = self.tabs.active_pane_id() {
                self.tabs.note_user_input(pane_id);
            }
        }

        // Check the shifted binding before the pane prefix: egui's consume_key
        // also matches Ctrl+D when Shift is held.
        if terminal_focused
            && ctx.input_mut(|input| {
                input.consume_key(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::D,
                )
            })
        {
            ctx.input_mut(|input| {
                input.events.retain(|event| {
                    !matches!(event, egui::Event::Text(text) if text.eq_ignore_ascii_case("d"))
                });
            });
            self.problems.toggle();
            ctx.request_repaint();
        }
        if !terminal_focused {
            self.pane_prefix = false;
        }
        if terminal_focused
            && !self.pane_prefix
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::D))
        {
            self.pane_prefix = true;
        } else if self.pane_prefix {
            self.pane_prefix = false;
            self.handle_pane_prefix(ctx);
        }

        let mut exit_agent = false;
        if (self.inline_agent_open || self.agent_conversation)
            && agent_pane_is_active(self.tabs.active_pane_id(), self.agent_pane)
            && !self.tabs.chat_open()
            && !self.settings_open
            && !self.palette.open
            && !workflow_preview_open
            && !system_open
            && !permission_pending
            && !pending_close
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            exit_agent = true;
            if self.chat.rx.is_some()
                || self.chat.turn.is_some()
                || self.chat.running_exec.is_some()
                || self.chat.pending_exec.is_some()
            {
                self.cancel_chat(ctx);
            }
            self.commit_agent_output();
            self.agent_conversation = false;
            self.inline_agent_open = false;
            self.agent_pane = None;
            ctx.request_repaint();
        }

        if terminal_focused
            && self.tabs.broadcast_active()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.tabs.set_broadcast(false);
        }

        if pending_exec {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                self.deny_pending_exec(ctx);
            }
        } else if permission_pending {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                self.resolve_permission(PermissionDecision::Deny, ctx);
            }
        } else if self.tabs.chat_open()
            && !self.settings_open
            && !self.palette.open
            && !self.history.palette.open
            && !workflow_preview_open
            && !system_open
            && !pending_close
            && (self.chat.rx.is_some()
                || self.chat.turn.is_some()
                || self.chat.running_exec.is_some())
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.cancel_chat(ctx);
        } else if !self.settings_open
            && !self.palette.open
            && !self.history.palette.open
            && !workflow_preview_open
            && !system_open
            && !pending_close
        {
            if ctx.input_mut(|i| {
                i.consume_key(
                    egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
                    egui::Key::Enter,
                )
            }) {
                self.toggle_chat(ctx);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::T)) {
                self.add_tab(ctx);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::W)) {
                if let Some(id) = self.tabs.active() {
                    if close_tab(ctx, &mut self.tabs, id) {
                        return;
                    }
                }
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Delete)) {
                if let Some(id) = self.tabs.active() {
                    if close_tab(ctx, &mut self.tabs, id) {
                        return;
                    }
                }
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::PageUp)) {
                self.tabs.select_relative(-1);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::PageDown)) {
                self.tabs.select_relative(1);
            }
        }

        self.poll_repo(ctx);
        self.poll_notifications(ctx);
        self.poll_exec(ctx);
        self.poll_system(ctx);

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
                    if let Some(pane) = self.tabs.pane_mut(id) {
                        pane.running = false;
                    }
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

        egui::Panel::top("tabs").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for id in self.tabs.ids() {
                    let title = clip_title(self.tabs.title(id).unwrap_or("shell"), TAB_TITLE_CHARS);
                    let tab = ui.selectable_label(
                        self.tabs.active() == Some(id),
                        tab_row(ui, &title, self.tabs.badge(id), &self.theme),
                    );
                    if tab.clicked() {
                        self.tabs.set_active(id);
                    }
                    if tab.middle_clicked() {
                        close_tab(ctx, &mut self.tabs, id);
                    }
                    tab.surrender_focus();
                    if ui.small_button("×").clicked() {
                        close_tab(ctx, &mut self.tabs, id);
                    }
                }
                if ui.button("[+]").clicked() {
                    self.add_tab(ctx);
                }
                if self.tabs.broadcast_active() {
                    ui.label(egui::RichText::new("BROADCAST").small().color(theme.warn()));
                }
            });
        });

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
        self.show_palette(ctx);
        self.show_history_palette(ctx);
        self.show_workflow_preview(ctx);
        self.show_close_pane_confirm(ctx);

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
        self.show_system_panel(ctx);
        if self.tabs.chat_open() {
            self.show_chat(ui);
        } else {
            let mut inline_question = None;
            let mut bang_draft = None;
            let mut block_action = None;
            let agent_pane_active =
                agent_pane_is_active(self.tabs.active_pane_id(), self.agent_pane);
            let inline_lines = if agent_pane_active {
                self.inline_agent_lines()
            } else {
                Vec::new()
            };
            let agent_history = &self.agent_history;
            let agent_conversation = self.agent_conversation;
            let agent_output_committed = self.agent_output_committed;
            let selection_requires_shift = self.settings.selection_requires_shift;
            let terminal_font = self.terminal_font();
            let terminal_theme = self.theme.terminal_theme();
            let (cursor_style, cursor_blink) = self.terminal_cursor();
            let chat_open = self.tabs.chat_open();
            let settings_open = self.settings_open;
            let picker_open = self.picker.is_some();
            let palette_open = self.palette.open;
            let history_palette_open = self.history.palette.open;
            let workflow_preview_open = self.workflow_preview.is_some();
            let system_open = self.system.open;
            let links_enabled = self.settings.links_enabled;
            let editor_command = self.settings.editor_command.clone();
            let home = std::env::var("HOME").ok();
            let in_git_repo = self.repo.as_ref().is_some_and(|repo| repo.git.is_some());
            let link_color = self.theme.accent();
            let ghost_color = {
                let fg = self.theme.foreground();
                egui::Color32::from_rgba_unmultiplied(fg.r(), fg.g(), fg.b(), 96)
            };
            egui::CentralPanel::no_frame().show(ui, |ui| {
                let Some(tab) = self.tabs.active_tab_mut() else {
                    ui.centered_and_justified(|ui| {
                        ui.label("No tabs. Press Ctrl+T to open one.");
                    });
                    return;
                };
                let area = ui.available_rect_before_wrap();
                let count = tab.panes.len();
                if count == 0 {
                    return;
                }
                let active = tab.active_pane.min(count - 1);
                let split = tab.split;
                let broadcast = tab.broadcast;
                let mut clicked_pane = None;
                let mut active_pane_rect = None;
                for index in 0..count {
                    let rect = pane_rect(area, split, index, count);
                    let focused = index == active;
                    if focused {
                        active_pane_rect = Some(rect);
                    }
                    let (before, rest) = tab.panes.split_at_mut(index);
                    let (pane, after) = rest.split_at_mut(1);
                    let pane = &mut pane[0];
                    let pane_cwd = pane_cwd_from_title(&pane.title, home.as_deref());
                    let targets = if focused && broadcast {
                        before
                            .iter_mut()
                            .chain(after.iter_mut())
                            .map(|pane| &mut pane.backend)
                            .collect()
                    } else {
                        Vec::new()
                    };
                    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                        let mut terminal = TerminalView::new(ui, &mut pane.backend)
                            .set_focus(
                                focused
                                    && !chat_open
                                    && !settings_open
                                    && !picker_open
                                    && !palette_open
                                    && !history_palette_open
                                    && !workflow_preview_open
                                    && !system_open
                                    && !permission_pending
                                    && !pending_close
                                    && !search_open,
                            )
                            .set_size(rect.size())
                            .set_theme(terminal_theme.clone())
                            .set_font(terminal_font.clone())
                            .set_opacity(self.settings.opacity)
                            .set_cursor_style(cursor_style, cursor_blink)
                            .set_selection_requires_shift(selection_requires_shift)
                            .set_links_enabled(links_enabled)
                            .add_bindings(ctrl_backspace_bindings());
                        if focused {
                            terminal = terminal
                                .set_bang_submit(&mut inline_question)
                                .set_bang_draft(&mut bang_draft)
                                .set_agent_history(agent_history)
                                .set_inline_lines(&inline_lines)
                                .set_agent_conversation(agent_pane_active && agent_conversation)
                                .set_release_overlay(agent_pane_active && agent_output_committed)
                                .set_clear_draft(exit_agent)
                                .set_broadcast_targets(targets);
                        }
                        let response = ui.add(terminal);
                        let modals_open = chat_open
                            || settings_open
                            || picker_open
                            || palette_open
                            || workflow_preview_open
                            || system_open
                            || permission_pending
                            || pending_close
                            || search_open;
                        if !modals_open {
                            if let Some(action) = block_ui::show(ui, pane, rect, &theme) {
                                block_action = Some((pane.backend.id, action));
                            }
                        }
                        if response.clicked() {
                            clicked_pane = Some(index);
                        }
                        if focused
                            && !search_open
                            && !palette_open
                            && !history_palette_open
                            && !workflow_preview_open
                            && !system_open
                            && !settings_open
                            && !picker_open
                            && !permission_pending
                            && !pending_close
                        {
                            if let Some(ghost) = ghost.as_ref() {
                                paint_ghost(
                                    ui.painter(),
                                    rect,
                                    pane.backend.id,
                                    ghost,
                                    pane.backend.last_content(),
                                    &terminal_font,
                                    ghost_color,
                                );
                            }
                        }
                        if focused && search_open {
                            let painter = ui.painter().with_clip_rect(rect);
                            search::paint(
                                &painter,
                                rect,
                                pane.backend.last_content(),
                                &self.search,
                            );
                        }
                        let links_active = links_enabled
                            && (focused || response.clicked())
                            && !search_open
                            && !chat_open
                            && !settings_open
                            && !picker_open
                            && !workflow_preview_open
                            && !system_open
                            && !permission_pending
                            && !pending_close;
                        if links_active {
                            let pointer = response
                                .hover_pos()
                                .or_else(|| response.interact_pointer_pos());
                            if let Some(pointer) = pointer {
                                if let Some((link, row, start, end)) =
                                    link_under_pointer(&pane.backend, rect, pointer, in_git_repo)
                                {
                                    let content = pane.backend.last_content();
                                    let mouse_captured = content
                                        .terminal_mode
                                        .intersects(alacritty_terminal::term::TermMode::MOUSE_MODE);
                                    if !mouse_captured {
                                        let cell_width = content.terminal_size.cell_width as f32;
                                        let cell_height = content.terminal_size.cell_height as f32;
                                        let underline_y =
                                            rect.min.y + (row as f32 + 1.0) * cell_height - 1.0;
                                        ui.painter().line_segment(
                                            [
                                                egui::pos2(
                                                    rect.min.x + start as f32 * cell_width,
                                                    underline_y,
                                                ),
                                                egui::pos2(
                                                    rect.min.x + end as f32 * cell_width,
                                                    underline_y,
                                                ),
                                            ],
                                            egui::Stroke::new(1.0, link_color),
                                        );
                                        if response.clicked()
                                            && is_link_modifier(ui.input(|input| input.modifiers))
                                            && !crate::links::open(
                                                &link,
                                                pane_cwd.as_deref(),
                                                &editor_command,
                                            )
                                        {
                                            log::warn!("failed to open link: {}", link.tooltip());
                                        }
                                        response.on_hover_text(link.tooltip());
                                    }
                                }
                            }
                        }
                    });
                }
                if let Some(index) = clicked_pane {
                    tab.active_pane = index;
                }
                self.search_anchor = active_pane_rect;
            });

            if let Some((pane_id, action)) = block_action {
                self.apply_block_action(pane_id, action, ctx);
            }
            if let Some(question) = inline_question {
                self.submit_inline_question(&question, ctx);
            }
        }
        self.show_search_bar(ctx);
        self.show_copy_toast(ctx);
        self.autosave_session(ctx);
        self.take_copy_commands(ctx);
    }
}
fn agent_pane_is_active(active: Option<u64>, agent_pane: Option<u64>) -> bool {
    active.is_some() && active == agent_pane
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

/// States that take over the keyboard and also make `open_palette` a no-op.
fn palette_available(
    crash_snapshot: bool,
    chat_reply_pending: bool,
    chat_turn_pending: bool,
    inline_agent_open: bool,
    agent_conversation: bool,
    settings_open: bool,
) -> bool {
    !crash_snapshot
        && !chat_reply_pending
        && !chat_turn_pending
        && !inline_agent_open
        && !agent_conversation
        && !settings_open
}

/// `Ctrl+K` opens the palette only when the terminal owns the keyboard and the
/// shell shows an empty prompt. The open palette always accepts the shortcut
/// so the same key can close it.
fn ctrl_k_shortcut_allowed(
    palette_open: bool,
    palette_available: bool,
    at_prompt: bool,
    chat_open: bool,
    search_open: bool,
    picker_open: bool,
    history_open: bool,
) -> bool {
    palette_open
        || (palette_available
            && at_prompt
            && !chat_open
            && !search_open
            && !picker_open
            && !history_open)
}

fn is_link_modifier(modifiers: egui::Modifiers) -> bool {
    modifiers.command_only()
}

#[derive(Debug, PartialEq, Eq)]
struct GridPoint {
    row: usize,
    column: usize,
    grid_line: i32,
}

fn pointer_grid_point(
    rect: egui::Rect,
    pointer: egui::Pos2,
    cell_width: f32,
    cell_height: f32,
    display_offset: usize,
) -> Option<GridPoint> {
    if cell_width <= 0.0 || cell_height <= 0.0 {
        return None;
    }
    let x = pointer.x - rect.min.x;
    let y = pointer.y - rect.min.y;
    if x < 0.0 || y < 0.0 || x >= rect.width() || y >= rect.height() {
        return None;
    }
    let row = (y / cell_height).floor() as i32;
    Some(GridPoint {
        row: row as usize,
        column: (x / cell_width).floor() as usize,
        grid_line: row - display_offset as i32,
    })
}

/// Returns the link under a pointer, plus its visible row and character range.
/// The range is used to draw the hover underline.
fn link_under_pointer(
    backend: &egui_term::TerminalBackend,
    rect: egui::Rect,
    pointer: egui::Pos2,
    in_git_repo: bool,
) -> Option<(crate::links::Link, usize, usize, usize)> {
    let content = backend.last_content();
    let point = pointer_grid_point(
        rect,
        pointer,
        content.terminal_size.cell_width as f32,
        content.terminal_size.cell_height as f32,
        content.grid.display_offset(),
    )?;
    let column = point.column;
    let grid_line = point.grid_line;

    let mut cells: Vec<char> = Vec::new();
    for indexed in content.grid.display_iter() {
        if indexed.point.line.0 != grid_line
            || indexed
                .cell
                .flags
                .contains(alacritty_terminal::term::cell::Flags::WIDE_CHAR_SPACER)
        {
            continue;
        }
        let column = indexed.point.column.0;
        if cells.len() <= column {
            cells.resize(column + 1, ' ');
        }
        cells[column] = indexed.c;
    }
    if cells.is_empty() {
        return None;
    }
    let line: String = cells.into_iter().collect();
    let link = crate::links::find_links(&line, in_git_repo)
        .into_iter()
        .find(|link| link.start <= column && column < link.end)?;
    let (start, end) = (link.start, link.end);
    Some((link, point.row, start, end))
}

fn pane_rect(area: egui::Rect, split: SplitAxis, index: usize, count: usize) -> egui::Rect {
    if count <= 1 {
        return area;
    }
    let gap = 2.0;
    let total_gap = gap * (count - 1) as f32;
    match split {
        SplitAxis::Vertical => {
            let width = ((area.width() - total_gap) / count as f32).max(1.0);
            let left = area.left() + index as f32 * (width + gap);
            egui::Rect::from_min_size(
                egui::pos2(left, area.top()),
                egui::vec2(width, area.height()),
            )
        }
        SplitAxis::Horizontal => {
            let height = ((area.height() - total_gap) / count as f32).max(1.0);
            let top = area.top() + index as f32 * (height + gap);
            egui::Rect::from_min_size(
                egui::pos2(area.left(), top),
                egui::vec2(area.width(), height),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        agent_pane_is_active, clip_title, ctrl_k_shortcut_allowed, is_link_modifier,
        palette_available, pane_cwd_from_title, pointer_grid_point, safe_title, tab_label,
        GridPoint,
    };

    #[test]
    fn pointer_grid_point_rejects_zero_cells_and_out_of_bounds() {
        let rect = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(100.0, 50.0));
        let inside = egui::pos2(20.0, 30.0);
        assert_eq!(pointer_grid_point(rect, inside, 0.0, 10.0, 0), None);
        assert_eq!(pointer_grid_point(rect, inside, 10.0, 0.0, 0), None);
        for pointer in [
            egui::pos2(9.0, 30.0),
            egui::pos2(20.0, 19.0),
            egui::pos2(110.0, 30.0),
            egui::pos2(20.0, 70.0),
        ] {
            assert_eq!(pointer_grid_point(rect, pointer, 10.0, 10.0, 0), None);
        }
    }

    #[test]
    fn pointer_grid_point_maps_cells_and_display_offset() {
        let rect = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(100.0, 50.0));
        let pointer = egui::pos2(25.0, 35.0);
        assert_eq!(
            pointer_grid_point(rect, pointer, 10.0, 10.0, 0),
            Some(GridPoint {
                row: 1,
                column: 1,
                grid_line: 1,
            })
        );
        assert_eq!(
            pointer_grid_point(rect, pointer, 10.0, 10.0, 3),
            Some(GridPoint {
                row: 1,
                column: 1,
                grid_line: -2,
            })
        );
    }

    #[test]
    fn link_modifier_requires_command_without_shift_or_alt() {
        assert!(is_link_modifier(egui::Modifiers::COMMAND));
        assert!(!is_link_modifier(
            egui::Modifiers::COMMAND | egui::Modifiers::SHIFT
        ));
        assert!(!is_link_modifier(
            egui::Modifiers::COMMAND | egui::Modifiers::ALT
        ));
        assert!(!is_link_modifier(egui::Modifiers::CTRL));
    }

    #[test]
    fn ctrl_k_requires_an_empty_prompt_and_terminal_focus() {
        assert!(ctrl_k_shortcut_allowed(
            false, true, true, false, false, false, false
        ));
        assert!(ctrl_k_shortcut_allowed(
            true, false, false, false, false, false, false
        ));
        assert!(!ctrl_k_shortcut_allowed(
            false, true, false, false, false, false, false
        ));
        assert!(!ctrl_k_shortcut_allowed(
            false, false, true, false, false, false, false
        ));
        assert!(!ctrl_k_shortcut_allowed(
            false, true, true, true, false, false, false
        ));
        assert!(!ctrl_k_shortcut_allowed(
            false, true, true, false, true, false, false
        ));
        assert!(!ctrl_k_shortcut_allowed(
            false, true, true, false, false, true, false
        ));
        assert!(!ctrl_k_shortcut_allowed(
            false, true, true, false, false, false, true
        ));
    }

    #[test]
    fn palette_is_unavailable_in_keyboard_owning_states() {
        assert!(palette_available(false, false, false, false, false, false));
        assert!(!palette_available(true, false, false, false, false, false));
        assert!(!palette_available(false, true, false, false, false, false));
        assert!(!palette_available(false, false, true, false, false, false));
        assert!(!palette_available(false, false, false, true, false, false));
        assert!(!palette_available(false, false, false, false, true, false));
        assert!(!palette_available(false, false, false, false, false, true));
    }

    #[test]
    fn agent_mode_is_only_active_on_its_originating_pane() {
        assert!(agent_pane_is_active(Some(1), Some(1)));
        assert!(!agent_pane_is_active(Some(2), Some(1)));
        assert!(!agent_pane_is_active(None, None));
    }
    #[test]
    fn clip_title_keeps_short_text() {
        assert_eq!(clip_title("shell", 18), "shell");
    }

    #[test]
    fn clip_title_keeps_path_tail() {
        assert_eq!(clip_title("abcdefghijklmnopqrstuvwxyz", 4), "…xyz");
    }
    #[test]
    fn tab_label_keeps_path_after_user_host() {
        assert_eq!(
            tab_label("overlag@overlag-B550i-GAMING:~/Dev/Perso/repterm"),
            "~/Dev/Perso/repterm"
        );
    }

    #[test]
    fn tab_label_trims_space_after_colon() {
        assert_eq!(tab_label("overlag@host: /tmp"), "/tmp");
    }

    #[test]
    fn tab_label_keeps_plain_path() {
        assert_eq!(tab_label("~/Dev/Perso/repterm"), "~/Dev/Perso/repterm");
    }

    #[test]
    fn pane_cwd_uses_path_from_user_host_title() {
        assert_eq!(
            pane_cwd_from_title("user@host:~/Dev/Perso/repterm", Some("/home/user")),
            Some(std::path::PathBuf::from("/home/user/Dev/Perso/repterm"))
        );
    }

    #[test]
    fn pane_cwd_ignores_shell_and_command_titles() {
        assert_eq!(pane_cwd_from_title("shell 1", Some("/home/user")), None);
        assert_eq!(pane_cwd_from_title("vim", Some("/home/user")), None);
    }

    #[test]
    fn saved_titles_drop_credential_like_text() {
        assert_eq!(
            safe_title(" ~/Dev/repterm "),
            Some("~/Dev/repterm".to_owned())
        );
        assert_eq!(safe_title("AWS_SECRET=xxx"), None);
        assert_eq!(safe_title("ghp_abc"), None);
        assert_eq!(safe_title("   "), None);
    }
}
