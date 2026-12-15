use super::ChatState;
use crate::exec::{self, ExecDecision, ExecPolicy};
use crate::llm::ChatMessage;
use crate::tools::{
    classify_tool_with_path, requires_fresh_approval, PermissionKey, ToolCall, ToolDecision,
    ToolName, ToolOutcome, ToolReply,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;

#[derive(Clone)]
pub struct PermissionRequest {
    pub call: ToolCall,
    pub key: PermissionKey,
    pub reason: String,
    pub index: usize,
    pub total: usize,
    /// Computed once when the card opens, never on every repaint.
    pub preview: Option<Result<String, String>>,
}

pub struct ToolTurn {
    pub tab_id: u64,
    pub pane_id: u64,
    pub cwd: PathBuf,
    pub round: usize,
    pub calls: Vec<ToolCall>,
    pub outcomes: Vec<ToolOutcome>,
    pub next: usize,
    pub permission: Option<PermissionRequest>,
    /// Grants valid for the current call only; never copied to the session list.
    pub once_allowed: HashSet<PermissionKey>,
    pub stopped: bool,
}

impl ToolTurn {
    /// A one-shot grant is spent by the call it was granted for, not by a
    /// later identical call in the same turn.
    pub(super) fn consume_once(&mut self, call: &ToolCall, approved_path: Option<&Path>) {
        let key = match approved_path {
            Some(path) => Some(PermissionKey {
                tool: ToolName::from_str(&call.name).unwrap_or(ToolName::ReadFile),
                path: path.to_path_buf(),
            }),
            None => call_permission_key(call, &self.cwd),
        };
        if let Some(key) = key {
            self.once_allowed.remove(&key);
        }
    }
}

pub(crate) enum PendingFsRequest {
    Execute { call: ToolCall },
    Preview { request: PermissionRequest },
}

pub(crate) struct PendingFs {
    pub request: PendingFsRequest,
    pub rx: Receiver<ToolReply>,
    pub cancel: Arc<AtomicBool>,
    pub tab_id: u64,
    pub cwd: PathBuf,
}

impl PendingFs {
    pub(crate) fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    AllowOnce,
    AllowAlways,
    Deny,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Grant {
    None,
    Once,
    Session,
}

pub enum ToolAction {
    Execute {
        call: ToolCall,
        grant: Grant,
        /// Resolved path from the policy decision; filesystem execution is
        /// anchored to this path instead of re-resolving untrusted input.
        approved_path: Option<PathBuf>,
    },
    Ask(PermissionRequest),
    Deny {
        call: ToolCall,
        reason: String,
    },
    Finish,
}
pub(super) fn new_tool_turn(
    tab_id: Option<u64>,
    pane_id: Option<u64>,
    cwd: Option<&str>,
) -> Result<ToolTurn, String> {
    let tab_id = tab_id.ok_or_else(|| "No active tab to run tools".to_owned())?;
    let pane_id = pane_id.ok_or_else(|| "No active pane to run tools".to_owned())?;
    let raw = cwd.ok_or_else(|| "Active tab directory is unknown".to_owned())?;
    let cwd = std::fs::canonicalize(raw)
        .map_err(|err| format!("Could not resolve the active directory: {err}"))?;
    Ok(ToolTurn {
        tab_id,
        pane_id,
        cwd,
        round: 1,
        calls: Vec::new(),
        outcomes: Vec::new(),
        next: 0,
        permission: None,
        once_allowed: HashSet::new(),
        stopped: false,
    })
}

fn call_path(call: &ToolCall) -> Option<String> {
    let args: serde_json::Value = serde_json::from_str(&call.arguments).ok()?;
    args.get("path")?.as_str().map(str::to_owned)
}

fn call_reason(call: &ToolCall) -> String {
    serde_json::from_str::<serde_json::Value>(&call.arguments)
        .ok()
        .and_then(|value| value.get("reason")?.as_str().map(str::to_owned))
        .unwrap_or_default()
}

pub(super) fn call_command(call: &ToolCall) -> Option<String> {
    let args: serde_json::Value = serde_json::from_str(&call.arguments).ok()?;
    args.get("cmd")
        .or_else(|| args.get("command"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

pub(super) fn is_exec_call(call: &ToolCall) -> bool {
    call.name == ToolName::Exec.as_str()
}

fn is_untrusted_tool_output(call: &ToolCall) -> bool {
    is_exec_call(call) || call.name == ToolName::ReadPdf.as_str()
}

fn call_permission_key(call: &ToolCall, cwd: &Path) -> Option<PermissionKey> {
    if is_exec_call(call) {
        let command = call_command(call)?;
        return Some(PermissionKey {
            tool: ToolName::Exec,
            path: exec::permission_path(cwd, &command),
        });
    }
    let raw = call_path(call)?;
    let path = crate::tools::resolve_path(&raw, cwd, std::env::var("HOME").ok().as_deref()).ok()?;
    Some(PermissionKey {
        tool: ToolName::from_str(&call.name).unwrap_or(ToolName::ReadFile),
        path,
    })
}

#[allow(dead_code)]
pub(super) fn next_tool_action(turn: &ToolTurn, allowed: &HashSet<PermissionKey>) -> ToolAction {
    next_tool_action_with_policy(turn, allowed, &ExecPolicy::default())
}

pub(super) fn next_tool_action_with_policy(
    turn: &ToolTurn,
    allowed: &HashSet<PermissionKey>,
    policy: &ExecPolicy,
) -> ToolAction {
    if turn.stopped {
        return ToolAction::Finish;
    }
    let Some(call) = turn.calls.get(turn.next) else {
        return ToolAction::Finish;
    };
    if is_exec_call(call) {
        let Some(command) = call_command(call) else {
            return ToolAction::Deny {
                call: call.clone(),
                reason: "Missing exec command".to_owned(),
            };
        };
        if let Some(reason) = exec::command_error(&command) {
            return ToolAction::Deny {
                call: call.clone(),
                reason: format!("Exec command rejected: {reason}"),
            };
        }
        match policy.evaluate(&command) {
            ExecDecision::Allow => {
                return ToolAction::Execute {
                    call: call.clone(),
                    grant: Grant::None,
                    approved_path: None,
                }
            }
            ExecDecision::Deny => {
                return ToolAction::Deny {
                    call: call.clone(),
                    reason: exec::deny_reason(&command)
                        .unwrap_or("blocked by the agent execute denylist")
                        .to_owned(),
                };
            }
            ExecDecision::Prompt
            | ExecDecision::Cancel
            | ExecDecision::Approve
            | ExecDecision::SessionAllow => {}
        }
        let Some(key) = call_permission_key(call, &turn.cwd) else {
            return ToolAction::Execute {
                call: call.clone(),
                grant: Grant::None,
                approved_path: None,
            };
        };
        if turn.once_allowed.contains(&key) {
            return ToolAction::Execute {
                call: call.clone(),
                grant: Grant::Once,
                approved_path: None,
            };
        }
        if allowed.contains(&key) {
            return ToolAction::Execute {
                call: call.clone(),
                grant: Grant::Session,
                approved_path: None,
            };
        }
        return ToolAction::Ask(PermissionRequest {
            call: call.clone(),
            key,
            reason: call_reason(call),
            index: turn.next + 1,
            total: turn.calls.len(),
            preview: None,
        });
    }
    let Some(key) = call_permission_key(call, &turn.cwd) else {
        return ToolAction::Deny {
            call: call.clone(),
            reason: "Tool call is missing a valid path".to_owned(),
        };
    };
    let (decision, decision_path) =
        match classify_tool_with_path(call, &turn.cwd, std::env::var("HOME").ok().as_deref()) {
            Ok(result) => result,
            // An unknown tool or malformed arguments must not reach execute() as
            // an implicit allow; deny it and let the model see the reason.
            Err(reason) => {
                return ToolAction::Deny {
                    call: call.clone(),
                    reason,
                }
            }
        };
    // Bind approvals and execution to the same resolved path that the policy
    // checked, rather than resolving the raw argument a second time later.
    let key = PermissionKey {
        tool: key.tool,
        path: decision_path.clone(),
    };
    match decision {
        ToolDecision::Deny(reason) => ToolAction::Deny {
            call: call.clone(),
            reason: reason.to_owned(),
        },
        ToolDecision::Allow => ToolAction::Execute {
            call: call.clone(),
            grant: Grant::None,
            approved_path: Some(decision_path),
        },
        ToolDecision::Prompt => {
            if turn.once_allowed.contains(&key) {
                return ToolAction::Execute {
                    call: call.clone(),
                    grant: Grant::Once,
                    approved_path: Some(decision_path),
                };
            }
            // A session grant is a path prefix, but writes always need a fresh
            // human decision with a diff, and `.git` paths need the same.
            if !key.tool.is_write()
                && !requires_fresh_approval(&key.path)
                && granted_path(allowed, &key)
            {
                return ToolAction::Execute {
                    call: call.clone(),
                    grant: Grant::Session,
                    approved_path: Some(decision_path),
                };
            }
            ToolAction::Ask(PermissionRequest {
                call: call.clone(),
                key,
                reason: call_reason(call),
                index: turn.next + 1,
                total: turn.calls.len(),
                preview: None,
            })
        }
    }
}

fn granted_path(allowed: &HashSet<PermissionKey>, key: &PermissionKey) -> bool {
    allowed.iter().any(|grant| {
        // Path grants are path-scoped across the read-only tools; writes and
        // exec commands are never covered by a session path grant.
        !grant.tool.is_write()
            && grant.tool != ToolName::Exec
            && (key.path == grant.path || key.path.starts_with(&grant.path))
    })
}

/// Audits a filesystem tool decision with the same JSONL sink as exec.
pub(super) fn audit_file_call(
    call: &ToolCall,
    cwd: &Path,
    decision: ExecDecision,
    bound_path: Option<&Path>,
) {
    if is_exec_call(call) {
        return;
    }
    let tool = ToolName::from_str(&call.name)
        .map(ToolName::as_str)
        .unwrap_or(call.name.as_str());
    // When the turn bound a resolved path, audit that exact path instead of
    // re-resolving the raw argument after approval. Malformed calls with no
    // resolvable key still audit with an empty path.
    let path = match bound_path {
        Some(path) => path.to_path_buf(),
        None => call_permission_key(call, cwd)
            .map(|key| key.path)
            .unwrap_or_default(),
    };
    exec::audit_tool(tool, &path, cwd, decision);
}

pub(super) fn apply_permission(
    turn: &mut ToolTurn,
    allowed: &mut HashSet<PermissionKey>,
    decision: PermissionDecision,
) {
    let Some(request) = turn.permission.take() else {
        return;
    };
    match decision {
        PermissionDecision::AllowOnce => {
            turn.once_allowed.insert(request.key);
        }
        PermissionDecision::AllowAlways => {
            turn.once_allowed.insert(request.key.clone());
            allowed.insert(request.key);
        }
        PermissionDecision::Deny => {
            turn.stopped = true;
        }
    }
}

pub(super) fn clear_tool_turn(chat: &mut ChatState) {
    chat.turn = None;
    if let Some(pending) = chat.pending_fs.take() {
        pending.cancel();
    }
    chat.pending_advance = false;
    chat.pending_advance_since = None;
}

/// Answers every tool call already announced to the model, keeping all
/// `tool` messages contiguous right after the `assistant` tool-call message.
/// Anthropic-family providers reject a `tool_use` whose `tool_result` is not
/// in the immediately following message.
pub(super) fn push_tool_results(chat: &mut ChatState, turn: &ToolTurn, pending: &str) {
    for outcome in &turn.outcomes {
        // Terminal/exec and extracted PDF output is wrapped as untrusted data.
        // File bodies from `read_file` and `list_dir` stay byte-exact:
        // `edit_file` matches `old` literally, and escaping `<`/`>` or dropping
        // lines would corrupt ordinary source files.
        let content = if turn
            .calls
            .iter()
            .any(|call| call.id == outcome.call_id && is_untrusted_tool_output(call))
        {
            crate::llm::wrap_untrusted(&outcome.content)
        } else {
            outcome.content.clone()
        };
        chat.messages
            .push(ChatMessage::tool_result(outcome.call_id.clone(), content));
    }
    for call in turn.calls.iter().skip(turn.next) {
        chat.messages.push(ChatMessage::tool_result(
            call.id.clone(),
            pending.to_owned(),
        ));
    }
}

pub(super) fn settle_tool_turn(chat: &mut ChatState, pending: &str) {
    if let Some(pending) = chat.pending_fs.take() {
        pending.cancel();
    }
    if let Some(turn) = chat.turn.take() {
        push_tool_results(chat, &turn, pending);
    }
}

pub(super) fn permission_rows(
    request: &PermissionRequest,
    policy: &ExecPolicy,
) -> [(&'static str, String); 4] {
    if is_exec_call(&request.call) {
        let command = call_command(&request.call).unwrap_or_default();
        let risk = policy.risk(&command);
        return [
            ("Command", command),
            ("Directory", String::new()),
            ("Risk", risk.label().to_owned()),
            ("Reason", request.reason.clone()),
        ];
    }
    [
        ("Tool", request.call.name.clone()),
        ("Path", request.key.path.display().to_string()),
        ("Tab directory", String::new()),
        ("Reason", request.reason.clone()),
    ]
}

pub(super) fn permission_is_exec(request: &PermissionRequest) -> bool {
    is_exec_call(&request.call)
}

pub(super) fn permission_pending(turn: Option<&ToolTurn>) -> bool {
    turn.is_some_and(|turn| turn.permission.is_some())
}

#[cfg(test)]
mod tests;
