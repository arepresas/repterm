use super::super::agent_pane_is_active;
use super::{ctrl_k_shortcut_allowed, palette_available};

#[test]
fn ctrl_k_requires_an_empty_prompt_and_terminal_focus() {
    assert!(ctrl_k_shortcut_allowed(
        false, true, true, false, false, false, false
    ));
    assert!(ctrl_k_shortcut_allowed(
        true, false, false, false, false, false, false
    ));
    assert!(!ctrl_k_shortcut_allowed(
        false, true, false, false, false, false, false
    ));
    assert!(!ctrl_k_shortcut_allowed(
        false, false, true, false, false, false, false
    ));
    assert!(!ctrl_k_shortcut_allowed(
        false, true, true, true, false, false, false
    ));
    assert!(!ctrl_k_shortcut_allowed(
        false, true, true, false, true, false, false
    ));
    assert!(!ctrl_k_shortcut_allowed(
        false, true, true, false, false, true, false
    ));
    assert!(!ctrl_k_shortcut_allowed(
        false, true, true, false, false, false, true
    ));
}

#[test]
fn palette_is_unavailable_in_keyboard_owning_states() {
    assert!(palette_available(false, false, false, false, false, false));
    assert!(!palette_available(true, false, false, false, false, false));
    assert!(!palette_available(false, true, false, false, false, false));
    assert!(!palette_available(false, false, true, false, false, false));
    assert!(!palette_available(false, false, false, true, false, false));
    assert!(!palette_available(false, false, false, false, true, false));
    assert!(!palette_available(false, false, false, false, false, true));
}

#[test]
fn agent_mode_is_only_active_on_its_originating_pane() {
    assert!(agent_pane_is_active(Some(1), Some(1)));
    assert!(!agent_pane_is_active(Some(2), Some(1)));
    assert!(!agent_pane_is_active(None, None));
}
