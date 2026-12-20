use super::exec_run::{ExecRun, PendingExec};
use super::tools_turn::{
    apply_permission, audit_file_call, call_command, clear_tool_turn, is_exec_call, new_tool_turn,
    next_tool_action_with_policy, permission_is_exec, push_tool_results, settle_tool_turn, Grant,
    PendingFs, PendingFsRequest, PermissionDecision, ToolAction, ToolTurn,
};
use super::App;
use crate::exec::{self, ExecDecision, ExecPolicy};
use crate::llm::{build_messages_with_exec, ChatMessage, LlmClient, Role, StreamUpdate};
use crate::shell::history_entry_text;
use crate::tools::{
    exec_tool_definition, tool_definitions, PermissionKey, ToolCall, ToolName, ToolOutcome,
    ToolReply, ToolWorker,
};
use egui_term::BackendCommand;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Shell-style recall state for the chat composer. `sent` messages stay in
/// `ChatState::messages`; this only tracks where navigation is and the draft
/// to restore once Down moves past the newest sent message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComposerHistory {
    stash: Option<String>,
    index: Option<usize>,
}

impl ComposerHistory {
    pub(super) fn reset(&mut self) {
        self.stash = None;
        self.index = None;
    }

    pub(super) fn is_navigating(&self) -> bool {
        self.index.is_some()
    }

    /// Walk to an older sent message. The first step stashes the current
    /// draft, including an empty one. Returns true when the input changed.
    pub(super) fn previous(&mut self, input: &mut String, sent: &[String]) -> bool {
        if sent.is_empty() {
            return false;
        }
        let target = match self.index {
            None => {
                self.stash = Some(input.clone());
                sent.len() - 1
            }
            Some(0) => return false,
            Some(index) => index.saturating_sub(1).min(sent.len() - 1),
        };
        self.index = Some(target);
        *input = sent[target].clone();
        true
    }

    /// Walk to a newer sent message. Moving past the newest restores the
    /// stashed draft and leaves navigation. Returns true when the input changed.
    pub(super) fn next(&mut self, input: &mut String, sent: &[String]) -> bool {
        let Some(index) = self.index else {
            return false;
        };
        if index + 1 < sent.len() {
            self.index = Some(index + 1);
            *input = sent[index + 1].clone();
        } else {
            self.index = None;
            *input = self.stash.take().unwrap_or_default();
        }
        true
    }
}

pub struct ChatState {
    pub messages: Vec<ChatMessage>,
    pub input: String,
    pub composer_history: ComposerHistory,
    pub partial: String,
    pub error: Option<String>,
    pub cancelled: bool,
    pub cancel: Arc<AtomicBool>,
    pub rx: Option<Receiver<StreamUpdate>>,
    pub turn: Option<ToolTurn>,
    pub pending_fs: Option<PendingFs>,
    pub fs_worker: ToolWorker,
    pub running_exec: Option<ExecRun>,
    pub pending_exec: Option<PendingExec>,
    /// Set while the assistant is filling workflow parameters from repo state.
    pub pending_workflow: Option<crate::workflows::Workflow>,
    /// Parsed workflow preview produced in the background, shown when its tab
    /// becomes active instead of mutating another tab's UI state.
    pub(super) pending_workflow_preview: Option<super::workflow_ui::WorkflowPreview>,
    /// Start of the current busy turn and the last observable activity, used
    /// for the live progress indicator and stall detection.
    pub busy_started: Option<Instant>,
    pub last_activity: Option<Instant>,
}

impl ChatState {
    pub(super) fn new() -> Self {
        Self {
            messages: Vec::new(),
            input: String::new(),
            composer_history: ComposerHistory::default(),
            partial: String::new(),
            error: None,
            cancelled: false,
            cancel: Arc::new(AtomicBool::new(false)),
            rx: None,
            turn: None,
            pending_fs: None,
            fs_worker: ToolWorker::new(),
            running_exec: None,
            pending_exec: None,
            pending_workflow: None,
            pending_workflow_preview: None,
            busy_started: None,
            last_activity: None,
        }
    }

    pub(super) fn is_busy(&self) -> bool {
        self.rx.is_some()
            || self.turn.is_some()
            || self.running_exec.is_some()
            || self.pending_exec.is_some()
            || self.pending_fs.is_some()
    }

    pub(super) fn note_activity(&mut self, now: Instant) {
        self.busy_started.get_or_insert(now);
        self.last_activity = Some(now);
    }

    /// Keep the busy clock aligned with the observable turn state. Called once
    /// per frame after polling so completed, failed, or cancelled turns drop
    /// their elapsed timers without relying on every exit path to clear them.
    pub(super) fn sync_busy_clock(&mut self, now: Instant) {
        if self.is_busy() {
            self.busy_started.get_or_insert(now);
            if self.last_activity.is_none() {
                self.last_activity = Some(now);
            }
        } else {
            self.busy_started = None;
            self.last_activity = None;
        }
    }

    pub(super) fn clear_busy_clock(&mut self) {
        self.busy_started = None;
        self.last_activity = None;
    }

    /// Drain the stream channel without touching any other tab's state.
    /// Returns the next action the owning tab's UI/exec loop should take.
    pub(super) fn poll_stream(&mut self) -> StreamPoll {
        let Some(rx) = self.rx.take() else {
            return StreamPoll::Idle;
        };
        let mut finished = false;
        let mut disconnected = false;
        let mut tool_calls: Option<Vec<ToolCall>> = None;
        loop {
            match rx.try_recv() {
                Ok(StreamUpdate::Delta(delta)) => {
                    self.partial.push_str(&delta);
                    self.note_activity(Instant::now());
                }
                Ok(StreamUpdate::ToolCalls(calls)) => {
                    tool_calls = Some(calls);
                    self.note_activity(Instant::now());
                }
                Ok(StreamUpdate::Done) => {
                    self.note_activity(Instant::now());
                    finished = true;
                    break;
                }
                Ok(StreamUpdate::Error(err)) => {
                    self.error = Some(err);
                    self.note_activity(Instant::now());
                    finished = true;
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        if let Some(calls) = tool_calls {
            if let Some(turn) = self.turn.as_mut() {
                turn.calls = calls;
            }
        }
        if finished || disconnected {
            let has_calls = self
                .turn
                .as_ref()
                .is_some_and(|turn| !turn.calls.is_empty());
            if finished && has_calls {
                let calls = self
                    .turn
                    .as_ref()
                    .map(|turn| turn.calls.clone())
                    .unwrap_or_default();
                self.messages.push(ChatMessage::assistant_tool_calls(calls));
                self.partial.clear();
                if disconnected && self.error.is_none() {
                    self.error = Some("The connection ended unexpectedly".to_owned());
                }
                if disconnected {
                    settle_tool_turn(self, "The connection ended before this tool ran.");
                    self.cancelled = false;
                    return StreamPoll::Disconnected;
                }
                return StreamPoll::AdvanceTools;
            }
            if !self.partial.is_empty() {
                let partial = std::mem::take(&mut self.partial);
                self.messages.push(ChatMessage::assistant(partial));
            }
            if disconnected && self.error.is_none() {
                self.error = Some("The connection ended unexpectedly".to_owned());
            }
            self.cancelled = false;
            clear_tool_turn(self);
            if finished {
                return StreamPoll::Finished;
            }
            self.pending_workflow = None;
            return StreamPoll::Disconnected;
        }
        self.rx = Some(rx);
        StreamPoll::Pending
    }

    /// Stop and settle only this conversation's stream receiver.
    pub(super) fn cancel_response(&mut self) {
        let Some(rx) = self.rx.take() else {
            self.cancelled = true;
            return;
        };
        self.cancel.store(true, Ordering::Relaxed);
        while let Ok(update) = rx.try_recv() {
            if let StreamUpdate::Delta(delta) = update {
                self.partial.push_str(&delta);
            }
        }
        if !self.partial.is_empty() {
            let partial = std::mem::take(&mut self.partial);
            self.messages.push(ChatMessage::assistant(partial));
        }
        self.cancelled = true;
    }

    /// Human-readable progress for every busy phase, including elapsed and
    /// last-activity time. Returns `None` when idle so callers do not animate
    /// or request repaints outside an active turn.
    pub(super) fn agent_progress(&self, now: Instant, max_rounds: usize) -> Option<AgentProgress> {
        if !self.is_busy() {
            return None;
        }
        let started = self.busy_started.unwrap_or(now);
        let last_activity = self.last_activity.unwrap_or(started);
        let elapsed = now.saturating_duration_since(started);
        let last_activity_ago = now.saturating_duration_since(last_activity);
        let max_rounds = max_rounds.max(1);
        let label = if self.pending_exec.is_some() {
            "awaiting exec approval".to_owned()
        } else if self.running_exec.is_some() {
            if let Some(turn) = &self.turn {
                format!("tool round {}/{}: running exec", turn.round, max_rounds)
            } else {
                "running exec".to_owned()
            }
        } else if let Some(turn) = &self.turn {
            if let Some(request) = &turn.permission {
                let kind = if permission_is_exec(request) {
                    "exec approval"
                } else {
                    "tool approval"
                };
                format!("tool round {}/{}: awaiting {kind}", turn.round, max_rounds)
            } else if let Some(pending) = &self.pending_fs {
                let step = match pending.request {
                    PendingFsRequest::Execute { .. } => "running tool",
                    PendingFsRequest::Preview { .. } => "preparing approval",
                };
                format!("tool round {}/{}: {step}", turn.round, max_rounds)
            } else if self.rx.is_some() {
                let step = if self.partial.is_empty() {
                    "thinking"
                } else {
                    "streaming"
                };
                format!("{step} (round {}/{})", turn.round, max_rounds)
            } else {
                format!("tool round {}/{}", turn.round, max_rounds)
            }
        } else if self.rx.is_some() {
            if self.partial.is_empty() {
                "thinking".to_owned()
            } else {
                "streaming".to_owned()
            }
        } else if self.pending_fs.is_some() {
            "running tool".to_owned()
        } else {
            "working".to_owned()
        };
        Some(AgentProgress {
            label,
            elapsed,
            last_activity_ago,
        })
    }
}

impl Drop for ChatState {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(pending) = self.pending_fs.take() {
            pending.cancel();
        }
    }
}

pub(super) enum StreamPoll {
    Idle,
    Pending,
    AdvanceTools,
    Finished,
    Disconnected,
}

/// Per-tab agent conversations, keyed by the owning tab id so switching tabs
/// never shares transcripts, drafts, streams, or pending approvals.
pub(super) struct ChatStore {
    states: HashMap<u64, ChatState>,
}

impl ChatStore {
    pub(super) fn new() -> Self {
        Self {
            states: HashMap::new(),
        }
    }

    pub(super) fn from_ids(ids: &[u64]) -> Self {
        let mut store = Self::new();
        store.ensure_tabs(ids);
        store
    }

    pub(super) fn ensure(&mut self, id: u64) {
        self.states.entry(id).or_insert_with(ChatState::new);
    }

    pub(super) fn ensure_tabs(&mut self, ids: &[u64]) {
        for &id in ids {
            self.ensure(id);
        }
    }

    pub(super) fn get(&self, id: u64) -> Option<&ChatState> {
        self.states.get(&id)
    }

    pub(super) fn get_mut(&mut self, id: u64) -> Option<&mut ChatState> {
        self.states.get_mut(&id)
    }

    /// Install a workflow preview into its owning tab, or queue it there when
    /// that tab is in the background. Returns the preview only for the active
    /// tab so another tab's UI is never mutated by a background fill.
    pub(super) fn queue_workflow_preview(
        &mut self,
        active_tab: Option<u64>,
        tab_id: u64,
        preview: super::workflow_ui::WorkflowPreview,
    ) -> Option<super::workflow_ui::WorkflowPreview> {
        if active_tab == Some(tab_id) {
            return Some(preview);
        }
        if let Some(chat) = self.get_mut(tab_id) {
            chat.pending_workflow_preview = Some(preview);
        }
        None
    }

    /// Consume a queued workflow preview only for the tab that owns it.
    pub(super) fn take_pending_workflow_preview(
        &mut self,
        tab_id: u64,
    ) -> Option<super::workflow_ui::WorkflowPreview> {
        self.get_mut(tab_id)
            .and_then(|chat| chat.pending_workflow_preview.take())
    }

    pub(super) fn remove(&mut self, id: u64) -> Option<ChatState> {
        self.states.remove(&id)
    }

    pub(super) fn clear(&mut self) {
        self.states.clear();
    }

    pub(super) fn ids(&self) -> Vec<u64> {
        self.states.keys().copied().collect()
    }

    pub(super) fn stale_ids(&self, live: &[u64]) -> Vec<u64> {
        self.states
            .keys()
            .copied()
            .filter(|id| !live.contains(id))
            .collect()
    }

    pub(super) fn sync_busy_clocks(&mut self, now: Instant) {
        for chat in self.states.values_mut() {
            chat.sync_busy_clock(now);
        }
    }

    pub(super) fn any_busy(&self) -> bool {
        self.states.values().any(ChatState::is_busy)
    }
}

/// Busy-state snapshot rendered in the chat header, composer, footer, and tab
/// bar. Kept independent of egui so labels and timing are unit-testable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AgentProgress {
    pub label: String,
    pub elapsed: Duration,
    pub last_activity_ago: Duration,
}

impl AgentProgress {
    /// Compact form for the chat header, footer, and tab indicator.
    pub(super) fn compact(&self) -> String {
        format!(
            "{} {} · {}",
            spinner_frame(self.elapsed),
            self.label,
            format_progress_duration(self.elapsed)
        )
    }

    /// Full form with both elapsed and last-activity time for stall detection.
    pub(super) fn line(&self) -> String {
        format!(
            "{} {} · {} elapsed · last activity {} ago",
            spinner_frame(self.elapsed),
            self.label,
            format_progress_duration(self.elapsed),
            format_progress_duration(self.last_activity_ago)
        )
    }
}

pub(super) fn spinner_frame(elapsed: Duration) -> &'static str {
    const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    let frame = (elapsed.as_millis() / 100) as usize % FRAMES.len();
    FRAMES[frame]
}

pub(super) fn format_progress_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 3600 {
        format!("{}h {:02}m", seconds / 3600, (seconds % 3600) / 60)
    } else if seconds >= 60 {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

/// True when the stored tab/directory boundary no longer matches the active
/// one, meaning every non-exec session grant must be dropped.
fn grants_expired(
    stored_raw: Option<&Path>,
    stored_tab: Option<u64>,
    raw: Option<&Path>,
    tab: Option<u64>,
) -> bool {
    stored_raw != raw || stored_tab != tab
}

/// True when an approval card was opened for a different tab or directory than
/// the one that is active now, so it must be treated as a denial.
fn permission_is_stale(
    turn_tab: Option<u64>,
    turn_cwd: Option<&Path>,
    active_tab: Option<u64>,
    active_cwd: Option<&Path>,
) -> bool {
    match (turn_tab, turn_cwd) {
        (Some(tab), Some(cwd)) => active_tab != Some(tab) || active_cwd != Some(cwd),
        _ => true,
    }
}

/// A background preview or execution result may only be applied to the same
/// turn and active tab/directory that requested it.
fn pending_context_is_stale(
    pending_tab: u64,
    pending_cwd: &Path,
    turn_tab: Option<u64>,
    turn_cwd: Option<&Path>,
    active_tab: Option<u64>,
    active_cwd: Option<&Path>,
) -> bool {
    turn_tab != Some(pending_tab)
        || turn_cwd != Some(pending_cwd)
        || permission_is_stale(Some(pending_tab), Some(pending_cwd), active_tab, active_cwd)
}

impl App {
    /// Ensure the per-tab chat map has an entry for every live tab.
    pub(super) fn ensure_chats(&mut self) {
        let ids = self.tabs.ids();
        self.chats.ensure_tabs(&ids);
    }

    /// Drop conversations for tabs that no longer exist and create fresh empty
    /// ones for new tabs. Closing a tab never leaks its transcript or draft.
    pub(super) fn sync_chats(&mut self, ctx: &egui::Context) {
        let ids = self.tabs.ids();
        let stale = self.chats.stale_ids(&ids);
        for id in stale {
            self.cancel_chat_for_tab(id, ctx);
            self.chats.remove(id);
        }
        self.chats.ensure_tabs(&ids);
        self.clear_orphaned_inline_agent();
    }

    /// The inline agent overlay is process-global. Clear it when its owning
    /// pane/tab disappears so it cannot leave the palettes permanently blocked.
    pub(super) fn clear_orphaned_inline_agent(&mut self) {
        let owner_tab = self
            .agent_pane
            .and_then(|pane| self.tabs.tab_for_pane(pane));
        if inline_agent_is_orphaned(self.agent_pane, owner_tab) {
            clear_inline_agent_state(
                &mut self.agent_output_committed,
                &mut self.inline_agent_open,
                &mut self.agent_conversation,
                &mut self.agent_pane,
                &mut self.agent_typed,
            );
        }
    }

    pub(super) fn chat(&self) -> Option<&ChatState> {
        let id = self.tabs.active()?;
        self.chats.get(id)
    }

    pub(super) fn chat_mut(&mut self) -> Option<&mut ChatState> {
        let id = self.tabs.active()?;
        self.chats.get_mut(id)
    }

    pub(super) fn chat_for_tab(&self, tab_id: u64) -> &ChatState {
        self.chats.get(tab_id).expect("tab has chat state")
    }

    pub(super) fn chat_for_tab_mut(&mut self, tab_id: u64) -> &mut ChatState {
        self.chats.get_mut(tab_id).expect("tab has chat state")
    }

    pub(super) fn close_tab_and_chat(&mut self, ctx: &egui::Context, id: u64) -> bool {
        let close_window = super::keymap::close_tab(ctx, &mut self.tabs, id);
        if self.chats.get(id).is_some() {
            self.cancel_chat_for_tab(id, ctx);
            self.chats.remove(id);
        }
        self.clear_orphaned_inline_agent();
        close_window
    }

    /// Session grants are scoped to the tab and directory that produced them.
    /// A `cd` or tab switch clears path grants so a grant cannot follow the
    /// user into a different trust boundary. Exec command grants stay for the
    /// rest of the process session, as documented.
    pub(super) fn expire_tool_grants(&mut self) {
        let raw = self.active_cwd().map(std::path::PathBuf::from);
        let tab = self.tabs.active();
        if !grants_expired(
            self.allowed_tools_raw.as_deref(),
            self.allowed_tools_tab,
            raw.as_deref(),
            tab,
        ) {
            return;
        }
        self.allowed_tools_raw = raw;
        self.allowed_tools_tab = tab;
        self.allowed_tools.retain(|key| key.tool == ToolName::Exec);
    }

    /// Session path grants only apply to the active tab and directory that
    /// produced them. Exec command grants stay process-wide, and background
    /// tabs must not borrow path grants approved in another tab.
    pub(super) fn grants_for_tab(&self, tab_id: u64) -> HashSet<PermissionKey> {
        let path_grants_apply = self.tabs.active() == Some(tab_id)
            && self.allowed_tools_tab == Some(tab_id)
            && self.allowed_tools_raw == self.cwd_for_tab(tab_id).map(std::path::PathBuf::from);
        self.allowed_tools
            .iter()
            .filter(|key| key.tool == ToolName::Exec || path_grants_apply)
            .cloned()
            .collect()
    }

    pub(super) fn open_chat(&mut self, ctx: &egui::Context) {
        self.tabs.set_chat_open(true);
        self.chat_focus = true;
        self.inline_agent_open = false;
        self.picker = None;
        self.history.palette.open = false;
        ctx.request_repaint();
    }

    pub(super) fn close_chat(&mut self, ctx: &egui::Context) {
        if self.chat().is_some_and(|chat| {
            chat.turn.is_some()
                || chat.rx.is_some()
                || chat.running_exec.is_some()
                || chat.pending_exec.is_some()
        }) {
            self.cancel_chat(ctx);
        }
        self.tabs.set_chat_open(false);
        self.chat_focus = false;
        ctx.memory_mut(|m| m.surrender_focus(chat_composer_id()));
        ctx.request_repaint();
    }

    pub(super) fn toggle_chat(&mut self, ctx: &egui::Context) {
        if self.tabs.chat_open() {
            self.close_chat(ctx);
        } else {
            self.open_chat(ctx);
        }
    }

    pub(super) fn send_chat(&mut self, ctx: &egui::Context, focus_composer: bool) {
        let Some(tab_id) = self.tabs.active() else {
            return;
        };
        if self.chat_for_tab(tab_id).input.trim().is_empty()
            || self.chat_for_tab(tab_id).rx.is_some()
            || self.chat_for_tab(tab_id).running_exec.is_some()
            || self.chat_for_tab(tab_id).pending_exec.is_some()
        {
            return;
        }
        self.expire_tool_grants();
        // A permission dialog can leave a turn pending with no receiver. Settle
        // it before starting another question so no tool call is left unanswered.
        self.audit_pending_approval_for_tab(tab_id);
        settle_tool_turn(
            self.chat_for_tab_mut(tab_id),
            "The user started another question, so it was not run.",
        );
        if self.settings.base_url.trim().is_empty() {
            self.chat_for_tab_mut(tab_id).error =
                Some("Configure the base URL in Settings".to_owned());
            return;
        }
        if self.settings.model.trim().is_empty() {
            self.chat_for_tab_mut(tab_id).error = Some("Configure a model in Settings".to_owned());
            return;
        }
        let turn = match new_tool_turn(
            Some(tab_id),
            self.tabs.active_pane_id(),
            self.active_cwd().as_deref(),
        ) {
            Ok(turn) => turn,
            Err(err) => {
                self.chat_for_tab_mut(tab_id).error = Some(err);
                return;
            }
        };
        {
            let chat = self.chat_for_tab_mut(tab_id);
            let input = std::mem::take(&mut chat.input);
            chat.messages.push(ChatMessage::user(input.trim()));
            chat.composer_history.reset();
            chat.partial.clear();
            chat.error = None;
            chat.cancelled = false;
            chat.clear_busy_clock();
            chat.turn = Some(turn);
            chat.note_activity(Instant::now());
        }
        self.spawn_chat_request_for_tab(tab_id, ctx);
        if focus_composer {
            self.chat_focus = true;
        }
        ctx.request_repaint();
    }

    pub(super) fn spawn_chat_request_for_tab(&mut self, tab_id: u64, ctx: &egui::Context) {
        let context = self.chat_context_for_tab(tab_id);
        let agent_exec = self.settings.agent_exec;
        let messages =
            build_messages_with_exec(&context, &self.chat_for_tab(tab_id).messages, agent_exec);
        let mut client = LlmClient {
            base_url: self.settings.base_url.clone(),
            api_key: self.settings.api_key.clone(),
            session_id: self
                .settings
                .send_session_id
                .then(|| self.session_id.clone()),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let chat = self.chat_for_tab_mut(tab_id);
            chat.rx = Some(rx);
            chat.note_activity(Instant::now());
        }
        let model = self.settings.model.clone();
        let mut tools = tool_definitions();
        if agent_exec {
            tools.push(exec_tool_definition());
        }
        let repaint_ctx = ctx.clone();
        let error_tx = tx.clone();
        let submit = self.jobs.submit(move |cancel| {
            client.cancel = cancel.clone();
            // Repaint once per received batch instead of polling the channel
            // every frame while the model is thinking or idle between tokens.
            let result = client.stream_with_progress(&model, &messages, &tx, &tools, || {
                repaint_ctx.request_repaint()
            });
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            if let Err(err) = result {
                let _ = tx.send(StreamUpdate::Error(err));
                repaint_ctx.request_repaint();
            }
        });
        match submit {
            Ok(handle) => self.chat_for_tab_mut(tab_id).cancel = handle.flag(),
            Err(err) => {
                log::warn!("chat request not queued: {err}");
                self.chat_for_tab_mut(tab_id).cancel = Arc::new(AtomicBool::new(false));
                let _ = error_tx.send(StreamUpdate::Error(format!(
                    "Could not start chat request: {err}"
                )));
                ctx.request_repaint();
            }
        }
        ctx.request_repaint();
    }

    pub(super) fn poll_chat(&mut self, ctx: &egui::Context) {
        for tab_id in self.tabs.ids() {
            self.poll_fs_tools_for_tab(tab_id, ctx);
            self.poll_chat_for_tab(tab_id, ctx);
        }
    }

    pub(super) fn poll_chat_for_tab(&mut self, tab_id: u64, ctx: &egui::Context) {
        let action = self.chat_for_tab_mut(tab_id).poll_stream();
        match action {
            StreamPoll::AdvanceTools => self.advance_tools_for_tab(tab_id, ctx),
            StreamPoll::Finished => self.finish_workflow_fill(tab_id, ctx),
            StreamPoll::Idle | StreamPoll::Pending | StreamPoll::Disconnected => {}
        }
    }

    pub(super) fn poll_fs_tools_for_tab(&mut self, tab_id: u64, ctx: &egui::Context) {
        let received = {
            let Some(pending) = self.chat_for_tab(tab_id).pending_fs.as_ref() else {
                return;
            };
            match pending.rx.try_recv() {
                Ok(reply) => Some(reply),
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(10));
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
            }
        };
        if received.is_some() {
            self.chat_for_tab_mut(tab_id).note_activity(Instant::now());
        }
        let pending = self
            .chat_for_tab_mut(tab_id)
            .pending_fs
            .take()
            .expect("pending fs checked");
        let current_cwd = self
            .cwd_for_tab(tab_id)
            .and_then(|cwd| std::fs::canonicalize(cwd).ok());
        let (turn_tab, turn_cwd) = {
            let turn = self.chat_for_tab(tab_id).turn.as_ref();
            (
                turn.map(|turn| turn.tab_id),
                turn.map(|turn| turn.cwd.clone()),
            )
        };
        let stale = pending_context_is_stale(
            pending.tab_id,
            &pending.cwd,
            turn_tab,
            turn_cwd.as_deref(),
            Some(tab_id),
            current_cwd.as_deref(),
        );
        match pending.request {
            PendingFsRequest::Execute { call } => {
                let result = match received {
                    Some(ToolReply::Executed(result)) => result,
                    Some(_) => Err("Filesystem worker returned an unexpected reply".to_owned()),
                    None => Err("Filesystem worker is unavailable".to_owned()),
                };
                let outcome = result.unwrap_or_else(|err| ToolOutcome {
                    call_id: call.id.clone(),
                    content: format!("Error: {err}"),
                    changed_path: None,
                });
                if stale {
                    if let Some(turn) = self.chat_for_tab_mut(tab_id).turn.as_mut() {
                        turn.stopped = true;
                    }
                    self.advance_tools_for_tab(tab_id, ctx);
                    return;
                }
                if let Some(turn) = self.chat_for_tab_mut(tab_id).turn.as_mut() {
                    turn.outcomes.push(outcome);
                    turn.next += 1;
                }
                self.advance_tools_for_tab(tab_id, ctx);
            }
            PendingFsRequest::Preview { mut request } => {
                let result = match received {
                    Some(ToolReply::Previewed(result)) => result,
                    Some(_) => Err("Filesystem worker returned an unexpected reply".to_owned()),
                    None => Err("Filesystem worker is unavailable".to_owned()),
                };
                if stale {
                    if let Some(turn) = self.chat_for_tab_mut(tab_id).turn.as_mut() {
                        audit_file_call(
                            &request.call,
                            &turn.cwd,
                            ExecDecision::Deny,
                            Some(&request.key.path),
                        );
                        turn.stopped = true;
                    }
                    self.advance_tools_for_tab(tab_id, ctx);
                    return;
                }
                request.preview = Some(result);
                let Some(turn) = self.chat_for_tab_mut(tab_id).turn.as_mut() else {
                    return;
                };
                turn.permission = Some(request);
                ctx.request_repaint();
            }
        }
    }

    pub(super) fn advance_tools_for_tab(&mut self, tab_id: u64, ctx: &egui::Context) {
        if self.chat_for_tab(tab_id).running_exec.is_some()
            || self.chat_for_tab(tab_id).pending_fs.is_some()
        {
            return;
        }
        let Some(mut turn) = self.chat_for_tab_mut(tab_id).turn.take() else {
            return;
        };
        self.chat_for_tab_mut(tab_id).note_activity(Instant::now());
        let policy = ExecPolicy::from_config(&self.settings.exec_allowlist);
        let allowed = self.grants_for_tab(tab_id);
        loop {
            if turn.next >= turn.calls.len() {
                break;
            }
            match next_tool_action_with_policy(&turn, &allowed, &policy) {
                ToolAction::Execute {
                    call,
                    grant,
                    approved_path,
                } => {
                    turn.consume_once(&call, approved_path.as_deref());
                    if is_exec_call(&call) {
                        if !self.settings.agent_exec {
                            turn.outcomes.push(ToolOutcome {
                                call_id: call.id.clone(),
                                content: "Agent execute mode is disabled; command not run."
                                    .to_owned(),
                                changed_path: None,
                            });
                            turn.next += 1;
                            continue;
                        }
                        let Some(command) = call_command(&call) else {
                            turn.outcomes.push(ToolOutcome {
                                call_id: call.id.clone(),
                                content: "Error: missing exec command".to_owned(),
                                changed_path: None,
                            });
                            turn.next += 1;
                            continue;
                        };
                        // Auto-approved commands run with the `command`
                        // prefix so shell aliases or functions cannot shadow
                        // the allowlisted name. Approved commands run exactly
                        // as shown on the card.
                        let decision_now = policy.evaluate(&command);
                        let exec_text = if decision_now == ExecDecision::Allow {
                            format!("command {command}")
                        } else {
                            command.clone()
                        };
                        match self.start_exec(tab_id, &call, &exec_text, turn.pane_id, &turn.cwd) {
                            Ok(mut run) => {
                                let decision = if decision_now == ExecDecision::Allow {
                                    ExecDecision::Allow
                                } else if grant == Grant::Session {
                                    ExecDecision::SessionAllow
                                } else {
                                    ExecDecision::Approve
                                };
                                exec::audit(&command, &run.cwd, decision, policy.risk(&command));
                                run.original_command = Some(command);
                                turn.next += 1;
                                let chat = self.chat_for_tab_mut(tab_id);
                                chat.running_exec = Some(run);
                                chat.turn = Some(turn);
                                ctx.request_repaint();
                                return;
                            }
                            Err(err) => {
                                turn.outcomes.push(ToolOutcome {
                                    call_id: call.id.clone(),
                                    content: format!("Error: {err}"),
                                    changed_path: None,
                                });
                                turn.next += 1;
                            }
                        }
                    } else {
                        let decision = match grant {
                            Grant::None => ExecDecision::Allow,
                            Grant::Once => ExecDecision::Approve,
                            Grant::Session => ExecDecision::SessionAllow,
                        };
                        audit_file_call(&call, &turn.cwd, decision, approved_path.as_deref());
                        let (rx, cancel) =
                            self.chat_for_tab_mut(tab_id).fs_worker.execute_approved(
                                call.clone(),
                                turn.cwd.clone(),
                                std::env::var("HOME").ok(),
                                approved_path.clone(),
                            );
                        let chat = self.chat_for_tab_mut(tab_id);
                        chat.pending_fs = Some(PendingFs {
                            request: PendingFsRequest::Execute { call },
                            rx,
                            cancel,
                            tab_id: turn.tab_id,
                            cwd: turn.cwd.clone(),
                        });
                        chat.turn = Some(turn);
                        ctx.request_repaint();
                        return;
                    }
                }
                ToolAction::Deny { call, reason } => {
                    if is_exec_call(&call) {
                        if let Some(command) = call_command(&call) {
                            exec::audit(
                                &command,
                                &turn.cwd,
                                ExecDecision::Deny,
                                policy.risk(&command),
                            );
                        }
                    } else {
                        audit_file_call(&call, &turn.cwd, ExecDecision::Deny, None);
                    }
                    turn.outcomes.push(ToolOutcome {
                        call_id: call.id.clone(),
                        content: format!("Denied: {reason}"),
                        changed_path: None,
                    });
                    turn.next += 1;
                }
                ToolAction::Ask(request) => {
                    if !is_exec_call(&request.call) {
                        audit_file_call(
                            &request.call,
                            &turn.cwd,
                            ExecDecision::Prompt,
                            Some(&request.key.path),
                        );
                    }
                    if request.key.tool.is_write() {
                        let (rx, cancel) =
                            self.chat_for_tab_mut(tab_id).fs_worker.preview_approved(
                                request.call.clone(),
                                turn.cwd.clone(),
                                std::env::var("HOME").ok(),
                                Some(request.key.path.clone()),
                            );
                        let chat = self.chat_for_tab_mut(tab_id);
                        chat.pending_fs = Some(PendingFs {
                            request: PendingFsRequest::Preview { request },
                            rx,
                            cancel,
                            tab_id: turn.tab_id,
                            cwd: turn.cwd.clone(),
                        });
                        chat.turn = Some(turn);
                        ctx.request_repaint();
                        return;
                    }
                    turn.permission = Some(request);
                    self.chat_for_tab_mut(tab_id).turn = Some(turn);
                    ctx.request_repaint();
                    return;
                }
                ToolAction::Finish => break,
            }
        }
        let max_rounds = self.settings.max_tool_rounds();
        let chat = self.chat_for_tab_mut(tab_id);
        push_tool_results(
            chat,
            &turn,
            "The user denied this operation; the rest of the round was not run.",
        );
        if turn.round >= max_rounds {
            chat.messages.push(ChatMessage::assistant(format!(
                "Reached the limit of {max_rounds} tool rounds."
            )));
            return;
        }
        turn.round += 1;
        turn.calls.clear();
        turn.outcomes.clear();
        turn.next = 0;
        turn.permission = None;
        turn.once_allowed.clear();
        turn.stopped = false;
        chat.turn = Some(turn);
        self.spawn_chat_request_for_tab(tab_id, ctx);
    }

    pub(super) fn resolve_permission(&mut self, decision: PermissionDecision, ctx: &egui::Context) {
        let Some(tab_id) = self.tabs.active() else {
            return;
        };
        self.chat_for_tab_mut(tab_id).note_activity(Instant::now());
        // A card can stay open after a directory change. The grant it would
        // create belongs to the old trust boundary, so treat the stale
        // approval as a denial instead of inserting it after the clear.
        let active_tab = self.tabs.active();
        let active_cwd = self
            .active_cwd()
            .and_then(|cwd| std::fs::canonicalize(cwd).ok());
        let Some(mut turn) = self.chat_for_tab_mut(tab_id).turn.take() else {
            return;
        };
        let stale = permission_is_stale(
            Some(turn.tab_id),
            Some(turn.cwd.as_path()),
            active_tab,
            active_cwd.as_deref(),
        );
        let decision = if stale {
            PermissionDecision::Deny
        } else {
            decision
        };
        if decision == PermissionDecision::Deny {
            if let Some(request) = turn.permission.as_ref() {
                if is_exec_call(&request.call) {
                    if let Some(command) = call_command(&request.call) {
                        let policy = ExecPolicy::from_config(&self.settings.exec_allowlist);
                        exec::audit(
                            &command,
                            &turn.cwd,
                            ExecDecision::Deny,
                            policy.risk(&command),
                        );
                    }
                } else {
                    audit_file_call(
                        &request.call,
                        &turn.cwd,
                        ExecDecision::Deny,
                        Some(&request.key.path),
                    );
                }
            }
        }
        self.expire_tool_grants();
        apply_permission(&mut turn, &mut self.allowed_tools, decision);
        self.chat_for_tab_mut(tab_id).turn = Some(turn);
        self.advance_tools_for_tab(tab_id, ctx);
    }

    /// A pending approval card dropped without a decision (chat closed,
    /// new question, disconnect) is an implicit Deny and must be audited.
    fn audit_pending_approval_for_tab(&self, tab_id: u64) {
        audit_pending_approval(self.chat_for_tab(tab_id), &self.settings.exec_allowlist);
    }

    pub(super) fn cancel_chat(&mut self, ctx: &egui::Context) {
        if let Some(tab_id) = self.tabs.active() {
            self.cancel_chat_for_tab(tab_id, ctx);
        }
    }

    pub(super) fn cancel_chat_for_tab(&mut self, tab_id: u64, ctx: &egui::Context) {
        if self.chats.get(tab_id).is_none() {
            return;
        }
        {
            let chat = self.chat_for_tab_mut(tab_id);
            chat.pending_workflow = None;
            chat.pending_workflow_preview = None;
            chat.clear_busy_clock();
        }
        self.audit_pending_approval_for_tab(tab_id);
        if let Some(pending) = self.chat_for_tab_mut(tab_id).pending_fs.take() {
            pending.cancel();
        }
        let allowlist = self.settings.exec_allowlist.clone();
        cancel_pending_exec(self.chat_for_tab_mut(tab_id), &allowlist);
        cancel_running_exec(self.chat_for_tab_mut(tab_id), &allowlist);
        settle_tool_turn(
            self.chat_for_tab_mut(tab_id),
            "The user cancelled this tool, so it was not run.",
        );
        self.chat_for_tab_mut(tab_id).cancel_response();
        ctx.request_repaint();
    }

    pub(super) fn retry_chat(&mut self, ctx: &egui::Context) {
        let Some(tab_id) = self.tabs.active() else {
            return;
        };
        {
            let chat = self.chat_for_tab_mut(tab_id);
            chat.error = None;
            chat.cancelled = false;
        }
        let Some(index) = self
            .chat_for_tab(tab_id)
            .messages
            .iter()
            .rposition(|message| matches!(message.role, Role::User))
        else {
            return;
        };
        let content = self.chat_for_tab(tab_id).messages[index].content.clone();
        {
            let chat = self.chat_for_tab_mut(tab_id);
            chat.messages.truncate(index);
            chat.input = content;
        }
        self.send_chat(ctx, true);
    }

    pub(super) fn submit_inline_question(&mut self, typed: &str, ctx: &egui::Context) {
        let Some(tab_id) = self.tabs.active() else {
            return;
        };
        let question = typed
            .trim()
            .strip_prefix('!')
            .unwrap_or(typed.trim())
            .trim();
        if question.is_empty() {
            return;
        }
        // The inline overlay is still global; do not let another tab overwrite it.
        let owner_tab = self
            .agent_pane
            .and_then(|pane| self.tabs.tab_for_pane(pane));
        if inline_agent_conflicts_with_tab(
            self.inline_agent_open,
            self.agent_output_committed,
            owner_tab,
            tab_id,
        ) {
            self.chat_for_tab_mut(tab_id).error =
                Some("An inline agent response is already in progress in another tab".to_owned());
            return;
        }
        if let Some(name) = question.strip_prefix("workflow ").map(str::trim) {
            if self.chat_for_tab(tab_id).rx.is_some()
                || self.chat_for_tab(tab_id).running_exec.is_some()
                || self.chat_for_tab(tab_id).pending_exec.is_some()
            {
                self.chat_for_tab_mut(tab_id).error =
                    Some("An agent response is already in progress".to_owned());
                return;
            }
            self.inline_agent_open = true;
            self.agent_pane = self.tabs.active_pane_id();
            self.agent_output_committed = false;
            self.agent_typed = typed.trim().to_owned();
            let entry = history_entry_text(typed.trim());
            if self.agent_history.last() != Some(&entry) {
                self.agent_history.push(entry);
            }
            self.start_workflow_fill(name, ctx);
            return;
        }
        self.chat_for_tab_mut(tab_id).pending_workflow = None;
        if self.chat_for_tab(tab_id).rx.is_some()
            || self.chat_for_tab(tab_id).running_exec.is_some()
            || self.chat_for_tab(tab_id).pending_exec.is_some()
        {
            self.chat_for_tab_mut(tab_id).error =
                Some("An agent response is already in progress".to_owned());
            return;
        }
        self.inline_agent_open = true;
        self.agent_pane = self.tabs.active_pane_id();
        self.agent_output_committed = false;
        self.agent_typed = typed.trim().to_owned();
        self.chat_for_tab_mut(tab_id).input = question.to_owned();
        let entry = history_entry_text(typed.trim());
        if self.agent_history.last() != Some(&entry) {
            self.agent_history.push(entry);
        }
        self.send_chat(ctx, false);
    }

    pub(super) fn commit_agent_output(&mut self) {
        let Some(tab_id) = self
            .agent_pane
            .and_then(|pane| self.tabs.tab_for_pane(pane))
        else {
            return;
        };
        let (streaming, turn_pending, preview_pending) = {
            let chat = self.chat_for_tab(tab_id);
            (
                chat.rx.is_some(),
                chat.turn.is_some(),
                chat.pending_workflow_preview.is_some(),
            )
        };
        if preview_pending
            || !should_commit_agent_output(
                self.agent_output_committed,
                streaming,
                self.agent_typed.is_empty(),
                turn_pending,
            )
        {
            return;
        }
        let answer = {
            let chat = self.chat_for_tab(tab_id);
            if let Some(error) = &chat.error {
                error.clone()
            } else if !chat.partial.is_empty() {
                chat.partial.clone()
            } else {
                chat.messages
                    .iter()
                    .rev()
                    .find(|message| message.role == Role::Assistant)
                    .map(|message| message.content.clone())
                    .unwrap_or_default()
            }
        };
        let mut output = String::new();
        output.push_str(&self.agent_typed);
        output.push_str("\r\n");
        for line in answer.lines() {
            output.push_str(&visible_terminal_line(line));
            output.push_str("\r\n");
        }
        if let Some(pane) = self.agent_pane.and_then(|id| self.tabs.pane_mut(id)) {
            pane.backend
                .inject_output_preserving_prompt(output.as_bytes());
        }
        self.agent_output_committed = true;
        self.inline_agent_open = false;
        self.agent_conversation = true;
    }

    pub(super) fn submit_chat(&mut self, ctx: &egui::Context) {
        let Some(tab_id) = self.tabs.active() else {
            return;
        };
        let text = self.chat_for_tab(tab_id).input.trim().to_owned();
        if text.is_empty() {
            return;
        }
        self.chat_for_tab_mut(tab_id).composer_history.reset();
        if is_bare_bang(&text) {
            self.chat_for_tab_mut(tab_id).input.clear();
            self.close_chat(ctx);
            return;
        }
        if let Some(name) = text.strip_prefix("!workflow ").map(str::trim) {
            self.start_workflow_fill(name, ctx);
            return;
        }
        self.chat_for_tab_mut(tab_id).pending_workflow = None;
        if text.starts_with('!') {
            if text.contains(['\n', '\r']) {
                self.chat_for_tab_mut(tab_id).error =
                    Some("! commands must fit on one line".to_owned());
                return;
            }
            if let Some(command) = bang_command(&text) {
                self.run_bang(command, ctx);
                return;
            }
        }
        self.send_chat(ctx, true);
    }

    /// Runs an assistant code block through the command policy. This keeps the
    /// code-block Execute button from bypassing the denylist or approval card.
    pub(super) fn run_after_policy(&mut self, command: &str, ctx: &egui::Context) {
        let Some(tab_id) = self.tabs.active() else {
            return;
        };
        if self.chat_for_tab(tab_id).running_exec.is_some()
            || self.chat_for_tab(tab_id).pending_exec.is_some()
            || self.chat_for_tab(tab_id).rx.is_some()
            || self.chat_for_tab(tab_id).turn.is_some()
        {
            self.chat_for_tab_mut(tab_id).error =
                Some("Wait for the current chat turn to finish".to_owned());
            ctx.request_repaint();
            return;
        }
        if let Some(reason) = exec::command_error(command) {
            self.chat_for_tab_mut(tab_id).error =
                Some(format!("Commands must be a single line: {reason}"));
            ctx.request_repaint();
            return;
        }
        let Some(pane_id) = self.tabs.active_pane_id() else {
            self.chat_for_tab_mut(tab_id).error =
                Some("No active pane to run the command".to_owned());
            ctx.request_repaint();
            return;
        };
        let policy = ExecPolicy::from_config(&self.settings.exec_allowlist);
        let cwd = self
            .active_cwd()
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let cwd = std::fs::canonicalize(&cwd).unwrap_or(cwd);
        match policy.evaluate(command) {
            ExecDecision::Allow => {
                let pending = PendingExec {
                    command: command.to_owned(),
                    cwd,
                    pane_id,
                };
                if let Err(err) = self.start_code_block_exec(pending, ExecDecision::Allow, ctx) {
                    self.chat_for_tab_mut(tab_id).error = Some(err);
                    ctx.request_repaint();
                }
            }
            ExecDecision::Prompt => {
                let chat = self.chat_for_tab_mut(tab_id);
                chat.pending_exec = Some(PendingExec {
                    command: command.to_owned(),
                    cwd,
                    pane_id,
                });
                chat.note_activity(Instant::now());
                ctx.request_repaint();
            }
            ExecDecision::Deny => {
                exec::audit(command, &cwd, ExecDecision::Deny, policy.risk(command));
                self.chat_for_tab_mut(tab_id).error = Some(format!(
                    "Command blocked: {}",
                    exec::deny_reason(command).unwrap_or("denied by policy")
                ));
                ctx.request_repaint();
            }
            ExecDecision::Cancel | ExecDecision::Approve | ExecDecision::SessionAllow => {}
        }
    }

    pub(super) fn deny_pending_exec(&mut self, ctx: &egui::Context) {
        let Some(tab_id) = self.tabs.active() else {
            return;
        };
        if let Some(pending) = self.chat_for_tab_mut(tab_id).pending_exec.take() {
            let policy = ExecPolicy::from_config(&self.settings.exec_allowlist);
            exec::audit(
                &pending.command,
                &pending.cwd,
                ExecDecision::Deny,
                policy.risk(&pending.command),
            );
            self.chat_for_tab_mut(tab_id).error = Some("Command denied".to_owned());
            ctx.request_repaint();
        }
    }

    pub(super) fn run_bang(&mut self, command: &str, ctx: &egui::Context) {
        let Some(tab_id) = self.tabs.active() else {
            return;
        };
        // Manual `!command` is independent of an in-flight model reply.
        // Only a running or pending agent exec must block it.
        if self.chat_for_tab(tab_id).running_exec.is_some()
            || self.chat_for_tab(tab_id).pending_exec.is_some()
        {
            self.chat_for_tab_mut(tab_id).error =
                Some("Wait for the current chat turn to finish".to_owned());
            ctx.request_repaint();
            return;
        }
        let Ok(id) = command_target(self.tabs.active()) else {
            self.chat_for_tab_mut(tab_id).error =
                Some("No active tab to run the command".to_owned());
            return;
        };
        let Some(tab) = self.tabs.tab_mut(id) else {
            self.chat_for_tab_mut(tab_id).error =
                Some("No active tab to run the command".to_owned());
            return;
        };
        tab.backend_mut()
            .process_command(BackendCommand::Write(format!("{command}\n").into_bytes()));
        self.tabs.start_chat_task(id, command.to_owned());
        {
            let chat = self.chat_for_tab_mut(tab_id);
            chat.input.clear();
            chat.messages.push(ChatMessage::user(format!("!{command}")));
            chat.composer_history.reset();
            chat.error = None;
        }
        self.close_chat(ctx);
        ctx.request_repaint();
    }

    pub(super) fn insert_command(&mut self, text: &str, ctx: &egui::Context) {
        let Some(tab_id) = self.tabs.active() else {
            return;
        };
        if self.chat_for_tab(tab_id).running_exec.is_some()
            || self.chat_for_tab(tab_id).pending_exec.is_some()
        {
            self.chat_for_tab_mut(tab_id).error =
                Some("An agent command is still running".to_owned());
            ctx.request_repaint();
            return;
        }
        let Ok(id) = command_target(self.tabs.active()) else {
            self.chat_for_tab_mut(tab_id).error =
                Some("No active tab to insert the command".to_owned());
            return;
        };
        if let Some(tab) = self.tabs.tab_mut(id) {
            tab.backend_mut()
                .process_command(BackendCommand::Write(text.as_bytes().to_vec()));
        }
        self.close_chat(ctx);
        ctx.request_repaint();
    }

    pub(super) fn inline_agent_lines(&self) -> Vec<String> {
        if !self.inline_agent_open {
            return Vec::new();
        }
        let Some(tab_id) = self.tabs.active() else {
            return Vec::new();
        };
        let chat = self.chat_for_tab(tab_id);
        if chat.rx.is_some() && chat.partial.is_empty() {
            return vec!["…".to_owned()];
        }
        if !chat.partial.is_empty() {
            return chat.partial.lines().map(str::to_owned).collect();
        }
        if let Some(error) = &chat.error {
            return vec![error.clone()];
        }
        chat.messages
            .iter()
            .rev()
            .find(|message| message.role == Role::Assistant)
            .map(|message| message.content.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }
}

/// A pending approval card dropped without a decision (chat closed, new
/// question, disconnect, or cancel) is an implicit Deny and must be audited.
fn audit_pending_approval(chat: &ChatState, allowlist: &[String]) {
    if let Some(turn) = chat.turn.as_ref() {
        if let Some(request) = turn.permission.as_ref() {
            if is_exec_call(&request.call) {
                if let Some(command) = call_command(&request.call) {
                    let policy = ExecPolicy::from_config(allowlist);
                    exec::audit(
                        &command,
                        &turn.cwd,
                        ExecDecision::Deny,
                        policy.risk(&command),
                    );
                }
            } else {
                audit_file_call(
                    &request.call,
                    &turn.cwd,
                    ExecDecision::Deny,
                    Some(&request.key.path),
                );
            }
        }
        if let Some(PendingFsRequest::Preview { request }) =
            chat.pending_fs.as_ref().map(|pending| &pending.request)
        {
            audit_file_call(
                &request.call,
                &turn.cwd,
                ExecDecision::Deny,
                Some(&request.key.path),
            );
        }
    }
}

/// Audits and drops a code-block execution card. No terminal input is sent:
/// the card does not own any pane state.
fn cancel_pending_exec(chat: &mut ChatState, allowlist: &[String]) {
    if let Some(pending) = chat.pending_exec.take() {
        let policy = ExecPolicy::from_config(allowlist);
        exec::audit(
            &pending.command,
            &pending.cwd,
            ExecDecision::Deny,
            policy.risk(&pending.command),
        );
    }
}

/// Cancels the running agent command in its ephemeral PTY. The user's pane is
/// intentionally untouched so cancel never injects bytes into their shell.
fn cancel_running_exec(chat: &mut ChatState, allowlist: &[String]) {
    if let Some(run) = chat.running_exec.take() {
        run.cancel();
        let command = run.original_command.as_deref().unwrap_or(&run.command);
        exec::audit(
            command,
            &run.cwd,
            ExecDecision::Cancel,
            ExecPolicy::from_config(allowlist).risk(command),
        );
        if run.from_tool_call {
            if let Some(turn) = chat.turn.as_mut() {
                turn.outcomes.push(ToolOutcome {
                    call_id: run.call_id,
                    content: "Cancelled by the user; the command was interrupted.".to_owned(),
                    changed_path: None,
                });
            }
        }
    }
}

pub(super) fn chat_composer_id() -> egui::Id {
    egui::Id::unique("chat_composer_input")
}
pub fn bang_command(input: &str) -> Option<&str> {
    let command = input.strip_prefix('!')?.trim();
    if command.is_empty() || command.contains(['\n', '\r']) {
        None
    } else {
        Some(command)
    }
}

fn visible_terminal_line(line: &str) -> String {
    line.chars()
        .filter(|ch| *ch == '\t' || !ch.is_control())
        .collect()
}

fn is_bare_bang(input: &str) -> bool {
    input.trim() == "!"
}

fn command_target(active: Option<u64>) -> Result<u64, ()> {
    active.ok_or(())
}
fn should_commit_agent_output(
    committed: bool,
    streaming: bool,
    typed_empty: bool,
    turn_pending: bool,
) -> bool {
    !committed && !streaming && !typed_empty && !turn_pending
}

fn inline_agent_conflicts_with_tab(
    inline_agent_open: bool,
    output_committed: bool,
    owner_tab: Option<u64>,
    active_tab: u64,
) -> bool {
    owner_tab.is_some() && owner_tab != Some(active_tab) && (inline_agent_open || !output_committed)
}

fn inline_agent_is_orphaned(agent_pane: Option<u64>, owner_tab: Option<u64>) -> bool {
    agent_pane.is_some() && owner_tab.is_none()
}

fn clear_inline_agent_state(
    agent_output_committed: &mut bool,
    inline_agent_open: &mut bool,
    agent_conversation: &mut bool,
    agent_pane: &mut Option<u64>,
    agent_typed: &mut String,
) {
    *agent_output_committed = true;
    *inline_agent_open = false;
    *agent_conversation = false;
    *agent_pane = None;
    agent_typed.clear();
}

#[cfg(test)]
mod tests;
