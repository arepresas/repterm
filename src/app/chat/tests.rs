use super::{
    audit_pending_approval, bang_command, cancel_pending_exec, cancel_running_exec, command_target,
    grants_expired, is_bare_bang, pending_context_is_stale, permission_is_stale,
    should_commit_agent_output, ChatState,
};
#[cfg(unix)]
use crate::app::exec_run::test_running_exec;
use crate::app::exec_run::{extract_exec_output, PendingExec};
use crate::app::tools_turn::{settle_tool_turn, PermissionRequest, ToolTurn};
use crate::tools::{PermissionKey, ToolCall, ToolName};
use std::collections::HashSet;
use std::path::Path;
#[test]
fn pending_tool_turn_blocks_inline_commit() {
    assert!(should_commit_agent_output(false, false, false, false));
    assert!(!should_commit_agent_output(false, false, false, true));
    assert!(!should_commit_agent_output(true, false, false, false));
    assert!(!should_commit_agent_output(false, true, false, false));
    assert!(!should_commit_agent_output(false, false, true, false));
}
#[test]
fn bang_command_strips_prefix_and_ignores_bare_bang() {
    assert_eq!(bang_command("!git status"), Some("git status"));
    assert_eq!(bang_command("!"), None);
    assert_eq!(bang_command("git status"), None);
}

#[test]
fn bare_bang_is_a_mode_switch_not_a_command() {
    assert!(is_bare_bang(" ! "));
    assert!(!is_bare_bang("!git status"));
}

#[test]
fn bang_command_rejects_multiple_lines() {
    assert_eq!(bang_command("!echo ok\nrm -rf /"), None);
    assert_eq!(bang_command("!echo ok\recho bad"), None);
}

#[test]
fn command_target_requires_active_tab() {
    assert_eq!(command_target(Some(7)), Ok(7));
    assert_eq!(command_target(None), Err(()));
}

#[test]
fn path_grants_expire_on_tab_or_directory_change() {
    let repo = Path::new("/repo");
    let other = Path::new("/other");
    assert!(!grants_expired(Some(repo), Some(1), Some(repo), Some(1)));
    assert!(grants_expired(Some(repo), Some(1), Some(other), Some(1)));
    assert!(grants_expired(Some(repo), Some(1), Some(repo), Some(2)));
    assert!(grants_expired(None, None, Some(repo), Some(1)));
}

#[test]
fn approvals_are_stale_after_a_tab_or_directory_change() {
    let repo = Path::new("/repo");
    let other = Path::new("/other");
    assert!(!permission_is_stale(
        Some(1),
        Some(repo),
        Some(1),
        Some(repo)
    ));
    assert!(permission_is_stale(
        Some(1),
        Some(repo),
        Some(2),
        Some(repo)
    ));
    assert!(permission_is_stale(
        Some(1),
        Some(repo),
        Some(1),
        Some(other)
    ));
    assert!(permission_is_stale(None, None, Some(1), Some(repo)));
}

#[test]
fn pending_fs_results_are_stale_after_tab_or_directory_changes() {
    let repo = Path::new("/repo");
    let other = Path::new("/other");
    assert!(!pending_context_is_stale(
        1,
        repo,
        Some(1),
        Some(repo),
        Some(1),
        Some(repo)
    ));
    assert!(pending_context_is_stale(
        1,
        repo,
        Some(1),
        Some(repo),
        Some(2),
        Some(repo)
    ));
    assert!(pending_context_is_stale(
        1,
        repo,
        Some(1),
        Some(repo),
        Some(1),
        Some(other)
    ));
    assert!(pending_context_is_stale(
        1,
        repo,
        None,
        Some(repo),
        Some(1),
        Some(repo)
    ));
    assert!(pending_context_is_stale(
        1,
        repo,
        Some(1),
        Some(other),
        Some(1),
        Some(repo)
    ));
}

#[cfg(unix)]
#[test]
fn cancelling_a_running_exec_clears_state_without_touching_terminal() {
    let root = std::env::temp_dir().join(format!("repterm-cancel-run-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let cwd = std::fs::canonicalize(&root).unwrap();
    let call = ToolCall {
        id: "exec-1".into(),
        name: "exec".into(),
        arguments: r#"{"cmd":"sleep 30","reason":"test"}"#.into(),
    };
    let mut chat = ChatState::new();
    chat.turn = Some(ToolTurn {
        tab_id: 1,
        pane_id: 1,
        cwd: cwd.clone(),
        round: 1,
        calls: vec![call],
        outcomes: Vec::new(),
        next: 1,
        permission: None,
        once_allowed: HashSet::new(),
        stopped: false,
    });
    chat.running_exec = Some(test_running_exec("sleep 30", &cwd, true));
    let allowlist = vec!["ls".to_owned()];

    cancel_running_exec(&mut chat, &allowlist);
    assert!(chat.running_exec.is_none());
    let turn = chat.turn.as_ref().expect("turn remains until settled");
    assert_eq!(turn.outcomes.len(), 1);
    assert!(turn.outcomes[0].content.contains("Cancelled"));
    settle_tool_turn(&mut chat, "cancelled");
    assert!(chat.turn.is_none());
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn cancelling_with_pending_approval_clears_turn_and_exec_card() {
    let root = std::env::temp_dir().join(format!("repterm-cancel-approval-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let cwd = std::fs::canonicalize(&root).unwrap();
    let call = ToolCall {
        id: "exec-1".into(),
        name: "exec".into(),
        arguments: r#"{"cmd":"make test","reason":"test"}"#.into(),
    };
    let mut chat = ChatState::new();
    chat.turn = Some(ToolTurn {
        tab_id: 1,
        pane_id: 1,
        cwd: cwd.clone(),
        round: 1,
        calls: vec![call.clone()],
        outcomes: Vec::new(),
        next: 0,
        permission: Some(PermissionRequest {
            call,
            key: PermissionKey {
                tool: ToolName::Exec,
                path: cwd.join(".repterm-exec/key"),
            },
            reason: "test".into(),
            index: 1,
            total: 1,
            preview: None,
        }),
        once_allowed: HashSet::new(),
        stopped: false,
    });
    chat.pending_exec = Some(PendingExec {
        command: "ls".into(),
        cwd: cwd.clone(),
        pane_id: 1,
    });
    let allowlist = vec!["ls".to_owned()];

    audit_pending_approval(&chat, &allowlist);
    cancel_pending_exec(&mut chat, &allowlist);
    settle_tool_turn(&mut chat, "cancelled");
    assert!(chat.turn.is_none());
    assert!(chat.pending_exec.is_none());
    assert!(chat.running_exec.is_none());
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn exec_output_skips_the_echoed_wrapper_and_returns_the_exit_code() {
    let lines = vec![
        "printf '\\n__REPTERM_EXEC_BEGIN_n__\\n'".to_owned(),
        "cargo test".to_owned(),
        "printf '\\n__REPTERM_EXEC_END_n__:%s\\n' \"$?\"".to_owned(),
        String::new(),
        "__REPTERM_EXEC_BEGIN_n__".to_owned(),
        "running 1 test".to_owned(),
        "test result: ok. 1 passed".to_owned(),
        "__REPTERM_EXEC_END_n__:0".to_owned(),
        "$ ".to_owned(),
    ];
    let (output, code) = extract_exec_output(&lines, "n", "$ ", "cargo test").unwrap();
    assert_eq!(code, Some(0));
    assert!(output.contains("running 1 test"));
    assert!(!output.contains("__REPTERM_EXEC_BEGIN_n__"));
}
