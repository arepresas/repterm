use super::ChatState;
use crate::llm::ChatMessage;
use crate::tools::{is_within, PermissionKey, ToolCall, ToolName, ToolOutcome};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct PermissionRequest {
    pub call: ToolCall,
    pub key: PermissionKey,
    pub reason: String,
    pub index: usize,
    pub total: usize,
}

pub struct ToolTurn {
    pub tab_id: u64,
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
    pub(super) fn consume_once(&mut self, call: &ToolCall) {
        if let Some(key) = call_permission_key(call, &self.cwd) {
            self.once_allowed.remove(&key);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    AllowOnce,
    AllowAlways,
    Deny,
}

pub enum ToolAction {
    Execute(ToolCall),
    Ask(PermissionRequest),
    Finish,
}
pub(super) fn new_tool_turn(tab_id: Option<u64>, cwd: Option<&str>) -> Result<ToolTurn, String> {
    let tab_id = tab_id.ok_or_else(|| "No active tab to run tools".to_owned())?;
    let raw = cwd.ok_or_else(|| "Active tab directory is unknown".to_owned())?;
    let cwd = std::fs::canonicalize(raw)
        .map_err(|err| format!("Could not resolve the active directory: {err}"))?;
    Ok(ToolTurn {
        tab_id,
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

fn call_permission_key(call: &ToolCall, cwd: &Path) -> Option<PermissionKey> {
    let raw = call_path(call)?;
    let path = crate::tools::resolve_path(&raw, cwd, std::env::var("HOME").ok().as_deref()).ok()?;
    Some(PermissionKey {
        tool: ToolName::from_str(&call.name).unwrap_or(ToolName::ReadFile),
        path,
    })
}

pub(super) fn next_tool_action(turn: &ToolTurn, allowed: &HashSet<PermissionKey>) -> ToolAction {
    if turn.stopped {
        return ToolAction::Finish;
    }
    let Some(call) = turn.calls.get(turn.next) else {
        return ToolAction::Finish;
    };
    let Some(key) = call_permission_key(call, &turn.cwd) else {
        return ToolAction::Execute(call.clone());
    };
    if is_within(&key.path, &turn.cwd) || allowed.contains(&key) || turn.once_allowed.contains(&key)
    {
        ToolAction::Execute(call.clone())
    } else {
        ToolAction::Ask(PermissionRequest {
            call: call.clone(),
            key,
            reason: call_reason(call),
            index: turn.next + 1,
            total: turn.calls.len(),
        })
    }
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
            allowed.insert(request.key);
        }
        PermissionDecision::Deny => {
            turn.stopped = true;
        }
    }
}

pub(super) fn clear_tool_turn(chat: &mut ChatState) {
    chat.turn = None;
}

/// Answers every tool call already announced to the model, keeping all
/// `tool` messages contiguous right after the `assistant` tool-call message.
/// Anthropic-family providers reject a `tool_use` whose `tool_result` is not
/// in the immediately following message.
pub(super) fn push_tool_results(chat: &mut ChatState, turn: &ToolTurn, pending: &str) {
    for outcome in &turn.outcomes {
        chat.messages.push(ChatMessage::tool_result(
            outcome.call_id.clone(),
            outcome.content.clone(),
        ));
    }
    for call in turn.calls.iter().skip(turn.next) {
        chat.messages.push(ChatMessage::tool_result(
            call.id.clone(),
            pending.to_owned(),
        ));
    }
}

pub(super) fn settle_tool_turn(chat: &mut ChatState, pending: &str) {
    if let Some(turn) = chat.turn.take() {
        push_tool_results(chat, &turn, pending);
    }
}

pub(super) fn permission_rows(request: &PermissionRequest) -> [(&'static str, String); 4] {
    [
        ("Tool", request.call.name.clone()),
        ("Path", request.key.path.display().to_string()),
        ("Tab directory", String::new()),
        ("Reason", request.reason.clone()),
    ]
}

pub(super) fn permission_pending(turn: Option<&ToolTurn>) -> bool {
    turn.is_some_and(|turn| turn.permission.is_some())
}

#[cfg(test)]
mod tests;
