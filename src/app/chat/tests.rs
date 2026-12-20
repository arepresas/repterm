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
fn composer_history_walks_sent_messages_and_restores_the_draft() {
    use super::ComposerHistory;

    let sent = vec![
        "first prompt".to_owned(),
        "second prompt".to_owned(),
        "!git status".to_owned(),
    ];
    let mut history = ComposerHistory::default();
    let mut input = "unsent draft".to_owned();

    assert!(history.previous(&mut input, &sent));
    assert_eq!(input, "!git status");
    assert!(history.is_navigating());
    assert!(history.previous(&mut input, &sent));
    assert_eq!(input, "second prompt");
    assert!(history.previous(&mut input, &sent));
    assert_eq!(input, "first prompt");
    assert!(!history.previous(&mut input, &sent));
    assert_eq!(input, "first prompt");

    assert!(history.next(&mut input, &sent));
    assert_eq!(input, "second prompt");
    assert!(history.next(&mut input, &sent));
    assert_eq!(input, "!git status");
    assert!(history.next(&mut input, &sent));
    assert_eq!(input, "unsent draft");
    assert!(!history.is_navigating());
    assert!(!history.next(&mut input, &sent));
    assert_eq!(input, "unsent draft");
}

#[test]
fn composer_history_stashes_an_empty_draft() {
    use super::ComposerHistory;

    let sent = vec!["first".to_owned(), "second".to_owned()];
    let mut history = ComposerHistory::default();
    let mut input = String::new();
    assert!(history.previous(&mut input, &sent));
    assert_eq!(input, "second");
    assert!(history.next(&mut input, &sent));
    assert_eq!(input, "");
    assert!(!history.is_navigating());
}

#[test]
fn composer_history_edits_are_local_and_reset_ends_navigation() {
    use super::ComposerHistory;

    let sent = vec!["original".to_owned()];
    let mut history = ComposerHistory::default();
    let mut input = "draft".to_owned();
    assert!(history.previous(&mut input, &sent));
    input.push_str(" edited");
    assert_eq!(sent[0], "original");
    assert_eq!(input, "original edited");
    history.reset();
    assert!(!history.is_navigating());
    assert!(!history.next(&mut input, &sent));
    assert_eq!(input, "original edited");
    assert!(history.previous(&mut input, &sent));
    assert_eq!(input, "original");
    assert!(history.next(&mut input, &sent));
    assert_eq!(input, "original edited");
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
    struct StateHomeGuard(Option<std::ffi::OsString>);
    impl StateHomeGuard {
        fn redirect(root: &Path) -> Self {
            let previous = std::env::var_os("XDG_STATE_HOME");
            std::env::set_var("XDG_STATE_HOME", root);
            Self(previous)
        }
    }
    impl Drop for StateHomeGuard {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => std::env::set_var("XDG_STATE_HOME", value),
                None => std::env::remove_var("XDG_STATE_HOME"),
            }
        }
    }

    let root = std::env::temp_dir().join(format!("repterm-cancel-approval-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let state_home = StateHomeGuard::redirect(&root);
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
    let audit = std::fs::read_to_string(root.join("repterm/audit.jsonl")).unwrap();
    assert!(audit.contains("\"command\":\"make test\""), "{audit}");
    assert!(audit.contains("\"command\":\"ls\""), "{audit}");
    drop(state_home);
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

#[cfg(unix)]
#[test]
fn agent_progress_covers_busy_phases_with_elapsed_and_activity() {
    use super::ChatState;
    use crate::app::exec_run::PendingExec;
    use crate::app::tools_turn::{new_tool_turn, PermissionRequest};
    use crate::tools::{PermissionKey, ToolCall, ToolName};
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let now = Instant::now();
    let mut chat = ChatState::new();
    assert!(chat.agent_progress(now, 4).is_none());

    chat.busy_started = Some(now - Duration::from_secs(12));
    chat.last_activity = Some(now - Duration::from_secs(3));
    let (_tx, rx) = mpsc::channel();
    chat.rx = Some(rx);
    let progress = chat.agent_progress(now, 4).unwrap();
    assert_eq!(progress.label, "thinking");
    assert_eq!(progress.elapsed, Duration::from_secs(12));
    assert_eq!(progress.last_activity_ago, Duration::from_secs(3));
    let line = progress.line();
    assert!(line.contains("thinking"));
    assert!(line.contains("12s elapsed"));
    assert!(line.contains("last activity 3s ago"));
    assert!(progress.compact().contains("12s"));

    chat.partial.push_str("partial");
    assert_eq!(chat.agent_progress(now, 4).unwrap().label, "streaming");

    let mut turn = new_tool_turn(Some(7), Some(70), Some("/")).unwrap();
    turn.round = 2;
    chat.turn = Some(turn);
    assert_eq!(
        chat.agent_progress(now, 4).unwrap().label,
        "streaming (round 2/4)"
    );
    chat.partial.clear();
    assert_eq!(
        chat.agent_progress(now, 4).unwrap().label,
        "thinking (round 2/4)"
    );
    chat.rx = None;
    assert_eq!(chat.agent_progress(now, 4).unwrap().label, "tool round 2/4");

    chat.turn.as_mut().unwrap().permission = Some(PermissionRequest {
        call: ToolCall {
            id: "call-1".to_owned(),
            name: "exec".to_owned(),
            arguments: r#"{"cmd":"ls"}"#.to_owned(),
        },
        key: PermissionKey {
            tool: ToolName::Exec,
            path: PathBuf::from("/"),
        },
        reason: String::new(),
        index: 1,
        total: 1,
        preview: None,
    });
    assert_eq!(
        chat.agent_progress(now, 4).unwrap().label,
        "tool round 2/4: awaiting exec approval"
    );

    chat.turn.as_mut().unwrap().permission = None;
    chat.running_exec = Some(test_running_exec("ls", std::path::Path::new("/"), true));
    assert_eq!(
        chat.agent_progress(now, 4).unwrap().label,
        "tool round 2/4: running exec"
    );

    chat.running_exec = None;
    chat.turn = None;
    chat.pending_exec = Some(PendingExec {
        command: "ls".to_owned(),
        cwd: PathBuf::from("/"),
        pane_id: 70,
    });
    assert_eq!(
        chat.agent_progress(now, 4).unwrap().label,
        "awaiting exec approval"
    );
}

#[test]
fn busy_clock_starts_with_busy_state_and_clears_when_idle() {
    use super::ChatState;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let now = Instant::now();
    let mut chat = ChatState::new();
    let (_tx, rx) = mpsc::channel();
    chat.rx = Some(rx);
    chat.sync_busy_clock(now);
    assert_eq!(chat.busy_started, Some(now));
    assert_eq!(chat.last_activity, Some(now));

    let later = now + Duration::from_secs(5);
    chat.note_activity(later);
    assert_eq!(chat.busy_started, Some(now));
    assert_eq!(chat.last_activity, Some(later));

    chat.rx = None;
    chat.sync_busy_clock(later);
    assert_eq!(chat.busy_started, None);
    assert_eq!(chat.last_activity, None);
    assert!(chat.agent_progress(later, 4).is_none());
}

#[test]
fn spinner_frames_advance_only_while_animating() {
    use super::{format_progress_duration, spinner_frame};
    use std::time::Duration;

    assert_eq!(spinner_frame(Duration::ZERO), "⠋");
    assert_eq!(spinner_frame(Duration::from_millis(100)), "⠙");
    assert_ne!(
        spinner_frame(Duration::from_millis(100)),
        spinner_frame(Duration::from_millis(200))
    );
    assert_eq!(format_progress_duration(Duration::from_secs(59)), "59s");
    assert_eq!(format_progress_duration(Duration::from_secs(65)), "1m 05s");
    assert_eq!(
        format_progress_duration(Duration::from_secs(3660)),
        "1h 01m"
    );
}
