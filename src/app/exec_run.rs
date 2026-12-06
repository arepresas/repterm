//! PTY-backed execution for the opt-in agent execute mode.

use super::App;
use crate::exec;
use crate::tools::{ToolCall, ToolOutcome};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Point};
use egui_term::{BackendCommand, RenderableContent};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

const MAX_EXEC_BYTES: usize = 65_536;
const EXEC_TIMEOUT: Duration = Duration::from_secs(60 * 60);

#[derive(Clone)]
pub struct ExecRun {
    pub call_id: String,
    pub pane_id: u64,
    pub command: String,
    pub cwd: std::path::PathBuf,
    pub nonce: String,
    pub started: Instant,
}

impl App {
    pub(super) fn start_exec(
        &mut self,
        call: &ToolCall,
        command: &str,
        tab_id: u64,
        cwd: &std::path::Path,
    ) -> Result<ExecRun, String> {
        let pane_id = self
            .tabs
            .tab_mut(tab_id)
            .and_then(|tab| tab.panes.get(tab.active_pane))
            .map(|pane| pane.backend.id)
            .ok_or_else(|| "No active pane to run the command".to_owned())?;
        let nonce = exec::unique_nonce();
        let begin = format!("__REPTERM_EXEC_BEGIN_{nonce}__");
        let end = format!("__REPTERM_EXEC_END_{nonce}__");
        // The markers are visible terminal lines so the UI can recover exactly
        // the output of this command while it remains a real foreground PTY
        // process, not a hidden subshell.
        let script = format!("printf '\\n{begin}\\n'\n{command}\nprintf '\\n{end}:%s\\n' \"$?\"\n");
        let pane = self
            .tabs
            .pane_mut(pane_id)
            .ok_or_else(|| "No active pane to run the command".to_owned())?;
        pane.backend
            .process_command(BackendCommand::Write(script.into_bytes()));
        self.tabs.start_chat_task(pane_id, command.to_owned());
        Ok(ExecRun {
            call_id: call.id.clone(),
            pane_id,
            command: command.to_owned(),
            cwd: cwd.to_path_buf(),
            nonce,
            started: Instant::now(),
        })
    }

    pub(super) fn poll_exec(&mut self, ctx: &egui::Context) {
        let Some(run) = self.chat.running_exec.clone() else {
            return;
        };
        let lines = self.tabs.pane_mut(run.pane_id).map(|pane| {
            let content = pane.backend.sync();
            collect_terminal_lines(content)
        });
        let Some(lines) = lines else {
            self.finish_exec(
                run,
                "The terminal pane closed before the command finished.".to_owned(),
                ctx,
            );
            return;
        };
        if let Some((output, code)) = extract_exec_output(&lines, &run.nonce) {
            let code = code
                .map(|code| code.to_string())
                .unwrap_or_else(|| "unknown".to_owned());
            self.finish_exec(
                run,
                format!("<exec-output>\n{output}\n</exec-output>\nexit code: {code}"),
                ctx,
            );
        } else if run.started.elapsed() >= EXEC_TIMEOUT {
            if let Some(pane) = self.tabs.pane_mut(run.pane_id) {
                pane.backend.process_command(BackendCommand::Write(vec![3]));
            }
            self.finish_exec(
                run,
                "Command timed out and was interrupted.".to_owned(),
                ctx,
            );
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn finish_exec(&mut self, run: ExecRun, content: String, ctx: &egui::Context) {
        self.chat.running_exec = None;
        if let Some(turn) = self.chat.turn.as_mut() {
            turn.outcomes.push(ToolOutcome {
                call_id: run.call_id,
                content,
                changed_path: None,
            });
        }
        self.advance_tools(ctx);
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
pub(super) fn extract_exec_output(lines: &[String], nonce: &str) -> Option<(String, Option<i32>)> {
    let begin = format!("__REPTERM_EXEC_BEGIN_{nonce}__");
    let end = format!("__REPTERM_EXEC_END_{nonce}__:");
    // Both markers are printed on their own line. Matching the whole line
    // avoids the echoed wrapper command, whose text also contains the marker.
    let (end_index, code_text) = lines.iter().enumerate().find_map(|(index, line)| {
        line.trim()
            .strip_prefix(&end)
            .map(|rest| (index, rest.trim().to_owned()))
    })?;
    let code = code_text
        .split_whitespace()
        .next()
        .and_then(|code| code.parse::<i32>().ok());
    let start_index = lines[..end_index]
        .iter()
        .rposition(|line| line.trim() == begin);
    let from = start_index
        .map(|index| index + 1)
        .unwrap_or_else(|| end_index.saturating_sub(200));
    let output = lines[from..end_index]
        .join("\n")
        .trim_matches('\n')
        .to_owned();
    Some((truncate_exec_output(output), code))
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
