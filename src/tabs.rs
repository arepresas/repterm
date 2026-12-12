use crate::blocks::{now_millis, BlockStore, CommandBlock};
use crate::notifications::{
    first_error_line, CommandMarker, MarkerBuffer, TaskBadge, TaskFinished,
};
use crate::persistence::Workspace;
use crate::shell::{history_setup_command, notification_setup_command, resolve_shell, shell_args};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::Flags;
use egui_term::{BackendCommand, BackendSettings, PtyEvent, RenderableContent, TerminalBackend};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime};

const TASK_POLL_INTERVAL: Duration = Duration::from_millis(200);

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

/// v1 keeps one split direction per tab and divides it into equal panes.
/// Mixed vertical/horizontal trees and drag-resizing are deferred; the
/// direction and pane count are persisted by session restore.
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
    shell: String,
    notification_hooks: bool,
    task: Option<RunningTask>,
    prompt_line: Option<PromptLine>,
    input_since_finish: bool,
    last_input: Option<SystemTime>,
    badge: Option<TaskBadge>,
    event_path: Option<PathBuf>,
    event_offset: u64,
    event_buffer: MarkerBuffer,
    pub blocks: BlockStore,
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
    pub(crate) block_jump_end: Option<u64>,
}

pub struct Tab {
    pub panes: Vec<Pane>,
    pub active_pane: usize,
    pub split: SplitAxis,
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
        }
    }

    fn spawn_pane(
        &mut self,
        ctx: &egui::Context,
        working_directory: Option<PathBuf>,
        prompt_hooks: bool,
    ) -> Result<Pane, Box<dyn std::error::Error + Send + Sync>> {
        let id = self.next_id;
        let shell = resolve_shell(std::env::var("SHELL").ok().as_deref());
        let cwd = working_directory
            .clone()
            .filter(|path| path.is_dir())
            .or_else(|| std::env::current_dir().ok());
        let backend = TerminalBackend::new(
            id,
            ctx.clone(),
            self.sender.clone(),
            BackendSettings {
                args: shell_args(&shell),
                shell: shell.clone(),
                working_directory,
            },
        )
        .map_err(|err| {
            Box::new(std::io::Error::new(
                err.kind(),
                format!("failed to spawn terminal backend: {err}"),
            )) as Box<dyn std::error::Error + Send + Sync>
        })?;

        self.next_id += 1;
        let event_path = if prompt_hooks {
            prepare_event_file(id)
        } else {
            None
        };
        let mut pane = Pane {
            backend,
            title: format!("shell {id}"),
            running: true,
            cwd,
            shell: shell.clone(),
            task: None,
            prompt_line: None,
            input_since_finish: false,
            last_input: None,
            badge: None,
            notification_hooks: false,
            event_path: event_path.clone(),
            event_offset: 0,
            event_buffer: MarkerBuffer::default(),
            blocks: BlockStore::default(),
            active_block: None,
            block_history: 0,
            block_scroll: 0,
            block_rows: Vec::new(),
            block_hover: None,
            block_toolbar: None,
            block_jump_end: None,
        };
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
        Ok(pane)
    }

    pub fn add(
        &mut self,
        ctx: &egui::Context,
        prompt_hooks: bool,
    ) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
        self.add_at(ctx, None, prompt_hooks)
    }

    pub fn add_at(
        &mut self,
        ctx: &egui::Context,
        working_directory: Option<PathBuf>,
        prompt_hooks: bool,
    ) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
        let pane = self.spawn_pane(ctx, working_directory, prompt_hooks)?;
        let id = pane.backend.id;
        self.entries.insert(
            id,
            Tab {
                panes: vec![pane],
                active_pane: 0,
                split: SplitAxis::Vertical,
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
        restore_transactional(self, workspace, prompt_hooks, |tabs, cwd, notify| {
            tabs.spawn_pane(ctx, cwd, notify)
        })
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
        let title = tab
            .panes
            .get(tab.active_pane)
            .map(|pane| pane.title.clone())
            .unwrap_or_else(|| format!("shell {}", self.next_id));

        let mut pane = self.spawn_pane(ctx, working_directory, prompt_hooks)?;
        pane.title = title;
        let Some(tab) = self.entries.get_mut(&tab_id) else {
            return Ok(false);
        };
        tab.panes.push(pane);
        tab.active_pane = tab.panes.len() - 1;
        tab.split = axis;
        Ok(true)
    }

    pub fn remove(&mut self, id: u64) {
        if let Some(tab) = self.entries.remove(&id) {
            for pane in &tab.panes {
                if let Some(path) = pane.event_path.as_deref() {
                    remove_event_file(path);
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
                if let Some(path) = pane.event_path.as_deref() {
                    remove_event_file(path);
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
                    if let Some(path) = pane.event_path.as_deref() {
                        remove_event_file(path);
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
                if let Some(path) = pane.event_path.as_deref() {
                    remove_event_file(path);
                }
            }
        }
        self.entries.clear();
        self.active = None;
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
        if let Some(index) = select_pane_index(tab.panes.len(), tab.active_pane, delta) {
            tab.active_pane = index;
            tab.panes[index].badge = None;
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
        if let Some(pane) = self.pane_mut(pane_id) {
            // `last_content` is refreshed by the terminal view each frame;
            // avoid cloning the full grid just to read its history size.
            let (history, rows) = {
                let content = pane.backend.last_content();
                (content.grid.history_size(), screen_row_hashes(content))
            };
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
                    if name.contains("REPTERM_EVENTS") || name.contains("__repterm_") {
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

    fn pane_input_line_inner(&self, pane_id: u64, require_end: bool) -> Option<String> {
        let pane = self.pane(pane_id)?;
        let content = pane.backend.last_content();
        if !history_input_allowed(pane.task.is_some(), content.terminal_mode) {
            return None;
        }
        let cursor = content.grid.cursor.point;
        input_line_from_cells(
            cursor.line.0,
            cursor.column.0,
            content.grid.display_iter().map(|indexed| {
                (
                    indexed.point.line.0,
                    indexed.point.column.0,
                    indexed.c,
                    indexed
                        .cell
                        .flags
                        .contains(alacritty_terminal::term::cell::Flags::WIDE_CHAR_SPACER),
                )
            }),
            require_end,
        )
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

    /// Prompt text recorded at the last idle prompt, used to strip the echo of
    /// the command and wrapper source from captured output.
    pub fn pane_prompt(&self, pane_id: u64) -> Option<String> {
        self.entries
            .values()
            .flat_map(|tab| tab.panes.iter())
            .find(|pane| pane.backend.id == pane_id)
            .and_then(|pane| pane.prompt_line.as_ref().map(|line| line.text.clone()))
    }

    /// Left prompt recorded at the last idle prompt. Unlike [`Self::pane_prompt`]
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

    pub fn active_pane_id(&self) -> Option<u64> {
        let tab = self.active_tab()?;
        tab.panes.get(tab.active_pane).map(|pane| pane.backend.id)
    }

    pub fn pane_position(&self) -> Option<(usize, usize)> {
        let tab = self.active_tab()?;
        Some((tab.active_pane + 1, tab.panes.len()))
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

#[derive(Debug, PartialEq, Eq)]
struct RestoredPane {
    cwd: Option<PathBuf>,
    title: Option<String>,
    bookmarks: Vec<CommandBlock>,
}

#[derive(Debug, PartialEq, Eq)]
struct RestoredTab {
    panes: Vec<RestoredPane>,
    split: SplitAxis,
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
            cwd: snapshot_cwd(first.cwd.as_deref())
                .or_else(|| snapshot_cwd(snapshot.cwd.as_deref())),
            title: first.title.clone().filter(|title| !title.is_empty()),
            bookmarks: first.bookmarks.clone(),
        }];
        for pane_snapshot in snapshot.panes.iter().skip(1).take(MAX_PANES - 1) {
            panes.push(RestoredPane {
                cwd: snapshot_cwd(pane_snapshot.cwd.as_deref()),
                title: pane_snapshot
                    .title
                    .clone()
                    .filter(|title| !title.is_empty()),
                bookmarks: pane_snapshot.bookmarks.clone(),
            });
        }
        tabs.push(RestoredTab {
            active_pane: restored_active_pane(snapshot.active_pane, panes.len()),
            split: snapshot.split,
            panes,
        });
    }
    tabs
}

/// Stages every spawn in `pending` and only swaps it into `tabs` once all of
/// them succeed. A transient PTY failure therefore cannot destroy the current
/// layout or leave a partially restored workspace behind.
fn restore_transactional(
    tabs: &mut Tabs,
    workspace: &Workspace,
    prompt_hooks: bool,
    mut spawn: impl FnMut(&mut Tabs, Option<PathBuf>, bool) -> Result<Pane, BoxError>,
) -> Result<(), BoxError> {
    let mut pending: Vec<(u64, Tab)> = Vec::new();
    // Every pane spawned during staging, including panes of a tab that is
    // still being built when a later spawn fails.
    let mut staged_events: Vec<PathBuf> = Vec::new();
    let mut stage = || -> Result<(), BoxError> {
        for restored in restore_plan(workspace) {
            let mut panes = restored.panes.into_iter();
            let Some(first) = panes.next() else {
                continue;
            };
            let mut pane = spawn(tabs, first.cwd, prompt_hooks)?;
            if let Some(path) = pane.event_path.clone() {
                staged_events.push(path);
            }
            if let Some(title) = first.title {
                pane.title = title;
            }
            pane.blocks.restore_bookmarks(first.bookmarks);
            let mut tab = Tab {
                panes: vec![pane],
                active_pane: 0,
                split: restored.split,
                broadcast: false,
                chat_open: false,
            };
            for restored_pane in panes {
                let mut pane = spawn(tabs, restored_pane.cwd, prompt_hooks)?;
                if let Some(path) = pane.event_path.clone() {
                    staged_events.push(path);
                }
                if let Some(title) = restored_pane.title {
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
            let pane = spawn(tabs, None, prompt_hooks)?;
            if let Some(path) = pane.event_path.clone() {
                staged_events.push(path);
            }
            let id = pane.backend.id;
            pending.push((
                id,
                Tab {
                    panes: vec![pane],
                    active_pane: 0,
                    split: SplitAxis::Vertical,
                    broadcast: false,
                    chat_open: false,
                },
            ));
        }
        Ok(())
    };
    if let Err(err) = stage() {
        for path in &staged_events {
            remove_event_file(path);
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
    !command.trim().is_empty()
        && !command.contains("__REPTERM_EXEC_BEGIN_")
        && !command.contains("REPTERM_EVENTS")
        && !command.contains("__repterm_")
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
    let mut cells: Vec<(usize, char)> = cells
        .into_iter()
        .filter(|(line_index, _, _, spacer)| *line_index == cursor_line && !*spacer)
        .map(|(_, column, ch, _)| (column, ch))
        .collect();
    cells.sort_unstable_by_key(|(column, _)| *column);
    if require_end {
        let after_cursor = cursor_column.saturating_add(1);
        let editing_near_cursor = cells.iter().any(|(column, ch)| {
            *column >= cursor_column && *column <= after_cursor && !ch.is_whitespace()
        });
        if editing_near_cursor {
            return None;
        }
    }
    Some(
        cells
            .into_iter()
            .filter(|(column, _)| *column < cursor_column)
            .map(|(_, ch)| ch)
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

fn prepare_event_file(id: u64) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(std::env::temp_dir);
    for _ in 0..8 {
        let dir = base.join(format!(
            "repterm-{}-{:016x}",
            std::process::id(),
            event_dir_suffix()
        ));
        match create_private_dir(&dir) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                let _ = std::fs::remove_dir_all(&dir);
                return None;
            }
        }
        let path = dir.join(format!("tab-{id}.osc"));
        if create_private_event_file(&path).is_ok() {
            return Some(path);
        }
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    }
    None
}

fn event_dir_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let mut value = nanos ^ ((std::process::id() as u64) << 32);
    value ^= COUNTER
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    value ^= value << 13;
    value ^= value >> 7;
    value ^= value << 17;
    value
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(dir)
    }
}

fn create_private_event_file(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map(|_| ())
    }
}

fn remove_event_file(path: &Path) {
    let _ = std::fs::remove_file(path);
    if let Some(dir) = path.parent() {
        let _ = std::fs::remove_dir(dir);
    }
}

fn read_task_markers(pane: &mut Pane) -> Vec<CommandMarker> {
    let Some(path) = pane.event_path.as_deref() else {
        return Vec::new();
    };
    let markers = read_markers_at(path, &mut pane.event_offset, &mut pane.event_buffer);
    maybe_truncate_event_file(pane);
    markers
}

/// Bound the per-pane OSC event file: it is append-only and `read_markers_at`
/// only advances the offset, so without truncation it grows for the whole
/// pane/session lifetime when notifications are off but execute mode keeps
/// the hooks installed.
const EVENT_FILE_TRUNCATE_BYTES: u64 = 256 * 1024;

fn maybe_truncate_event_file(pane: &mut Pane) {
    if pane.event_offset < EVENT_FILE_TRUNCATE_BYTES {
        return;
    }
    let Some(path) = pane.event_path.as_deref() else {
        return;
    };
    // Only truncate when the file contains no unconsumed bytes, so a
    // concurrent shell append between the read and this check is kept.
    let len = std::fs::metadata(path).map(|metadata| metadata.len());
    if len.is_ok_and(|len| len <= pane.event_offset) {
        truncate_event_file(Some(path), &mut pane.event_offset, &mut pane.event_buffer);
    }
}

fn read_markers_at(path: &Path, offset: &mut u64, buffer: &mut MarkerBuffer) -> Vec<CommandMarker> {
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    if file.seek(SeekFrom::Start(*offset)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    *offset = (*offset).saturating_add(bytes.len() as u64);
    buffer.push(&bytes)
}

fn truncate_event_file(path: Option<&Path>, offset: &mut u64, buffer: &mut MarkerBuffer) {
    *offset = 0;
    *buffer = MarkerBuffer::default();
    let Some(path) = path else {
        return;
    };
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_len(0);
    }
}

/// Lines injected by the approved-exec wrapper are not user commands. The
/// wrapper's output is captured by the exec path instead, so these markers must
/// not open duplicate command blocks.
fn is_exec_wrapper_line(command: &str) -> bool {
    let command = command.trim();
    command.contains("__REPTERM_EXEC_BEGIN_")
        || command.contains("__REPTERM_EXEC_END_")
        || command.starts_with("__repterm_status=$?")
        || command.starts_with("builtin cd -- ")
        || command.starts_with("(exit ")
}

fn input_after_marker(
    last_input: Option<SystemTime>,
    marker_time: Option<SystemTime>,
    current: bool,
) -> bool {
    match (last_input, marker_time) {
        (Some(input), Some(written)) => input >= written,
        // If the marker time is unavailable, keep the conservative state.
        (Some(_), None) => current,
        (None, _) => false,
    }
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

pub fn select_pane_index(count: usize, current: usize, delta: isize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let current = current.min(count - 1);
    Some((current as isize + delta).rem_euclid(count as isize) as usize)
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
mod tests {
    use super::*;

    #[test]
    fn no_tabs_left_means_no_active_tab() {
        assert_eq!(select_active_after_removal(&[], 0, Some(0)), None);
    }

    #[test]
    fn history_input_is_disabled_in_tasks_and_full_screen_apps() {
        use alacritty_terminal::term::TermMode;
        assert!(history_input_allowed(false, TermMode::empty()));
        assert!(!history_input_allowed(true, TermMode::empty()));
        assert!(!history_input_allowed(false, TermMode::ALT_SCREEN));
    }

    #[test]
    fn history_command_filter_skips_setup_and_empty_markers() {
        assert!(is_history_command("git status"));
        assert!(is_history_command(" secret"));
        assert!(!is_history_command("   "));
        assert!(!is_history_command("REPTERM_EVENTS=/tmp/events"));
        assert!(!is_history_command("__repterm_preexec"));
        assert!(!is_history_command("printf __REPTERM_EXEC_BEGIN_"));
    }

    #[test]
    fn ghost_input_line_ignores_text_right_of_the_cursor() {
        let cells = vec![
            (0, 0, 'l', false),
            (0, 1, 's', false),
            (0, 2, ' ', false),
            (0, 20, 'm', false),
            (0, 21, 'a', false),
            (0, 22, 'i', false),
            (0, 23, 'n', false),
        ];
        assert_eq!(
            input_line_from_cells(0, 3, cells.clone(), true),
            Some("ls ".to_owned())
        );
        assert_eq!(
            input_line_from_cells(0, 3, cells, false),
            Some("ls ".to_owned())
        );
    }

    #[test]
    fn ghost_input_line_rejects_text_at_the_cursor() {
        let cells = vec![
            (0, 0, 'l', false),
            (0, 1, 's', false),
            (0, 2, ' ', false),
            (0, 3, '-', false),
            (0, 4, 'l', false),
        ];
        assert_eq!(input_line_from_cells(0, 3, cells.clone(), true), None);
        // Ctrl+R still sees the text before the cursor while the user edits.
        assert_eq!(
            input_line_from_cells(0, 3, cells, false),
            Some("ls ".to_owned())
        );
    }

    #[test]
    fn ghost_input_line_rejects_text_immediately_after_a_space_cursor() {
        // `git  status` with the cursor after the first space: the text after
        // the whitespace cell under the cursor is still mid-line editing.
        let cells = vec![
            (0, 0, 'g', false),
            (0, 1, 'i', false),
            (0, 2, 't', false),
            (0, 3, ' ', false),
            (0, 4, ' ', false),
            (0, 5, 's', false),
            (0, 6, 't', false),
        ];
        assert_eq!(input_line_from_cells(0, 4, cells, true), None);
    }

    #[test]
    fn ghost_input_line_preserves_wide_chars() {
        // '日' occupies two cells; the spacer cell must not become an extra space.
        let cells = vec![
            (0, 0, 'e', false),
            (0, 1, 'c', false),
            (0, 2, 'h', false),
            (0, 3, 'o', false),
            (0, 4, ' ', false),
            (0, 5, '日', false),
            (0, 6, ' ', true),
        ];
        assert_eq!(
            input_line_from_cells(0, 7, cells, true).as_deref(),
            Some("echo 日")
        );
    }

    #[test]
    fn input_line_ignores_other_rows() {
        let cells = vec![
            (0, 0, '$', false),
            (0, 1, ' ', false),
            (0, 2, 'l', false),
            (1, 0, 'g', false),
        ];
        assert_eq!(
            input_line_from_cells(0, 3, cells, true),
            Some("$ l".to_owned())
        );
    }

    #[test]
    fn restore_clamps_saved_tab_and_pane_indices() {
        assert_eq!(restored_active_tab(5, 3), Some(2));
        assert_eq!(restored_active_tab(0, 0), None);
        assert_eq!(restored_active_pane(9, 4), 3);
        assert_eq!(restored_active_pane(0, 0), 0);
        assert!(can_add_pane(MAX_PANES - 1));
        assert!(!can_add_pane(MAX_PANES));
    }

    #[test]
    fn restore_plan_keeps_saved_layout() {
        let cwd = std::env::temp_dir();
        let cwd_text = cwd.to_string_lossy().into_owned();
        let workspace = Workspace {
            tabs: vec![crate::persistence::TabSnapshot {
                cwd: Some(cwd_text.clone()),
                title: Some("backend".to_owned()),
                panes: vec![
                    crate::persistence::PaneSnapshot {
                        cwd: None,
                        title: Some("editor".to_owned()),
                        ..crate::persistence::PaneSnapshot::default()
                    },
                    crate::persistence::PaneSnapshot {
                        cwd: Some(cwd_text),
                        title: None,
                        ..crate::persistence::PaneSnapshot::default()
                    },
                ],
                split: SplitAxis::Horizontal,
                active_pane: 9,
            }],
            active_tab: 4,
        };

        let plan = restore_plan(&workspace);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].panes.len(), 2);
        assert_eq!(plan[0].panes[0].cwd.as_ref(), Some(&cwd));
        assert_eq!(plan[0].panes[0].title.as_deref(), Some("editor"));
        assert_eq!(plan[0].panes[1].cwd.as_ref(), Some(&cwd));
        assert_eq!(plan[0].active_pane, 1);
        assert_eq!(plan[0].split, SplitAxis::Horizontal);
        assert_eq!(
            restored_active_tab(workspace.active_tab, plan.len()),
            Some(0)
        );
    }

    #[test]
    fn failed_restore_keeps_the_existing_tabs() {
        let mut tabs = Tabs::new();
        tabs.entries.insert(
            7,
            Tab {
                panes: Vec::new(),
                active_pane: 0,
                split: SplitAxis::Vertical,
                broadcast: false,
                chat_open: false,
            },
        );
        tabs.active = Some(7);

        let workspace = Workspace {
            tabs: vec![crate::persistence::TabSnapshot {
                panes: vec![crate::persistence::PaneSnapshot {
                    cwd: None,
                    title: Some("restored".to_owned()),
                    ..crate::persistence::PaneSnapshot::default()
                }],
                ..crate::persistence::TabSnapshot::default()
            }],
            active_tab: 0,
        };
        let result = restore_transactional(&mut tabs, &workspace, false, |_, _, _| {
            Err("spawn failed".into())
        });

        assert!(result.is_err());
        assert_eq!(tabs.ids(), vec![7]);
        assert_eq!(tabs.active(), Some(7));
    }

    #[test]
    fn inactive_tab_keeps_current_selection() {
        assert_eq!(select_active_after_removal(&[0, 1], 0, Some(1)), Some(1));
    }

    #[test]
    fn removing_active_tab_selects_next() {
        assert_eq!(select_active_after_removal(&[1, 2], 0, Some(0)), Some(1));
    }

    #[test]
    fn removing_last_tab_selects_previous() {
        assert_eq!(select_active_after_removal(&[0, 1], 2, Some(2)), Some(1));
    }

    #[test]
    fn removing_middle_tab_selects_next() {
        assert_eq!(select_active_after_removal(&[0, 2], 1, Some(1)), Some(2));
    }

    #[test]
    fn relative_selection_moves_right() {
        assert_eq!(select_relative(&[0, 1, 2], Some(0), 1), Some(1));
    }

    #[test]
    fn relative_selection_moves_left() {
        assert_eq!(select_relative(&[0, 1, 2], Some(2), -1), Some(1));
    }

    #[test]
    fn relative_selection_wraps_right() {
        assert_eq!(select_relative(&[0, 1, 2], Some(2), 1), Some(0));
    }

    #[test]
    fn relative_selection_wraps_left() {
        assert_eq!(select_relative(&[0, 1, 2], Some(0), -1), Some(2));
    }

    #[test]
    fn relative_selection_without_tabs_returns_none() {
        assert_eq!(select_relative(&[], None, 1), None);
    }

    #[test]
    fn relative_selection_with_missing_current_starts_at_zero() {
        assert_eq!(select_relative(&[0, 1], Some(99), 1), Some(1));
    }

    #[test]
    fn pane_selection_wraps_in_both_directions() {
        assert_eq!(select_pane_index(3, 0, 1), Some(1));
        assert_eq!(select_pane_index(3, 0, -1), Some(2));
        assert_eq!(select_pane_index(3, 2, 1), Some(0));
        assert_eq!(select_pane_index(1, 0, 1), Some(0));
        assert_eq!(select_pane_index(0, 0, 1), None);
    }

    #[test]
    fn closing_a_pane_keeps_the_surviving_pane_active() {
        assert_eq!(active_pane_after_removal(2, 0, 2), 1);
        assert_eq!(active_pane_after_removal(1, 1, 2), 1);
        assert_eq!(active_pane_after_removal(0, 2, 2), 0);
        assert_eq!(active_pane_after_removal(2, 2, 2), 1);
        assert_eq!(active_pane_after_removal(0, 0, 0), 0);
    }

    #[test]
    fn split_stops_at_the_pane_limit() {
        assert!(can_add_pane(0));
        assert!(can_add_pane(MAX_PANES - 1));
        assert!(!can_add_pane(MAX_PANES));
    }

    #[test]
    fn closing_the_last_pane_removes_the_tab() {
        assert!(pane_close_removes_tab(1));
        assert!(!pane_close_removes_tab(2));
    }

    #[test]
    fn broadcast_toggles_only_the_active_tab() {
        let mut tabs = Tabs::new();
        tabs.entries.insert(
            7,
            Tab {
                panes: Vec::new(),
                active_pane: 0,
                split: SplitAxis::Vertical,
                broadcast: false,
                chat_open: false,
            },
        );
        tabs.active = Some(7);

        assert!(!tabs.broadcast_active());
        assert!(tabs.toggle_broadcast());
        assert!(tabs.broadcast_active());
        assert!(!tabs.toggle_broadcast());
    }

    #[test]
    fn chat_visibility_is_scoped_to_its_tab() {
        let tab = |chat_open| Tab {
            panes: Vec::new(),
            active_pane: 0,
            split: SplitAxis::Vertical,
            broadcast: false,
            chat_open,
        };
        let mut tabs = Tabs::new();
        tabs.entries.insert(1, tab(false));
        tabs.entries.insert(2, tab(false));
        tabs.active = Some(1);

        tabs.set_chat_open(true);
        assert!(tabs.chat_open());

        tabs.active = Some(2);
        assert!(!tabs.chat_open());

        tabs.set_chat_open(false);
        tabs.active = Some(1);
        assert!(tabs.chat_open());
    }

    #[test]
    fn only_the_title_of_the_visible_pane_is_visible() {
        assert!(pane_title_visible(true, 1, 1));
        assert!(!pane_title_visible(true, 0, 1));
        assert!(!pane_title_visible(false, 1, 1));
    }

    fn temp_event_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "repterm-test-{}-{}-{}",
            name,
            std::process::id(),
            event_dir_suffix()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("events.osc")
    }

    fn running_task(started: Instant, command: &str) -> RunningTask {
        RunningTask {
            started,
            command: command.to_owned(),
            from_chat: false,
        }
    }

    #[test]
    fn typing_after_the_finish_marker_keeps_the_prompt_invalid() {
        let marker = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
        let before = marker - Duration::from_secs(1);
        let after = marker + Duration::from_secs(1);
        // Input that happened during the command ends at a fresh prompt.
        assert!(!input_after_marker(Some(before), Some(marker), true));
        // Input at the new prompt must not be overwritten by exec.
        assert!(input_after_marker(Some(after), Some(marker), false));
        // Missing marker timing stays conservative.
        assert!(input_after_marker(Some(after), None, true));
        assert!(!input_after_marker(None, None, true));
    }

    #[test]
    fn threshold_and_badge_decisions_cover_focus_and_elapsed() {
        let start = Instant::now();
        let threshold = Some(Duration::from_secs(30));

        // Below the threshold never produces a notification or badge.
        assert_eq!(
            evaluate_finished_task(
                &running_task(start, "make"),
                1,
                1,
                Some(0),
                start + Duration::from_secs(29),
                threshold,
                false,
            ),
            None
        );

        // A background success notifies and gets a success badge.
        let (task, badge) = evaluate_finished_task(
            &running_task(start, "make"),
            1,
            2,
            Some(0),
            start + Duration::from_secs(30),
            threshold,
            false,
        )
        .unwrap();
        assert_eq!(badge, Some(TaskBadge::Success));
        assert_eq!(task.elapsed, Duration::from_secs(30));
        assert!(!task.focused);

        // A background failure gets the failure badge.
        let (_, badge) = evaluate_finished_task(
            &running_task(start, "false"),
            1,
            1,
            Some(1),
            start + Duration::from_secs(45),
            threshold,
            false,
        )
        .unwrap();
        assert_eq!(badge, Some(TaskBadge::Failure));

        // A focused failure notifies but does not add a badge; the badge is
        // reserved for background tabs.
        let (task, badge) = evaluate_finished_task(
            &running_task(start, "false"),
            1,
            1,
            Some(1),
            start + Duration::from_secs(45),
            threshold,
            true,
        )
        .unwrap();
        assert!(task.focused);
        assert_eq!(badge, None);

        // A focused success needs no attention.
        assert_eq!(
            evaluate_finished_task(
                &running_task(start, "make"),
                1,
                1,
                Some(0),
                start + Duration::from_secs(45),
                threshold,
                true,
            ),
            None
        );

        // `Never` disables notifications even for long background failures.
        assert_eq!(
            evaluate_finished_task(
                &running_task(start, "make"),
                1,
                1,
                Some(1),
                start + Duration::from_secs(120),
                None,
                false,
            ),
            None
        );
    }

    #[test]
    fn marker_reads_only_consume_new_bytes() {
        let path = temp_event_path("markers");
        std::fs::write(&path, b"\x1b]633;C;first\x07\x1b]633;D;0\x07").unwrap();
        let mut offset = 0;
        let mut buffer = MarkerBuffer::default();
        assert_eq!(
            read_markers_at(&path, &mut offset, &mut buffer),
            vec![
                CommandMarker::Started(Some("first".to_owned())),
                CommandMarker::Finished(Some(0)),
            ]
        );
        // A second poll at the same offset must not replay stale markers.
        assert!(read_markers_at(&path, &mut offset, &mut buffer).is_empty());

        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(b"\x1b]633;C;second\x07").unwrap();
        assert_eq!(
            read_markers_at(&path, &mut offset, &mut buffer),
            vec![CommandMarker::Started(Some("second".to_owned()))]
        );
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn disabling_notifications_truncates_stale_markers() {
        let path = temp_event_path("truncate");
        std::fs::write(&path, b"\x1b]633;C;old\x07\x1b]633;D;0\x07").unwrap();
        let mut offset = 0;
        let mut buffer = MarkerBuffer::default();

        truncate_event_file(Some(&path), &mut offset, &mut buffer);

        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
        assert_eq!(offset, 0);
        assert!(read_markers_at(&path, &mut offset, &mut buffer).is_empty());
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[cfg(unix)]
    #[test]
    fn event_directories_and_files_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let path = prepare_event_file(7).unwrap();
        let dir = path.parent().unwrap();
        let dir_mode = std::fs::metadata(dir).unwrap().permissions().mode() & 0o777;
        let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
        std::fs::remove_dir_all(dir).ok();
    }

    /// Builds renderable content by feeding text to a headless alacritty grid,
    /// mirroring what the PTY parser sees between marker polls.
    fn grid_content(text: &str) -> RenderableContent {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::test::TermSize;
        use alacritty_terminal::term::{Config, Term};
        use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

        let mut term = Term::new(Config::default(), &TermSize::new(40, 12), VoidListener);
        Processor::<StdSyncHandler>::new().advance(&mut term, text.as_bytes());
        RenderableContent {
            grid: term.grid().clone(),
            cursor: term.grid_mut().cursor_cell().clone(),
            ..RenderableContent::default()
        }
    }

    #[test]
    fn fast_command_block_captures_output_after_poll_race() {
        // The command and its output are already on screen when the marker is
        // polled, so the cursor sits on the next prompt rather than at the
        // start of the output.
        let content = grid_content(
            "user@host:~/repo$ printf 'one\\ntwo\\n'\r\none\r\ntwo\r\nuser@host:~/repo$ ",
        );
        let end = content.grid.cursor.point.line.0;
        let command = "printf 'one\\ntwo\\n'";
        let from = block_start_line(&content, command, end);
        let output = clean_block_output(collect_block_lines(&content, from, end), command);

        assert!(from <= end, "start {from} must not be past end {end}");
        assert!(from < end, "capture must include the command output");
        assert!(output.contains("one"));
        assert!(output.contains("two"));
        assert!(
            !output.contains("printf"),
            "echo leaked into output: {output:?}"
        );
    }

    #[test]
    fn next_command_bounds_the_previous_block() {
        // Both commands start and finish before the marker batch is polled. The
        // first block must stop before the second command's echo and output.
        let content = grid_content(concat!(
            "user@host:~/repo$ printf 'one\\n'\r\n",
            "one\r\n",
            "user@host:~/repo$ printf 'two\\n'\r\n",
            "two\r\n",
            "user@host:~/repo$ ",
        ));
        let cursor = content.grid.cursor.point.line.0;
        let first = "printf 'one\\n'";
        let second = "printf 'two\\n'";
        let from = block_start_line(&content, first, cursor);
        let (second_echo_start, _) = command_echo_lines(&content, second, cursor).unwrap();
        let end = block_end_line(&content, Some(second), cursor);
        let output = clean_block_output(collect_block_lines(&content, from, end), first);

        // The second command's echo row is excluded, so the previous block ends
        // one row before it rather than on it.
        assert_eq!(end, second_echo_start - 1);
        assert_eq!(output, "one");
        assert!(!output.contains("two"), "second output leaked: {output:?}");
        assert!(
            !output.contains(second),
            "second command echo leaked: {output:?}"
        );
    }

    #[test]
    fn wrapped_command_echo_is_matched_and_excluded() {
        // The prompt plus command exceed the 40-column test terminal, so the
        // echo wraps onto a second row.
        let command = "printf 'wrapped-command-output\\n'";
        let content = grid_content(&format!(
            "user@host:~/repo$ {command}\r\nwrapped-command-output\r\nuser@host:~/repo$ "
        ));
        let cursor = content.grid.cursor.point.line.0;
        let (echo_start, echo_end) =
            command_echo_lines(&content, command, cursor).expect("wrapped echo should match");
        let from = block_start_line(&content, command, cursor);
        let output = clean_block_output(collect_block_lines(&content, from, cursor), command);

        assert!(echo_end > echo_start, "command should wrap in the grid");
        assert_eq!(from, echo_end + 1);
        assert!(from < cursor, "capture must include the command output");
        assert!(
            output.contains("wrapped-command-output"),
            "missing output: {output:?}"
        );
        assert!(
            !output.contains("printf"),
            "wrapped echo leaked into output: {output:?}"
        );
    }

    #[test]
    fn prompt_like_output_is_kept_at_the_end() {
        let command = "printf '# comment\\n$ /bin/sh\\n'";
        let content = grid_content(&format!(
            "user@host:~/repo$ {command}\r\n# comment\r\n$ /bin/sh\r\nuser@host:~/repo$ "
        ));
        let cursor = content.grid.cursor.point.line.0;
        let from = block_start_line(&content, command, cursor);
        let output = clean_block_output(collect_block_lines(&content, from, cursor), command);

        assert!(output.contains("# comment"), "lost output: {output:?}");
        assert!(output.contains("$ /bin/sh"), "lost output: {output:?}");
        assert!(
            !output.contains("user@host"),
            "trailing prompt leaked: {output:?}"
        );
    }

    #[test]
    fn prompt_like_output_is_not_a_command_echo() {
        assert!(!echoed_command("100% done", "done"));
        assert!(!echoed_command("a > b", "b"));
        assert!(echoed_command("➜  repo cargo test", "cargo test"));
        assert!(echoed_command("user@host:~/repo$ cargo test", "cargo test"));
        assert!(echoed_command("user@host ~> cargo test", "cargo test"));
    }

    #[test]
    fn exec_wrapper_lines_do_not_create_command_blocks() {
        assert!(is_exec_wrapper_line(
            " builtin printf '\\n__REPTERM_EXEC_BEGIN_1__\\n'"
        ));
        assert!(is_exec_wrapper_line(" __repterm_status=$?"));
        assert!(is_exec_wrapper_line(
            " builtin printf '\\n__REPTERM_EXEC_END_1__:%s\\n' \"$__repterm_status\""
        ));
        assert!(is_exec_wrapper_line(" (exit \"$__repterm_status\")"));
        assert!(is_exec_wrapper_line(
            " builtin cd -- '/tmp/repo' && cargo test"
        ));
        assert!(!is_exec_wrapper_line("cargo test"));
        assert!(!is_exec_wrapper_line("echo done"));
    }

    #[test]
    fn repeated_command_binds_to_the_most_recent_echo() {
        let command = "printf 'x\\n'";
        let content = grid_content(&format!(
            "user@host:~/repo$ {command}\r\nx\r\nuser@host:~/repo$ {command}\r\nx\r\nuser@host:~/repo$ "
        ));
        let cursor = content.grid.cursor.point.line.0;
        let (echo_start, echo_end) =
            command_echo_lines(&content, command, cursor).expect("echo should match");
        // The first run's echo is on row 0 and its output on row 1, so the
        // second run's echo must be lower than that.
        assert!(echo_start > 1, "matched the older run at row {echo_start}");
        assert_eq!(echo_end, echo_start);
        let from = block_start_line(&content, command, cursor);
        let output = clean_block_output(collect_block_lines(&content, from, cursor), command);
        assert_eq!(from, echo_end + 1);
        assert_eq!(output, "x");
    }

    #[test]
    fn screen_scroll_delta_recovers_capped_scrollback_rotation() {
        let previous: Vec<u64> = (0..8).collect();
        // Two rows scrolled off the top and two new rows appeared at the bottom.
        let current: Vec<u64> = vec![2, 3, 4, 5, 6, 7, 8, 9];
        assert_eq!(screen_scroll_delta(&previous, &current), 2);
        // Unchanged content must not look like a scroll.
        assert_eq!(screen_scroll_delta(&previous, &previous), 0);
        // A redrawn row without scrolling also stays put.
        let mut redrawn = previous.clone();
        redrawn[7] = 99;
        assert_eq!(screen_scroll_delta(&previous, &redrawn), 0);
        // Reaching the scrollback cap can hide part of a scroll from the
        // history delta; the screen alignment recovers it.
        assert_eq!(block_scroll_delta(3, &previous, 4, &current), 2);
        assert_eq!(block_scroll_delta(3, &previous, 5, &current), 2);
    }
}
