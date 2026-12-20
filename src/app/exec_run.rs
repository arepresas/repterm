//! PTY-backed execution for the opt-in agent execute mode.
//!
//! Agent commands run in an ephemeral PTY owned by the chat turn instead of
//! being typed into the user's terminal pane. Output is captured from a
//! bounded raw byte stream (with a terminal-grid fallback) and returned to the
//! model; the user's scrollback, prompt, blocks, and task state are never
//! touched by an agent command.

use super::App;
use crate::exec;
use crate::project_env::LoadedEnvironment;
use crate::tabs::Tabs;
use crate::tools::{ToolCall, ToolOutcome};
#[cfg(any(unix, test))]
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

#[cfg(unix)]
use alacritty_terminal::event::{VoidListener, WindowSize};
#[cfg(any(unix, test))]
use alacritty_terminal::grid::{Dimensions, Grid};
#[cfg(any(unix, test))]
use alacritty_terminal::index::{Column, Point};
#[cfg(any(unix, test))]
use alacritty_terminal::term::cell::Cell;
#[cfg(unix)]
use alacritty_terminal::term::test::TermSize;
#[cfg(unix)]
use alacritty_terminal::term::{Config, Term};
#[cfg(unix)]
use alacritty_terminal::tty::{self, ChildEvent, EventedPty, Pty};
#[cfg(unix)]
use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

const MAX_EXEC_BYTES: usize = 65_536;
const EXEC_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// Width of the internal render grid for agent command output.
const EXEC_COLUMNS: usize = 200;
const EXEC_LINES: usize = 50;
/// Grace period before Ctrl+C escalation moves from SIGINT to SIGTERM and
/// then SIGKILL. Short enough that a wedged agent command cannot linger, long
/// enough for well-behaved commands to clean up after SIGINT.
const CANCEL_ESCALATION_GRACE: Duration = Duration::from_millis(300);
/// Markers are matched across wrapped grid rows; a narrow pane can split one
/// marker over several lines.
const MARKER_WRAP_LINES: usize = 12;

#[derive(Default)]
struct ExecControl {
    cancel: AtomicBool,
}

impl ExecControl {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Debug)]
struct ExecOutcome {
    output: String,
    code: Option<i32>,
    timed_out: bool,
    /// True once the command ignored SIGINT and had to be escalated.
    escalated: bool,
}

struct ExecHandle {
    control: Arc<ExecControl>,
    rx: Receiver<ExecOutcome>,
}

pub struct ExecRun {
    pub call_id: String,
    /// The user-facing command, without the sandbox wrapper.
    pub command: String,
    pub original_command: Option<String>,
    pub cwd: std::path::PathBuf,
    pub from_tool_call: bool,
    /// Tab that owned the pane when the command started, for busy UI.
    handle: ExecHandle,
}

impl ExecRun {
    pub(super) fn cancel(&self) {
        self.handle.control.cancel();
    }
}

/// Command from an assistant code block waiting for the policy approval card.
#[derive(Clone)]
pub struct PendingExec {
    pub command: String,
    pub cwd: std::path::PathBuf,
    pub pane_id: u64,
}

fn validate_exec_target(tabs: &Tabs, pane_id: u64) -> Result<String, String> {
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
        return Err("Agent execute mode requires bash or zsh".to_owned());
    }
    Ok(shell)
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
        let shell = validate_exec_target(&self.tabs, pane_id)?;
        if self.tabs.tab_for_pane(pane_id) != Some(tab_id) {
            return Err("The selected tab changed; request the command again".to_owned());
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
        // run, before it is written to the ephemeral PTY. When Bubblewrap is
        // unavailable or the workspace cannot be sandboxed, this returns an
        // error, so the command is never run unsandboxed.
        let wrapped = self
            .sandbox_config()
            .wrap(command, cwd, &shell)
            .map_err(|err| format!("Sandbox error: {err}"))?;
        let exec_environment = self.tabs.pane_exec_environment(pane_id).cloned();
        let tag = exec::unique_tag();
        let handle = spawn_exec_process(
            &shell,
            cwd,
            &wrapped,
            &tag,
            exec_environment.as_ref(),
            EXEC_TIMEOUT,
        )?;
        Ok(ExecRun {
            call_id: call.id.clone(),
            command: command.to_owned(),
            original_command: None,
            cwd: cwd.to_path_buf(),
            from_tool_call: true,
            handle,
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
        let Some(tab_id) = self.tabs.active() else {
            return Err("The active tab changed; request the command again".to_owned());
        };
        let original = pending.command.clone();
        let command = if decision == exec::ExecDecision::Allow {
            format!("command {}", pending.command)
        } else {
            pending.command.clone()
        };
        let pending = PendingExec { command, ..pending };
        if !self.settings.agent_exec {
            return Err("Agent execute mode is disabled".to_owned());
        }
        if self.chat_for_tab(tab_id).running_exec.is_some() {
            return Err("An agent command is already running".to_owned());
        }
        if self.tabs.tab_for_pane(pending.pane_id) != Some(tab_id) {
            return Err("The selected tab changed; request the command again".to_owned());
        }
        let tab_active_pane = self
            .tabs
            .tab(tab_id)
            .and_then(|tab| tab.panes.get(tab.active_pane))
            .map(|pane| pane.backend.id);
        if tab_active_pane != Some(pending.pane_id) {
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
        self.chat_for_tab_mut(tab_id).running_exec = Some(run);
        self.chat_for_tab_mut(tab_id)
            .note_activity(std::time::Instant::now());
        ctx.request_repaint();
        Ok(())
    }

    pub(super) fn poll_exec(&mut self, ctx: &egui::Context) {
        for tab_id in self.tabs.ids() {
            self.poll_exec_for_tab(tab_id, ctx);
        }
    }

    fn poll_exec_for_tab(&mut self, tab_id: u64, ctx: &egui::Context) {
        let received = {
            let Some(run) = self.chat_for_tab(tab_id).running_exec.as_ref() else {
                return;
            };
            run.handle.rx.try_recv()
        };
        let outcome = match received {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(50));
                return;
            }
            Err(TryRecvError::Disconnected) => {
                let run = self
                    .chat_for_tab_mut(tab_id)
                    .running_exec
                    .take()
                    .expect("running exec checked");
                self.finish_exec(
                    tab_id,
                    run,
                    "The agent command worker exited unexpectedly.".to_owned(),
                    ctx,
                );
                return;
            }
        };
        let run = self
            .chat_for_tab_mut(tab_id)
            .running_exec
            .take()
            .expect("running exec checked");
        let content = if outcome.timed_out {
            if outcome.escalated {
                "Command timed out, ignored Ctrl+C, and was terminated (SIGTERM/SIGKILL)."
                    .to_owned()
            } else {
                "Command timed out and was interrupted.".to_owned()
            }
        } else {
            let code = outcome
                .code
                .map(|code| code.to_string())
                .unwrap_or_else(|| "unknown".to_owned());
            format!(
                "<exec-output>\n{}\n</exec-output>\nexit code: {code}",
                outcome.output
            )
        };
        self.finish_exec(tab_id, run, content, ctx);
    }

    fn finish_exec(&mut self, tab_id: u64, run: ExecRun, content: String, ctx: &egui::Context) {
        self.chat_for_tab_mut(tab_id).running_exec = None;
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
        } else {
            push_non_tool_exec_result(&mut self.chat_for_tab_mut(tab_id).messages, content);
            ctx.request_repaint();
            return;
        }
        self.advance_tools_for_tab(tab_id, ctx);
    }
}

/// Posts a non-tool-call exec result as an assistant message in chat.
fn push_non_tool_exec_result(messages: &mut Vec<crate::llm::ChatMessage>, content: String) {
    messages.push(crate::llm::ChatMessage::assistant(content));
}

#[cfg(all(test, unix))]
pub(super) fn test_running_exec(command: &str, cwd: &Path, from_tool_call: bool) -> ExecRun {
    let tag = exec::unique_tag();
    let handle = spawn_exec_process(
        "/bin/bash",
        cwd,
        command,
        &tag,
        None,
        Duration::from_secs(5),
    )
    .expect("spawn test agent command");
    ExecRun {
        call_id: "test-call".to_owned(),
        command: command.to_owned(),
        original_command: None,
        cwd: cwd.to_path_buf(),
        from_tool_call,
        handle,
    }
}

#[cfg(unix)]
fn spawn_exec_process(
    shell: &str,
    cwd: &Path,
    wrapped: &str,
    tag: &str,
    environment: Option<&LoadedEnvironment>,
    timeout: Duration,
) -> Result<ExecHandle, String> {
    let begin = format!("__REPTERM_EXEC_BEGIN_{tag}__");
    let end = format!("__REPTERM_EXEC_END_{tag}__");
    // The ephemeral shell is non-interactive, so the wrapper is never echoed
    // into the output. The markers still delimit the command output exactly.
    let cd_prefix = format!("builtin cd -- {} && ", super::shell_quote(cwd));
    let script = format!(
        "builtin printf '\\n{begin}\\n'\n{cd_prefix}{wrapped}\n__repterm_status=$?\nbuiltin printf '\\n{end}:%s\\n' \"$__repterm_status\"\n(exit \"$__repterm_status\")\n"
    );
    let mut launch_shell = shell.to_owned();
    let mut launch_args = vec!["-c".to_owned(), script];
    let mut process_env = std::collections::HashMap::new();
    if let Some(environment) = environment {
        process_env.extend(
            environment
                .vars
                .iter()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
        if !environment.unset.is_empty() {
            let mut wrapped = Vec::new();
            for key in &environment.unset {
                wrapped.push("-u".to_owned());
                wrapped.push(key.clone());
            }
            wrapped.push(shell.to_owned());
            wrapped.extend(launch_args);
            launch_shell = Tabs::resolve_env_binary();
            launch_args = wrapped;
        }
    }
    // Agent commands have no interactive reader; never launch blocking pagers.
    process_env.insert("PAGER".to_owned(), "cat".to_owned());
    process_env.insert("GIT_PAGER".to_owned(), "cat".to_owned());
    process_env.insert("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned());
    let options = tty::Options {
        shell: Some(tty::Shell::new(launch_shell, launch_args)),
        working_directory: Some(cwd.to_path_buf()),
        drain_on_exit: true,
        env: process_env,
    };
    let size = WindowSize {
        num_lines: EXEC_LINES as u16,
        num_cols: EXEC_COLUMNS as u16,
        cell_width: 1,
        cell_height: 1,
    };
    let pty = tty::new(&options, size, 0)
        .map_err(|err| format!("Could not start the agent command: {err}"))?;
    let control = ExecControl::new();
    let worker_control = control.clone();
    let (tx, rx) = mpsc::channel();
    let worker_tag = tag.to_owned();
    std::thread::Builder::new()
        .name(format!("agent-exec-{tag}"))
        .spawn(move || {
            let outcome = run_exec_worker(pty, &worker_tag, worker_control, timeout);
            let _ = tx.send(outcome);
        })
        .map_err(|err| format!("Could not start the agent command worker: {err}"))?;
    Ok(ExecHandle { control, rx })
}

#[cfg(not(unix))]
fn spawn_exec_process(
    _shell: &str,
    _cwd: &Path,
    _wrapped: &str,
    _tag: &str,
    _environment: Option<&LoadedEnvironment>,
    _timeout: Duration,
) -> Result<ExecHandle, String> {
    Err("Agent execute mode is not supported on this platform".to_owned())
}

#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum RawCapturePhase {
    WaitingBegin,
    Capturing,
    Finished,
}

#[cfg(unix)]
struct RawExecCapture {
    begin_marker: Vec<u8>,
    end_marker: Vec<u8>,
    phase: RawCapturePhase,
    pending: Vec<u8>,
    output: Vec<u8>,
    truncated: bool,
    exit_code: Option<i32>,
}

#[cfg(unix)]
impl RawExecCapture {
    fn new(tag: &str) -> Self {
        Self {
            begin_marker: format!("__REPTERM_EXEC_BEGIN_{tag}__").into_bytes(),
            end_marker: format!("__REPTERM_EXEC_END_{tag}__:").into_bytes(),
            phase: RawCapturePhase::WaitingBegin,
            pending: Vec::new(),
            output: Vec::new(),
            truncated: false,
            exit_code: None,
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        if self.phase == RawCapturePhase::Finished {
            return;
        }
        self.pending.extend_from_slice(bytes);
        if self.phase == RawCapturePhase::WaitingBegin {
            if let Some(end) = find_capture_begin(&self.pending, &self.begin_marker) {
                self.pending.drain(..end);
                self.phase = RawCapturePhase::Capturing;
            } else {
                let keep = self.begin_marker.len() + 4;
                if self.pending.len() > keep {
                    let drain = self.pending.len() - keep;
                    self.pending.drain(..drain);
                }
                return;
            }
        }
        self.capture_payload();
    }

    fn capture_payload(&mut self) {
        if let Some((payload_end, consume_end, code)) =
            find_capture_end(&self.pending, &self.end_marker)
        {
            let chunk = self.pending[..payload_end].to_vec();
            self.append_output(&chunk);
            self.pending.drain(..consume_end);
            self.phase = RawCapturePhase::Finished;
            self.exit_code = Some(code);
            return;
        }
        let keep = self.end_marker.len() + 16;
        if self.pending.len() > keep {
            let take = self.pending.len() - keep;
            let chunk: Vec<u8> = self.pending.drain(..take).collect();
            self.append_output(&chunk);
        }
    }

    fn append_output(&mut self, bytes: &[u8]) {
        let remaining = MAX_EXEC_BYTES.saturating_sub(self.output.len());
        let take = remaining.min(bytes.len());
        self.output.extend_from_slice(&bytes[..take]);
        if take < bytes.len() {
            self.truncated = true;
        }
    }

    fn finished(&self) -> Option<(String, i32)> {
        let code = self.exit_code?;
        let raw = String::from_utf8_lossy(&self.output);
        let sanitized = crate::manpages::sanitize_terminal_text(&raw);
        let mut output = sanitized
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n");
        output = output.trim_matches('\n').to_owned();
        let truncated = self.truncated || output.len() > MAX_EXEC_BYTES;
        if truncated {
            let mut end = output.len().min(MAX_EXEC_BYTES);
            while end > 0 && !output.is_char_boundary(end) {
                end -= 1;
            }
            output.truncate(end);
            output.push_str("\n[output truncated]");
        }
        Some((output, code))
    }
}

#[cfg(unix)]
fn find_capture_begin(data: &[u8], marker: &[u8]) -> Option<usize> {
    let mut offset = 1;
    while offset + marker.len() <= data.len() {
        let Some(relative) = data[offset..]
            .windows(marker.len())
            .position(|window| window == marker)
        else {
            break;
        };
        let start = offset + relative;
        if data[start - 1] != b'\n' {
            offset = start + 1;
            continue;
        }
        let mut end = start + marker.len();
        if data.get(end) == Some(&b'\r') {
            end += 1;
        }
        if data.get(end) == Some(&b'\n') {
            return Some(end + 1);
        }
        return None;
    }
    None
}

#[cfg(unix)]
fn find_capture_end(data: &[u8], marker: &[u8]) -> Option<(usize, usize, i32)> {
    let mut offset = 1;
    while offset + marker.len() < data.len() {
        let Some(relative) = data[offset..]
            .windows(marker.len())
            .position(|window| window == marker)
        else {
            break;
        };
        let start = offset + relative;
        if data[start - 1] != b'\n' {
            offset = start + 1;
            continue;
        }
        let digits_start = start + marker.len();
        let mut cursor = digits_start;
        while cursor < data.len() && data[cursor].is_ascii_digit() && cursor - digits_start < 12 {
            cursor += 1;
        }
        let digits_end = cursor;
        if digits_end == digits_start {
            if digits_end >= data.len() {
                return None;
            }
            offset = start + 1;
            continue;
        }
        if cursor == data.len() {
            return None;
        }
        if data[cursor] == b'\r' {
            cursor += 1;
        }
        if data.get(cursor) != Some(&b'\n') {
            offset = start + 1;
            continue;
        }
        let code: i32 = std::str::from_utf8(&data[digits_start..digits_end])
            .ok()?
            .parse()
            .ok()?;
        let mut payload_end = start - 1;
        if payload_end > 0 && data[payload_end - 1] == b'\r' {
            payload_end -= 1;
        }
        return Some((payload_end, cursor + 1, code));
    }
    None
}

#[cfg(unix)]
fn run_exec_worker(
    mut pty: Pty,
    tag: &str,
    control: Arc<ExecControl>,
    timeout: Duration,
) -> ExecOutcome {
    use std::os::fd::AsRawFd;
    let pid = pty.child().id();
    let mut term = Term::new(
        Config::default(),
        &TermSize::new(EXEC_COLUMNS, EXEC_LINES),
        VoidListener,
    );
    let mut parser = Processor::<StdSyncHandler>::new();
    let mut capture = RawExecCapture::new(tag);
    let started = Instant::now();
    let mut master_open = true;
    let mut cancel_started: Option<Instant> = None;
    let mut signal_stage: u8 = 0;
    let mut escalated = false;
    let mut timed_out = false;
    let mut buf = [0u8; 8192];
    let child_status;

    loop {
        if master_open {
            master_open = drain_pty_output(&pty, &mut parser, &mut term, &mut capture, &mut buf);
        }
        if let Some(ChildEvent::Exited(status)) = pty.next_child_event() {
            // The exit notification can race the last bytes in the PTY buffer.
            if master_open {
                let _ = drain_pty_output(&pty, &mut parser, &mut term, &mut capture, &mut buf);
            }
            child_status = status;
            break;
        }
        let cancel_requested = control.cancel.load(Ordering::Relaxed);
        let timeout_reached = started.elapsed() >= timeout;
        if timeout_reached {
            timed_out = true;
        }
        if cancel_requested || timeout_reached {
            match cancel_started {
                None => {
                    cancel_started = Some(Instant::now());
                    signal_stage = 1;
                    signal_process_group(pid, libc::SIGINT);
                }
                Some(at) if signal_stage == 1 && at.elapsed() >= CANCEL_ESCALATION_GRACE => {
                    signal_stage = 2;
                    escalated = true;
                    signal_process_group(pid, libc::SIGTERM);
                }
                Some(at)
                    if signal_stage == 2
                        && at.elapsed() >= CANCEL_ESCALATION_GRACE + CANCEL_ESCALATION_GRACE =>
                {
                    signal_stage = 3;
                    escalated = true;
                    signal_process_group(pid, libc::SIGKILL);
                }
                _ => {}
            }
        }
        if master_open {
            let mut pollfd = libc::pollfd {
                fd: pty.file().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            unsafe {
                libc::poll(&mut pollfd, 1, 20);
            }
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    if cancel_started.is_some() {
        // Make sure background descendants in the agent process group do not
        // outlive a cancelled or timed-out command.
        signal_process_group(pid, libc::SIGKILL);
    }
    let lines = collect_grid_lines(term.grid());
    let (output, marker_code) = match capture.finished() {
        Some((output, code)) => (output, Some(code)),
        None => extract_worker_output(&lines, tag),
    };
    let code = marker_code.or_else(|| child_status.and_then(|status| status.code()));
    ExecOutcome {
        output,
        code,
        timed_out,
        escalated,
    }
}

#[cfg(unix)]
fn drain_pty_output(
    pty: &Pty,
    parser: &mut Processor<StdSyncHandler>,
    term: &mut Term<VoidListener>,
    capture: &mut RawExecCapture,
    buf: &mut [u8],
) -> bool {
    use std::io::{ErrorKind, Read};
    let mut file = pty.file();
    // Bound each drain so a noisy command cannot starve cancellation and
    // timeout checks in the worker loop.
    for _ in 0..16 {
        match file.read(buf) {
            Ok(0) => return false,
            Ok(count) => {
                let chunk = &buf[..count];
                parser.advance(term, chunk);
                capture.feed(chunk);
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => return true,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
    true
}

#[cfg(unix)]
fn signal_process_group(pid: u32, signal: libc::c_int) {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    if pid <= 0 {
        return;
    }
    // The PTY child is a session and process-group leader (tty::new uses
    // setsid), so a negative pid reaches the command and its descendants.
    unsafe {
        libc::kill(-pid, signal);
    }
}

#[cfg(unix)]
fn extract_worker_output(lines: &[String], tag: &str) -> (String, Option<i32>) {
    if let Some(result) = extract_exec_output(lines, tag, "", "") {
        return result;
    }
    let begin = format!("__REPTERM_EXEC_BEGIN_{tag}__");
    let slice = match lines
        .iter()
        .rposition(|line| line.trim_start().starts_with(&begin))
    {
        Some(index) => &lines[index + 1..],
        None => &lines[lines.len().saturating_sub(20)..],
    };
    let output = slice
        .iter()
        .filter(|line| !line.contains("__REPTERM_EXEC_END_"))
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    (
        truncate_exec_output(output.trim_matches('\n').to_owned()),
        None,
    )
}

#[cfg(any(unix, test))]
fn collect_grid_lines(grid: &Grid<Cell>) -> Vec<String> {
    let mut lines: BTreeMap<i32, Vec<char>> = BTreeMap::new();
    let start = Point::new(grid.topmost_line(), Column(0));
    for indexed in grid.iter_from(start) {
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

#[cfg(test)]
fn collect_terminal_lines(content: &egui_term::RenderableContent) -> Vec<String> {
    collect_grid_lines(&content.grid)
}

#[cfg(test)]
enum ExecPoll {
    Finished { output: String, code: Option<i32> },
    Timeout,
    Pending,
}

#[cfg(test)]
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
    fn non_tool_exec_results_are_posted_to_chat() {
        let cases = [
            "<exec-output>\nrunning 1 test\n</exec-output>\nexit code: 0",
            "Command timed out and was interrupted.",
            "The agent command worker exited unexpectedly.",
        ];
        let mut messages = Vec::new();
        for content in cases {
            push_non_tool_exec_result(&mut messages, content.to_owned());
        }
        assert_eq!(messages.len(), cases.len());
        for (message, expected) in messages.iter().zip(cases) {
            assert_eq!(message, &crate::llm::ChatMessage::assistant(expected));
        }
    }

    #[test]
    fn start_fails_without_a_live_pane() {
        let tabs = Tabs::new();
        assert_eq!(
            validate_exec_target(&tabs, 42),
            Err("No active pane to run the command".to_owned())
        );
    }

    #[test]
    fn poll_reports_completion_pending_and_timeout() {
        match poll_state(&finished_lines(), "n", "$ ", "cargo test", Duration::ZERO) {
            ExecPoll::Finished { output, code } => {
                assert_eq!(code, Some(0));
                assert_eq!(output, "running 1 test");
            }
            _ => panic!("expected completion"),
        }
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
        let echo = "builtin cd -- '/repo' && '/usr/bin/bwrap' '--die-with-parent' 'cargo test'";
        let lines = vec![
            "__REPTERM_EXEC_BEGIN_n__".to_owned(),
            "$  builtin cd -- '/repo' && '/usr/bin/bwrap'".to_owned(),
            " '--die-with-parent' 'cargo test'".to_owned(),
            "running 1 test".to_owned(),
            "__REPTERM_EXEC_END_n__:0".to_owned(),
        ];
        let (output, code) = extract_exec_output(&lines, "n", "$ ", echo).unwrap();
        assert_eq!(code, Some(0));
        assert_eq!(output, "running 1 test");
    }

    #[test]
    fn extraction_removes_wrapped_echo_when_a_trailing_space_was_trimmed() {
        let echo = "builtin cd -- '/repo' && '/usr/bin/bwrap' '--die-with-parent' 'cargo test'";
        let lines = vec![
            "__REPTERM_EXEC_BEGIN_n__".to_owned(),
            "$  builtin cd -- '/repo' && '/usr/bin/bwrap'".to_owned(),
            "'--die-with-parent' 'cargo test'".to_owned(),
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

    #[cfg(unix)]
    fn wait_for_outcome(handle: ExecHandle, timeout: Duration) -> ExecOutcome {
        handle
            .rx
            .recv_timeout(timeout)
            .expect("agent command should finish before the test deadline")
    }

    #[cfg(unix)]
    #[test]
    fn normal_finish_returns_clean_output_without_touching_user_terminal() {
        let ctx = egui::Context::default();
        let cwd = tempfile::tempdir().unwrap();
        let mut tabs = Tabs::new();
        let pane_id = tabs
            .add_at(&ctx, Some(cwd.path().to_path_buf()), false)
            .expect("spawn a user shell pane");

        let handle = spawn_exec_process(
            "/bin/bash",
            cwd.path(),
            "printf 'agent-output\\n'",
            "normal",
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let outcome = wait_for_outcome(handle, Duration::from_secs(5));
        assert_eq!(outcome.output.trim(), "agent-output");
        assert_eq!(outcome.code, Some(0));
        assert!(!outcome.timed_out);

        // The agent command never wrote into the user's pane.
        let lines = tabs
            .pane_mut(pane_id)
            .map(|pane| collect_terminal_lines(pane.backend.sync()))
            .unwrap();
        assert!(
            !lines.iter().any(|line| line.contains("agent-output")),
            "agent output leaked into the user's terminal: {lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("__REPTERM_EXEC")),
            "agent markers leaked into the user's terminal: {lines:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_a_running_exec_escalates_when_ctrl_c_is_ignored() {
        let cwd = tempfile::tempdir().unwrap();
        let ready = cwd.path().join("ready");
        let command = format!(
            "trap '' INT TERM; : > {}; while :; do sleep 1; done",
            super::super::shell_quote(&ready)
        );
        let handle = spawn_exec_process(
            "/bin/bash",
            cwd.path(),
            &command,
            "cancel",
            None,
            Duration::from_secs(30),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !ready.exists() {
            assert!(Instant::now() < deadline, "command never started");
            std::thread::sleep(Duration::from_millis(20));
        }
        let started = Instant::now();
        handle.control.cancel();
        let outcome = wait_for_outcome(handle, Duration::from_secs(5));
        assert!(!outcome.timed_out);
        assert!(
            outcome.escalated,
            "a command ignoring SIGINT must be escalated, got {outcome:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "escalation took too long"
        );
    }

    #[cfg(unix)]
    #[test]
    fn timeout_escalates_and_reports_a_command_ignoring_ctrl_c() {
        let cwd = tempfile::tempdir().unwrap();
        let handle = spawn_exec_process(
            "/bin/bash",
            cwd.path(),
            "trap '' INT TERM; while :; do sleep 1; done",
            "timeout",
            None,
            Duration::from_millis(150),
        )
        .unwrap();
        let outcome = wait_for_outcome(handle, Duration::from_secs(5));
        assert!(outcome.timed_out);
        assert!(outcome.escalated);
    }
    #[cfg(unix)]
    #[test]
    fn agent_commands_disable_pagers_and_terminal_prompts() {
        let tag = exec::unique_tag();
        let handle = spawn_exec_process(
            "/bin/bash",
            Path::new("/"),
            "printf 'PAGER=%s|GIT_PAGER=%s|PROMPT=%s' \"$PAGER\" \"$GIT_PAGER\" \"$GIT_TERMINAL_PROMPT\"",
            &tag,
            None,
            Duration::from_secs(5),
        )
        .expect("spawn pager test command");
        let outcome = wait_for_outcome(handle, Duration::from_secs(5));
        assert_eq!(outcome.code, Some(0));
        assert_eq!(outcome.output, "PAGER=cat|GIT_PAGER=cat|PROMPT=0");
    }

    #[cfg(unix)]
    #[test]
    fn raw_capture_handles_long_lines_controls_and_truncation() {
        let mut capture = RawExecCapture::new("t");
        capture.feed(b"echoed script\r\n__REPTERM_EXEC_BEGIN_t__\r\n");
        let long = "x".repeat(300);
        capture.feed(format!("{long}\r\n\x1b[2J").as_bytes());
        capture.feed(b"\r\n__REPTERM_EXEC_END_t__:7\r\n");
        let (output, code) = capture.finished().expect("raw capture should finish");
        assert_eq!(code, 7);
        assert!(output.lines().any(|line| line == long));
        assert!(!output.contains('\u{1b}'));

        let mut huge = RawExecCapture::new("h");
        huge.feed(b"\r\n__REPTERM_EXEC_BEGIN_h__\r\n");
        huge.feed(&vec![b'y'; MAX_EXEC_BYTES + 64]);
        huge.feed(b"\r\n__REPTERM_EXEC_END_h__:0\r\n");
        let (output, code) = huge.finished().expect("huge capture should finish");
        assert_eq!(code, 0);
        assert!(output.ends_with("\n[output truncated]"));
        assert!(output.len() <= MAX_EXEC_BYTES + "\n[output truncated]".len());
    }
    #[cfg(unix)]
    #[test]
    fn agent_commands_use_loaded_project_environment_and_unsets() {
        let cwd = tempfile::tempdir().unwrap();
        let unset_key = "REPTERM_EXEC_CONTRACT_UNSET";
        let previous_unset = std::env::var_os(unset_key);
        std::env::set_var(unset_key, "inherited");
        let mut vars = BTreeMap::new();
        vars.insert(
            "REPTERM_EXEC_CONTRACT_VAR".to_owned(),
            "from-project".to_owned(),
        );
        let mut unset = std::collections::BTreeSet::new();
        unset.insert(unset_key.to_owned());
        let environment = crate::project_env::LoadedEnvironment {
            kind: crate::project_env::ProjectEnvironmentKind::Direnv,
            source: cwd.path().join(".envrc"),
            root: cwd.path().to_path_buf(),
            vars,
            unset,
            changes: Vec::new(),
        };
        let tag = exec::unique_tag();
        let handle = spawn_exec_process(
            "/bin/bash",
            cwd.path(),
            "printf 'VAR=%s|UNSET=%s' \"${REPTERM_EXEC_CONTRACT_VAR-unset}\" \"${REPTERM_EXEC_CONTRACT_UNSET-unset}\"",
            &tag,
            Some(&environment),
            Duration::from_secs(5),
        )
        .expect("spawn env contract command");
        match previous_unset {
            Some(value) => std::env::set_var(unset_key, value),
            None => std::env::remove_var(unset_key),
        }
        let outcome = wait_for_outcome(handle, Duration::from_secs(5));
        assert_eq!(outcome.code, Some(0));
        assert_eq!(outcome.output, "VAR=from-project|UNSET=unset");
    }
}
