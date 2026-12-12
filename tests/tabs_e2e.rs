//! Layer 1 tab integration tests.
//!
//! These spawn real shell PTYs through the public tab API but never create a
//! window, so plain `cargo test` keeps working on headless machines. The
//! heavier binary/display checks live in `tests/e2e.rs` behind `#[ignore]`.

use repterm::tabs::{SplitAxis, Tabs};

#[test]
fn adding_a_tab_spawns_a_shell_in_the_requested_directory() {
    let ctx = egui::Context::default();
    let cwd = tempfile::tempdir().unwrap();
    let mut tabs = Tabs::new();

    let id = tabs
        .add_at(&ctx, Some(cwd.path().to_path_buf()), false)
        .expect("spawn a shell-backed tab");

    assert_eq!(tabs.ids(), vec![id]);
    assert_eq!(tabs.active(), Some(id));
    assert_eq!(tabs.tab_cwd(id), Some(cwd.path()));
    assert_eq!(tabs.tab(id).unwrap().panes.len(), 1);
}

#[test]
fn splitting_and_closing_panes_keeps_the_tab_alive_until_the_last_pane() {
    let ctx = egui::Context::default();
    let cwd = tempfile::tempdir().unwrap();
    let mut tabs = Tabs::new();
    let id = tabs
        .add_at(&ctx, Some(cwd.path().to_path_buf()), false)
        .unwrap();

    assert!(tabs
        .split(&ctx, SplitAxis::Vertical, None, false)
        .expect("split the active tab"));
    let pane_ids: Vec<u64> = tabs
        .tab(id)
        .unwrap()
        .panes
        .iter()
        .map(|pane| pane.backend.id)
        .collect();
    assert_eq!(pane_ids.len(), 2);

    tabs.close_pane(pane_ids[1]);
    assert!(tabs.tab(id).is_some());
    assert_eq!(tabs.tab(id).unwrap().panes.len(), 1);

    tabs.close_pane(pane_ids[0]);
    assert!(tabs.is_empty());
    assert_eq!(tabs.active(), None);
}
