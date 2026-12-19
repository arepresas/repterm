use super::{
    bang_command, command_target, grants_expired, is_bare_bang, pending_context_is_stale,
    permission_is_stale, should_commit_agent_output,
};
use crate::app::exec_run::extract_exec_output;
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
