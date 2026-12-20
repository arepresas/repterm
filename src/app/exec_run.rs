//! PTY-backed execution for the opt-in agent execute mode.

use super::App;
use crate::exec;
use crate::tabs::Tabs;
use crate::tools::{ToolCall, ToolOutcome};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Point};
use egui_term::{BackendCommand, RenderableContent};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_EXEC_BYTES: usize = 65_536;
const EXEC_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// Markers are matched across wrapped grid rows; a narrow pane can split one
/// marker over several lines.
const MARKER_WRAP_LINES: usize = 12;
/// Alternate-screen sequences used to keep the exec wrapper scaffolding out of
/// the user's scrollback. The leading CRLF moves the restored cursor to a
/// fresh line so the shell's next prompt lands cleanly above nothing.
const ALT_SCREEN_ENTER: &[u8] = b"\r\n\x1b[?1049h";
const ALT_SCREEN_LEAVE: &[u8] = b"\x1b[?1049l";

#[derive(Clone)]
pub struct ExecRun {
    pub call_id: String,
    pub pane_id: u64,
    /// The user-facing command, without the sandbox wrapper.
    pub command: String,
    /// The full command line written to the PTY, used to strip the echo from
    /// the captured output.
    pub echo_command: String,
    pub original_command: Option<String>,
    pub cwd: std::path::PathBuf,
    pub tag: String,
    pub prompt: String,
    pub started: Instant,
    pub from_tool_call: bool,
    pub(crate) capture: Arc<Mutex<ExecCapture>>,
    pub(crate) output_subscription: Option<u64>,
}

/// Command from an assistant code block waiting for the policy approval card.
#[derive(Clone)]
pub struct PendingExec {
    pub command: String,
    pub cwd: std::path::PathBuf,
    pub pane_id: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExecCapturePhase {
    Waiting,
    Capturing,
    Finished,
}

/// Bounded, streaming parser for the raw PTY bytes emitted between the exec
/// wrapper's begin and end markers. It never keeps more than
/// `MAX_EXEC_BYTES` of command output.
pub(crate) struct ExecCapture {
    begin_marker: Vec<u8>,
    end_marker: Vec<u8>,
    phase: ExecCapturePhase,
    pending: Vec<u8>,
    output: Vec<u8>,
    truncated: bool,
    exit_code: Option<i32>,
}

impl ExecCapture {
    pub(crate) fn new(tag: &str) -> Self {
        Self {
            begin_marker: format!("__REPTERM_EXEC_BEGIN_{tag}__").into_bytes(),
            end_marker: format!("__REPTERM_EXEC_END_{tag}__:").into_bytes(),
            phase: ExecCapturePhase::Waiting,
            pending: Vec::new(),
            output: Vec::new(),
            truncated: false,
            exit_code: None,
        }
    }

    pub(crate) fn feed(&mut self, bytes: &[u8]) {
        if self.phase == ExecCapturePhase::Finished || bytes.is_empty() {
            return;
        }
        match self.phase {
            ExecCapturePhase::Waiting => {
                self.pending.extend_from_slice(bytes);
                if let Some(end) = find_capture_begin(&self.pending, &self.begin_marker) {
                    let remainder = self.pending.split_off(end);
                    self.pending = remainder;
                    self.phase = ExecCapturePhase::Capturing;
                    self.capture_pending();
                } else {
                    let keep = self.begin_marker.len() + 4;
                    if self.pending.len() > keep {
                        let drain = self.pending.len() - keep;
                        self.pending.drain(..drain);
                    }
                }
            }
            ExecCapturePhase::Capturing => {
                self.pending.extend_from_slice(bytes);
                self.capture_pending();
            }
            ExecCapturePhase::Finished => {}
        }
    }

    fn capture_pending(&mut self) {
        if let Some((start, code)) = find_capture_end(&self.pending, &self.end_marker) {
            let chunk = self.pending[..start].to_vec();
            self.pending.clear();
            self.push_output(&chunk);
            self.exit_code = Some(code);
            self.phase = ExecCapturePhase::Finished;
            return;
        }
        let keep = self.end_marker.len() + 16;
        if self.pending.len() > keep {
            let drain = self.pending.len() - keep;
            let chunk: Vec<u8> = self.pending.drain(..drain).collect();
            self.push_output(&chunk);
        }
    }

    fn push_output(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if self.output.len() >= MAX_EXEC_BYTES {
            self.truncated = true;
            return;
        }
        let room = MAX_EXEC_BYTES - self.output.len();
        let take = room.min(bytes.len());
        self.output.extend_from_slice(&bytes[..take]);
        if take < bytes.len() {
            self.truncated = true;
        }
    }

    pub(crate) fn finished_result(&self) -> Option<(String, i32)> {
        let code = self.exit_code?;
        Some((self.finish_output(), code))
    }

    fn finish_output(&self) -> String {
        let raw = String::from_utf8_lossy(&self.output);
        let sanitized = crate::manpages::sanitize_terminal_text(&raw);
        let normalized = sanitized
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n");
        let mut output = normalized.trim_matches('\n').to_owned();
        if self.truncated || output.len() > MAX_EXEC_BYTES {
            let mut end = output.len().min(MAX_EXEC_BYTES);
            while !output.is_char_boundary(end) {
                end -= 1;
            }
            output.truncate(end);
            output.push_str("\n[output truncated]");
        }
        output
    }
}

fn find_capture_begin(pending: &[u8], marker: &[u8]) -> Option<usize> {
    if pending.len() < marker.len() + 2 {
        return None;
    }
    for start in 1..=pending.len().saturating_sub(marker.len()) {
        if pending[start - 1] != b'\n' || !pending[start..].starts_with(marker) {
            continue;
        }
        let mut after = start + marker.len();
        if pending.get(after) == Some(&b'\r') {
            after += 1;
        }
        if pending.get(after) == Some(&b'\n') {
            return Some(after + 1);
        }
    }
    None
}

fn find_capture_end(pending: &[u8], marker: &[u8]) -> Option<(usize, i32)> {
    if pending.len() < marker.len() + 4 {
        return None;
    }
    for start in 1..=pending.len().saturating_sub(marker.len()) {
        if pending[start - 1] != b'\n' || !pending[start..].starts_with(marker) {
            continue;
        }
        let digits_start = start + marker.len();
        let mut digits_end = digits_start;
        while digits_end < pending.len()
            && digits_end - digits_start < 12
            && pending[digits_end].is_ascii_digit()
        {
            digits_end += 1;
        }
        if digits_end == digits_start {
            continue;
        }
        let mut after = digits_end;
        if pending.get(after) == Some(&b'\r') {
            after += 1;
        }
        if pending.get(after) != Some(&b'\n') {
            continue;
        }
        let digits = std::str::from_utf8(&pending[digits_start..digits_end]).ok()?;
        let code = digits.parse::<i32>().ok()?;
        return Some((start, code));
    }
    None
}

fn shell_quote_text(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn exec_wrapper_script(tag: &str, cwd: &Path, wrapped: &str) -> String {
    let begin = format!("__REPTERM_EXEC_BEGIN_{tag}__");
    let end = format!("__REPTERM_EXEC_END_{tag}__");
    // The whole wrapper is one shell input line so Ctrl+C aborts it as a unit
    // instead of leaving queued wrapper lines to run on the restored screen.
    // `eval` keeps the approved command as data while preserving compound
    // commands and `cd` in the interactive shell. Output stays on the PTY so
    // the alternate screen shows live progress and interactive prompts keep
    // their terminal; the output tap captures a bounded copy for chat.
    let command = shell_quote_text(wrapped);
    let cwd = super::shell_quote(cwd);
    format!(
        " builtin printf '\\n{begin}\\n'; builtin cd -- {cwd} && eval {command}; __repterm_status=$?; builtin printf '\\n{end}:%s\\n' \"$__repterm_status\"; builtin printf '\\033[?1049l'; (exit \"$__repterm_status\")\n"
    )
}

fn validate_exec_target(tabs: &mut Tabs, pane_id: u64) -> Result<String, String> {
    if !tabs.has_pane(pane_id) {
        return Err("No active pane to run the command".to_owned());
    }
    if !tabs.pane_running(pane_id) {
        return Err("The shell process has exited; open a new tab".to_owned());
    }
    let shell = tabs
        .pane_shell(pane_id)
        .ok_or_else(|| "No active pane to run the command".to_owned())?
        .to_owned();
    if !crate::shell::supports_exec_wrapper(&shell) {
        return Err("Agent execute mode requires bash or zsh with prompt hooks".to_owned());
    }
    if !tabs.pane_at_prompt(pane_id) {
        return Err(
            "The shell is busy, has a partly typed command, or was opened before execute mode; open a new tab and wait for an empty prompt"
                .to_owned(),
        );
    }
    Ok(shell)
}

fn exec_capture_result(run: &ExecRun) -> Option<(String, i32)> {
    run.capture
        .lock()
        .ok()
        .and_then(|capture| capture.finished_result())
}

impl App {
    pub(super) fn start_exec(
        &mut self,
        tab_id: u64,
        call: &ToolCall,
        command: &str,
        pane_id: u64,
        cwd: &std::path::Path,
    ) -> Result<ExecRun, String> {
        let shell = validate_exec_target(&mut self.tabs, pane_id)?;
        if self.tabs.tab_for_pane(pane_id) != Some(tab_id) {
            return Err("The active tab changed; request the command again".to_owned());
        }
        let tab_active_pane = self
            .tabs
            .tab(tab_id)
            .and_then(|tab| tab.panes.get(tab.active_pane))
            .map(|pane| pane.backend.id);
        if tab_active_pane != Some(pane_id) {
            return Err("The active pane changed; request the command again".to_owned());
        }
        // The OSC title is advisory and can lag behind `cd` or be spoofed.
        // `cwd` and `shell_cwd` both come from that title, so this check is
        // only a best-effort guard; the wrapper re-enters the approved
        // directory, so the command runs in the directory shown on the card.
        let shell_cwd = self
            .tabs
            .pane_title(pane_id)
            .and_then(|title| {
                super::titles::pane_cwd_from_title(title, std::env::var("HOME").ok().as_deref())
            })
            .ok_or_else(|| "Unknown shell directory; request the command again".to_owned())?;
        let shell_cwd = std::fs::canonicalize(&shell_cwd).unwrap_or(shell_cwd);
        if shell_cwd != cwd {
            return Err("The shell directory changed; request the command again".to_owned());
        }
        // A required sandbox is applied to the exact command line that will
        // run, before it is written to the PTY. When Bubblewrap is unavailable
        // or the workspace cannot be sandboxed, this returns an error, so the
        // command is never run unsandboxed.
        let wrapped = self
            .sandbox_config()
            .wrap(command, cwd, &shell)
            .map_err(|err| format!("Sandbox error: {err}"))?;
        let prompt = self.tabs.pane_prompt(pane_id).unwrap_or_default();
        let tag = exec::unique_tag();
        // Force the approved directory in-band: even a stale or spoofed
        // title cannot move the command elsewhere. The wrapper runs on the
        // alternate screen so its scaffolding never enters the user's
        // scrollback; command output stays on the PTY for live display and
        // interactive input. A bounded output subscription captures the raw
        // stream for chat recovery. Every injected line starts with a space so
        // HIST_IGNORE_SPACE keeps it out of the shell history as a fallback.
        let cd_prefix = format!("builtin cd -- {} && ", super::shell_quote(cwd));
        let script = exec_wrapper_script(&tag, cwd, &wrapped);
        // Clear the readline buffer before writing. The prompt check above
        // should already have refused a partial line, but this guarantees a
        // missed check cannot turn the user's pending keystrokes into a command.
        let script = format!("\u{1}\u{b} {script}");
        let capture = Arc::new(Mutex::new(ExecCapture::new(&tag)));
        let sink_capture = Arc::clone(&capture);
        let sink = Arc::new(move |bytes: &[u8]| {
            if let Ok(mut capture) = sink_capture.lock() {
                capture.feed(bytes);
            }
        });
        let Some(pane) = self.tabs.pane_mut(pane_id) else {
            return Err("No active pane to run the command".to_owned());
        };
        let output_subscription = pane.backend.subscribe_output_sink(sink);
        pane.backend.inject_output(ALT_SCREEN_ENTER);
        pane.backend
            .process_command(BackendCommand::Write(script.into_bytes()));
        self.tabs.start_chat_task(pane_id, command.to_owned());
        Ok(ExecRun {
            call_id: call.id.clone(),
            pane_id,
            command: command.to_owned(),
            echo_command: format!("{cd_prefix}{wrapped}"),
            original_command: None,
            cwd: cwd.to_path_buf(),
            tag,
            prompt,
            started: Instant::now(),
            from_tool_call: true,
            capture,
            output_subscription: Some(output_subscription),
        })
    }

    /// Starts a command approved from an assistant code block. It goes through
    /// the same prompt/cwd/pane validation as a tool call so the card cannot
    /// outlive a tab change and run somewhere else.
    pub(super) fn start_code_block_exec(
        &mut self,
        pending: PendingExec,
        decision: exec::ExecDecision,
        ctx: &egui::Context,
    ) -> Result<(), String> {
        let original = pending.command.clone();
        let command = if decision == exec::ExecDecision::Allow {
            format!("command {}", pending.command)
        } else {
            pending.command.clone()
        };
        let pending = PendingExec { command, ..pending };
        let Some(tab_id) = self.tabs.active() else {
            return Err("The active tab changed; request the command again".to_owned());
        };
        if !self.settings.agent_exec {
            return Err("Agent execute mode is disabled".to_owned());
        }
        if self.chat_for_tab(tab_id).running_exec.is_some() {
            return Err("An agent command is already running".to_owned());
        }
        if self.tabs.tab_for_pane(pending.pane_id) != self.tabs.active() {
            return Err("The active tab changed; request the command again".to_owned());
        }
        if self.tabs.active_pane_id() != Some(pending.pane_id) {
            return Err("The active pane changed; request the command again".to_owned());
        }
        let call = ToolCall {
            id: format!("code-block-{}", exec::unique_tag()),
            name: "exec".to_owned(),
            arguments: serde_json::json!({
                "cmd": &pending.command,
                "reason": "code block",
            })
            .to_string(),
        };
        let mut run = self.start_exec(
            tab_id,
            &call,
            &pending.command,
            pending.pane_id,
            &pending.cwd,
        )?;
        run.from_tool_call = false;
        run.original_command = Some(original.clone());
        let policy = exec::ExecPolicy::from_config(&self.settings.exec_allowlist);
        exec::audit(&original, &run.cwd, decision, policy.risk(&original));
        {
            let chat = self.chat_for_tab_mut(tab_id);
            chat.running_exec = Some(run);
            chat.note_activity(std::time::Instant::now());
        }
        ctx.request_repaint();
        Ok(())
    }

    pub(super) fn poll_exec(&mut self, ctx: &egui::Context) {
        for tab_id in self.tabs.ids() {
            self.poll_exec_for_tab(tab_id, ctx);
        }
    }

    fn poll_exec_for_tab(&mut self, tab_id: u64, ctx: &egui::Context) {
        let Some(run) = self
            .chats
            .get(tab_id)
            .and_then(|chat| chat.running_exec.clone())
        else {
            self.poll_pending_advance_for_tab(tab_id, ctx);
            return;
        };
        let elapsed = run.started.elapsed();
        if let Some((output, code)) = exec_capture_result(&run) {
            self.finish_exec(
                tab_id,
                run,
                format!("<exec-output>\n{output}\n</exec-output>\nexit code: {code}"),
                ctx,
            );
            return;
        }
        if !self.tabs.pane_running(run.pane_id) {
            return self.finish_exec(
                tab_id,
                run,
                "The shell process exited before the command finished.".to_owned(),
                ctx,
            );
        }
        if elapsed >= EXEC_TIMEOUT {
            self.abort_exec_run(&run);
            self.finish_exec(
                tab_id,
                run,
                "Command timed out and was interrupted.".to_owned(),
                ctx,
            );
            return;
        }
        // Fallback for output the tap could not observe: recover the markers
        // from the grid as the previous implementation did.
        let lines = self.tabs.pane_mut(run.pane_id).map(|pane| {
            let content = pane.backend.sync();
            collect_terminal_lines(content)
        });
        let Some(lines) = lines else {
            self.finish_exec(
                tab_id,
                run,
                "The terminal pane closed before the command finished.".to_owned(),
                ctx,
            );
            return;
        };
        match poll_state(&lines, &run.tag, &run.prompt, &run.echo_command, elapsed) {
            ExecPoll::Finished { output, code } => {
                let code = code
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "unknown".to_owned());
                self.finish_exec(
                    tab_id,
                    run,
                    format!("<exec-output>\n{output}\n</exec-output>\nexit code: {code}"),
                    ctx,
                );
            }
            ExecPoll::Timeout => {
                self.abort_exec_run(&run);
                self.finish_exec(
                    tab_id,
                    run,
                    "Command timed out and was interrupted.".to_owned(),
                    ctx,
                );
            }
            ExecPoll::Pending => schedule_exec_repaint(ctx, elapsed),
        }
    }

    /// Interrupts a running agent command, restores the user's screen even if
    /// the shell never reached the wrapper's cleanup line, and stops its
    /// bounded output capture.
    pub(super) fn abort_exec_run(&mut self, run: &ExecRun) {
        if let Some(pane) = self.tabs.pane_mut(run.pane_id) {
            if let Some(id) = run.output_subscription {
                pane.backend.unsubscribe_output_sink(id);
            }
            pane.backend.process_command(BackendCommand::Write(vec![3]));
            pane.backend.inject_output(ALT_SCREEN_LEAVE);
        }
    }

    fn finish_exec(&mut self, tab_id: u64, run: ExecRun, content: String, ctx: &egui::Context) {
        self.chat_for_tab_mut(tab_id).running_exec = None;
        if let Some(pane) = self.tabs.pane_mut(run.pane_id) {
            if let Some(id) = run.output_subscription {
                pane.backend.unsubscribe_output_sink(id);
            }
            pane.backend.inject_output(ALT_SCREEN_LEAVE);
        }
        self.chat_for_tab_mut(tab_id)
            .note_activity(std::time::Instant::now());
        if run.from_tool_call {
            if let Some(turn) = self.chat_for_tab_mut(tab_id).turn.as_mut() {
                turn.outcomes.push(ToolOutcome {
                    call_id: run.call_id,
                    content,
                    changed_path: None,
                });
            }
        }
        if !run.from_tool_call {
            ctx.request_repaint();
            return;
        }
        // The end marker's own command still has to finish and print a prompt.
        // Advancing now would race the shell hooks and drop the next exec with
        // "The shell is busy", so wait until the pane is idle again.
        if self.tabs.has_pane(run.pane_id) && !self.tabs.pane_at_prompt(run.pane_id) {
            let chat = self.chat_for_tab_mut(tab_id);
            chat.pending_advance = true;
            chat.pending_advance_since = Some(std::time::Instant::now());
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        self.advance_tools_for_tab(tab_id, ctx);
    }

    fn poll_pending_advance_for_tab(&mut self, tab_id: u64, ctx: &egui::Context) {
        if !self.chat_for_tab(tab_id).pending_advance {
            return;
        }
        let pane_id = self
            .chat_for_tab(tab_id)
            .turn
            .as_ref()
            .map(|turn| turn.pane_id);
        let ready = match pane_id {
            Some(pane_id) => !self.tabs.has_pane(pane_id) || self.tabs.pane_at_prompt(pane_id),
            None => true,
        };
        const PENDING_ADVANCE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
        let expired = self
            .chat_for_tab(tab_id)
            .pending_advance_since
            .is_some_and(|since| since.elapsed() >= PENDING_ADVANCE_TIMEOUT);
        if expired {
            {
                let chat = self.chat_for_tab_mut(tab_id);
                chat.pending_advance = false;
                chat.pending_advance_since = None;
            }
            if let Some(mut turn) = self.chat_for_tab_mut(tab_id).turn.take() {
                let max_rounds = self.settings.max_tool_rounds();
                // Push first so the assistant tool_calls message never lacks
                // tool results, then enforce the round cap like advance_tools.
                {
                    let chat = self.chat_for_tab_mut(tab_id);
                    super::tools_turn::push_tool_results(
                        chat,
                        &turn,
                        "Terminal did not return to a prompt.",
                    );
                    if turn.round >= max_rounds {
                        chat.messages
                            .push(crate::llm::ChatMessage::assistant(format!(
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
                }
                self.spawn_chat_request_for_tab(tab_id, ctx);
            } else {
                self.chat_for_tab_mut(tab_id).error =
                    Some("Terminal did not return to a prompt.".to_owned());
            }
            return;
        }
        if ready {
            let chat = self.chat_for_tab_mut(tab_id);
            chat.pending_advance = false;
            chat.pending_advance_since = None;
            self.advance_tools_for_tab(tab_id, ctx);
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

fn schedule_exec_repaint(ctx: &egui::Context, elapsed: Duration) {
    let wait = if elapsed < Duration::from_secs(2) {
        Duration::from_millis(100)
    } else if elapsed < Duration::from_secs(30) {
        Duration::from_millis(250)
    } else {
        Duration::from_secs(1)
    };
    ctx.request_repaint_after(wait);
}

enum ExecPoll {
    Finished { output: String, code: Option<i32> },
    Timeout,
    Pending,
}

fn poll_state(
    lines: &[String],
    tag: &str,
    prompt: &str,
    command: &str,
    elapsed: Duration,
) -> ExecPoll {
    if let Some((output, code)) = extract_exec_output(lines, tag, prompt, command) {
        ExecPoll::Finished { output, code }
    } else if elapsed >= EXEC_TIMEOUT {
        ExecPoll::Timeout
    } else {
        ExecPoll::Pending
    }
}

fn collect_terminal_lines(content: &RenderableContent) -> Vec<String> {
    let mut lines: BTreeMap<i32, Vec<char>> = BTreeMap::new();
    let start = Point::new(content.grid.topmost_line(), Column(0));
    for indexed in content.grid.iter_from(start) {
        lines
            .entry(indexed.point.line.0)
            .or_default()
            .push(indexed.c);
    }
    lines
        .into_values()
        .map(|chars| chars.into_iter().collect::<String>().trim_end().to_owned())
        .collect()
}

/// Finds the output between this execution's begin and end markers. If the
/// begin marker scrolled out of the retained grid, the last lines before the
/// end marker are returned instead of waiting forever.
pub(super) fn extract_exec_output(
    lines: &[String],
    tag: &str,
    prompt: &str,
    command: &str,
) -> Option<(String, Option<i32>)> {
    let begin = format!("__REPTERM_EXEC_BEGIN_{tag}__");
    let end = format!("__REPTERM_EXEC_END_{tag}__:");
    let (end_index, code) = find_end_marker(lines, &end)?;
    let start_index = (0..end_index)
        .rev()
        .find(|&index| marker_starts_at(lines, index, &begin));
    let from = start_index
        .map(|index| index + marker_line_count(lines, index, &begin))
        .unwrap_or_else(|| end_index.saturating_sub(20));
    // Some shells echo the wrapper source around the markers, with the prompt
    // prefix in front. Drop those echoes, and the echoed command itself, so
    // prompt/user/host text never reaches the model as command output.
    let begin_echo = format!("printf '\\n{begin}\\n'");
    let end_echo = format!("builtin printf '\\n{end}%s\\n' \"$__repterm_status\"");
    let mut output_lines: Vec<String> = lines[from.min(end_index)..end_index]
        .iter()
        .filter(|line| !line.trim().ends_with(&begin_echo))
        .cloned()
        .collect();
    remove_trailing_wrapper(&mut output_lines, &end_echo);
    output_lines.retain(|line| !line.trim_end().ends_with("__repterm_status=$?"));
    if start_index.is_some() {
        remove_command_echo(&mut output_lines, prompt, command.trim());
    }
    if start_index.is_none() {
        output_lines.insert(
            0,
            "[output truncated: begin marker lost, showing recent lines]".to_owned(),
        );
    }
    let output = output_lines.join("\n").trim_matches('\n').to_owned();
    Some((truncate_exec_output(output), code))
}

/// Marker matching starts at the beginning of a grid row, but a narrow pane
/// may wrap the marker over several rows. Join consecutive rows until the whole
/// token is available before deciding.
fn marker_starts_at(lines: &[String], index: usize, marker: &str) -> bool {
    let mut joined = String::new();
    for line in lines[index..].iter().take(MARKER_WRAP_LINES) {
        joined.push_str(line);
        if joined.len() >= marker.len() {
            return joined.starts_with(marker);
        }
    }
    joined.starts_with(marker)
}

fn marker_line_count(lines: &[String], index: usize, marker: &str) -> usize {
    let mut seen = 0;
    for (offset, line) in lines[index..].iter().take(MARKER_WRAP_LINES).enumerate() {
        seen += line.len();
        if seen >= marker.len() {
            return offset + 1;
        }
    }
    1
}

/// The actual end marker is followed by the numeric exit status. The echoed
/// `printf` source contains the same token but is followed by `%s`, so requiring
/// digits keeps a wrapped wrapper line from being mistaken for the marker.
fn find_end_marker(lines: &[String], marker: &str) -> Option<(usize, Option<i32>)> {
    for index in 0..lines.len() {
        if !marker_starts_at(lines, index, marker) {
            continue;
        }
        let rows = marker_line_count(lines, index, marker);
        let mut joined = String::new();
        for line in lines[index..].iter().take(rows) {
            joined.push_str(line);
        }
        // The exit status can wrap to the next row when the marker ends
        // exactly at the pane edge.
        if joined.len() == marker.len() && index + rows < lines.len() {
            joined.push_str(&lines[index + rows]);
        }
        let rest = &joined[marker.len()..];
        let digits: String = rest
            .chars()
            .take_while(|ch| ch.is_ascii_digit())
            .take(3)
            .collect();
        if let Ok(code) = digits.parse::<i32>() {
            return Some((index, Some(code)));
        }
    }
    None
}

/// The shell echoes the end wrapper immediately before the marker, possibly
/// split over several rows. Walk backwards until the joined rows end with the
/// wrapper source, then drop that span.
fn remove_trailing_wrapper(lines: &mut Vec<String>, wrapper: &str) {
    let mut joined = String::new();
    for index in (0..lines.len()).rev() {
        joined.insert_str(0, lines[index].trim_end());
        if joined.ends_with(wrapper) {
            lines.truncate(index);
            return;
        }
        if joined.len() > wrapper.len() + 2048 {
            return;
        }
    }
}

/// The command itself is echoed right after the begin marker, with the prompt
/// prefix and the leading history space. Remove every grid row it occupies so a
/// long command wrapped in a narrow pane does not leak into the output.
fn remove_command_echo(lines: &mut Vec<String>, prompt: &str, command: &str) {
    if command.is_empty() {
        return;
    }
    let Some(first) = lines.first() else {
        return;
    };
    let looks_like_start = |text: &str| {
        let text = text.trim();
        !text.is_empty()
            && (text.contains(command) || command.starts_with(text) || text.starts_with(command))
    };
    let matches_first = if prompt.is_empty() {
        looks_like_start(first)
    } else {
        first.strip_prefix(prompt).is_some_and(looks_like_start)
    };
    if !matches_first {
        return;
    }
    // Rows are right-trimmed, so a soft wrap on a space loses that space.
    // Match the non-whitespace payload rather than relying on byte length.
    let expected: String = command.chars().filter(|ch| !ch.is_whitespace()).collect();
    let mut echoed = String::new();
    let mut count = 0;
    for (index, line) in lines.iter().enumerate() {
        let text = if index == 0 {
            line.strip_prefix(prompt).unwrap_or(line)
        } else {
            line.as_str()
        };
        echoed.extend(text.chars().filter(|ch| !ch.is_whitespace()));
        count += 1;
        if echoed.starts_with(&expected) || echoed.len() >= expected.len() {
            break;
        }
    }
    lines.drain(..count);
}

fn truncate_exec_output(mut output: String) -> String {
    if output.len() <= MAX_EXEC_BYTES {
        return output;
    }
    let mut end = MAX_EXEC_BYTES;
    while !output.is_char_boundary(end) {
        end -= 1;
    }
    output.truncate(end);
    output.push_str("\n[output truncated]");
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finished_lines() -> Vec<String> {
        vec![
            "__REPTERM_EXEC_BEGIN_n__".to_owned(),
            "running 1 test".to_owned(),
            "__REPTERM_EXEC_END_n__:0".to_owned(),
            "$ ".to_owned(),
        ]
    }

    #[test]
    fn wrapper_script_is_one_shell_line_and_sanitizes_quoting() {
        let script = exec_wrapper_script("n", Path::new("/repo"), "printf 'hi'");
        assert_eq!(script.lines().count(), 1);
        assert!(script.contains("eval 'printf '\\''hi'\\'''"));
        assert!(script.contains("builtin cd -- '/repo'"));
        assert!(script.contains("\\033[?1049l"));
        assert!(script.contains("__REPTERM_EXEC_END_n__"));
        assert!(!script.contains(">|"));
        assert!(!script.contains("repterm-exec-"));
        assert!(!script.contains("/tmp/out"));
        assert!(!script.contains("/tmp/status"));
        assert_eq!(shell_quote_text("a'b"), "'a'\\''b'");
        assert_eq!(shell_quote_text("plain"), "'plain'");
    }

    #[test]
    fn capture_ignores_echo_and_sanitizes_between_markers() {
        let mut capture = ExecCapture::new("n");
        capture.feed(
            b"user@host$  builtin printf '\\n__REPTERM_EXEC_BEGIN_n__\\n'; builtin printf '\\033[?1049l'\r\n",
        );
        assert_eq!(capture.finished_result(), None);
        capture.feed(b"\r\n__REPTERM_EXEC_BEGIN_n__\r\n");
        capture.feed(b"\x1b[31mred\x1b[0m\r\nline two  \r\n");
        assert_eq!(capture.finished_result(), None);
        capture.feed(b"\r\n__REPTERM_EXEC_END_n__:7\r\nprompt$ ");
        assert_eq!(
            capture.finished_result(),
            Some(("red\nline two".to_owned(), 7))
        );
    }

    #[test]
    fn capture_handles_markers_split_across_reads() {
        let mut capture = ExecCapture::new("n");
        capture.feed(b"\n__REPTERM_EXEC_BEGIN_n__");
        capture.feed(b"\r\nhel");
        capture.feed(b"lo\n__REPTERM_EXEC_END_n__:1");
        assert_eq!(capture.finished_result(), None);
        capture.feed(b"2\r\n");
        assert_eq!(capture.finished_result(), Some(("hello".to_owned(), 12)));
    }

    #[test]
    fn capture_bounds_output_and_marks_truncation() {
        let mut capture = ExecCapture::new("t");
        capture.feed(b"\n__REPTERM_EXEC_BEGIN_t__\n");
        capture.feed(&vec![b'x'; MAX_EXEC_BYTES + 4096]);
        capture.feed(b"\n__REPTERM_EXEC_END_t__:0\n");
        let (output, code) = capture.finished_result().unwrap();
        assert_eq!(code, 0);
        assert!(output.ends_with("\n[output truncated]"));
        assert!(output.len() <= MAX_EXEC_BYTES + "\n[output truncated]".len());
    }

    #[test]
    fn start_fails_without_a_live_pane() {
        let mut tabs = Tabs::new();
        assert_eq!(
            validate_exec_target(&mut tabs, 42),
            Err("No active pane to run the command".to_owned())
        );
    }

    #[test]
    fn poll_reports_completion_pending_and_timeout() {
        assert!(matches!(
            poll_state(&finished_lines(), "n", "$ ", "cargo test", Duration::ZERO),
            ExecPoll::Finished { code: Some(0), .. }
        ));
        assert!(matches!(
            poll_state(
                &[],
                "n",
                "$ ",
                "cargo test",
                EXEC_TIMEOUT - Duration::from_secs(1)
            ),
            ExecPoll::Pending
        ));
        assert!(matches!(
            poll_state(&[], "n", "$ ", "cargo test", EXEC_TIMEOUT),
            ExecPoll::Timeout
        ));
    }

    #[test]
    fn extraction_ignores_wrapper_echoes_after_the_begin_marker() {
        let lines = vec![
            "__REPTERM_EXEC_BEGIN_n__".to_owned(),
            " builtin printf '\\n__REPTERM_EXEC_BEGIN_n__\\n'".to_owned(),
            "running 1 test".to_owned(),
            "__repterm_status=$?".to_owned(),
            "user@host:~/repo$  __repterm_status=$?".to_owned(),
            "printf builtin printf '\\n__REPTERM_EXEC_END_n__:%s\\n' \"$__repterm_status\""
                .to_owned(),
            "__REPTERM_EXEC_END_n__:0".to_owned(),
        ];
        let (output, code) = extract_exec_output(&lines, "n", "$ ", "cargo test").unwrap();
        assert_eq!(code, Some(0));
        assert!(output.contains("running 1 test"));
        assert!(!output.contains("__REPTERM_EXEC"));
        assert!(!output.contains("printf"));
        assert!(!output.contains("user@host"));
    }

    #[test]
    fn extraction_strips_prompt_prefixed_command_and_wrapper_echoes() {
        let lines = vec![
            "__REPTERM_EXEC_BEGIN_n__".to_owned(),
            "$  cargo test".to_owned(),
            "running 1 test".to_owned(),
            "user@host:~/repo$ builtin printf '\\n__REPTERM_EXEC_END_n__:%s\\n' \"$__repterm_status\""
                .to_owned(),
            "__REPTERM_EXEC_END_n__:0".to_owned(),
            "user@host:~/repo$ ".to_owned(),
        ];
        let (output, code) = extract_exec_output(&lines, "n", "$ ", "cargo test").unwrap();
        assert_eq!(code, Some(0));
        assert_eq!(output, "running 1 test");
    }

    #[test]
    fn extraction_removes_a_command_echo_wrapped_by_a_narrow_pane() {
        let lines = vec![
            "__REPTERM_EXEC_BEGIN_n__".to_owned(),
            "$  cargo".to_owned(),
            " test".to_owned(),
            "running 1 test".to_owned(),
            "__REPTERM_EXEC_END_n__:0".to_owned(),
        ];
        let (output, code) = extract_exec_output(&lines, "n", "$ ", "cargo test").unwrap();
        assert_eq!(code, Some(0));
        assert_eq!(output, "running 1 test");
    }

    #[test]
    fn extraction_removes_a_wrapped_echo_that_differs_from_the_user_command() {
        let echo = "builtin cd -- '/repo' && '/usr/bin/bwrap' '--new-session' 'cargo test'";
        let lines = vec![
            "__REPTERM_EXEC_BEGIN_n__".to_owned(),
            "$  builtin cd -- '/repo' && '/usr/bin/bwrap'".to_owned(),
            " '--new-session' 'cargo test'".to_owned(),
            "running 1 test".to_owned(),
            "__REPTERM_EXEC_END_n__:0".to_owned(),
        ];
        let (output, code) = extract_exec_output(&lines, "n", "$ ", echo).unwrap();
        assert_eq!(code, Some(0));
        assert_eq!(output, "running 1 test");
    }

    #[test]
    fn extraction_removes_wrapped_echo_when_a_trailing_space_was_trimmed() {
        let echo = "builtin cd -- '/repo' && '/usr/bin/bwrap' '--new-session' 'cargo test'";
        let lines = vec![
            "__REPTERM_EXEC_BEGIN_n__".to_owned(),
            "$  builtin cd -- '/repo' && '/usr/bin/bwrap'".to_owned(),
            "'--new-session' 'cargo test'".to_owned(),
            "running 1 test".to_owned(),
            "__REPTERM_EXEC_END_n__:0".to_owned(),
        ];
        let (output, code) = extract_exec_output(&lines, "n", "$ ", echo).unwrap();
        assert_eq!(code, Some(0));
        assert_eq!(output, "running 1 test");
    }

    #[test]
    fn extraction_matches_markers_wrapped_by_a_narrow_pane() {
        let lines = vec![
            "__REPTERM_EXEC_BEG".to_owned(),
            "IN_n__".to_owned(),
            "$  cargo test".to_owned(),
            "running 1 test".to_owned(),
            "__REPTERM_EXEC_END".to_owned(),
            "_n__:0".to_owned(),
            "$ ".to_owned(),
        ];
        let (output, code) = extract_exec_output(&lines, "n", "$ ", "cargo test").unwrap();
        assert_eq!(code, Some(0));
        assert_eq!(output, "running 1 test");
    }

    #[test]
    fn extraction_ignores_a_wrapped_echo_of_the_end_wrapper() {
        let lines = vec![
            "__REPTERM_EXEC_BEGIN_n__".to_owned(),
            "out".to_owned(),
            "$ builtin printf '\\n__REPTERM_EXEC_END".to_owned(),
            "_n__:%s\\n' \"$__repterm_status\"".to_owned(),
            "__REPTERM_EXEC_END_n__:0".to_owned(),
        ];
        let (output, code) = extract_exec_output(&lines, "n", "$ ", "ls").unwrap();
        assert_eq!(code, Some(0));
        assert_eq!(output, "out");
    }

    #[test]
    fn extraction_finds_exit_code_wrapped_to_next_row() {
        let lines = vec![
            "__REPTERM_EXEC_BEGIN_n__".to_owned(),
            "out".to_owned(),
            "__REPTERM_EXEC_END_n__:".to_owned(),
            "0".to_owned(),
        ];
        let (output, code) = extract_exec_output(&lines, "n", "$ ", "ls").unwrap();
        assert_eq!(code, Some(0));
        assert_eq!(output, "out");
    }
}
