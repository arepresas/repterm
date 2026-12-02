use super::{bang_command, command_target, is_bare_bang, should_commit_agent_output};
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
