//! Layer 1 tab integration tests.
//!
//! These spawn real shell PTYs through the public tab API but never create a
//! window, so plain `cargo test` keeps working on headless machines. The
//! heavier binary/display checks live in `tests/e2e.rs` behind `#[ignore]`.

#[cfg(unix)]
use std::collections::BTreeMap;
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
use egui_term::BackendCommand;
use repterm::tabs::{SplitAxis, Tabs};

/// Flattens the backend grid into text so a test can assert on shell output
/// just like the app does when it builds terminal context.
#[cfg(unix)]
fn grid_text(tabs: &mut Tabs, id: u64) -> String {
    let content = tabs
        .tab_mut(id)
        .expect("the tab still exists")
        .backend_mut()
        .sync();
    let mut lines: BTreeMap<i32, String> = BTreeMap::new();
    for indexed in content.grid.display_iter() {
        lines
            .entry(indexed.point.line.0)
            .or_default()
            .push(indexed.c);
    }
    lines
        .into_values()
        .map(|line| line.trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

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

#[cfg(unix)]
#[test]
fn tab_pty_round_trips_shell_output() {
    let ctx = egui::Context::default();
    let cwd = tempfile::tempdir().unwrap();
    let mut tabs = Tabs::new();
    let id = tabs
        .add_at(&ctx, Some(cwd.path().to_path_buf()), false)
        .expect("spawn a shell-backed tab");

    // Keep the expected token out of the command echo: `printf` receives the
    // suffix as an argument, so only the command's output can contain the
    // full string in the grid.
    tabs.tab_mut(id)
        .unwrap()
        .backend_mut()
        .process_command(BackendCommand::Write(
            b"printf 'repterm-e2e-%s\\n' pty-ok\n".to_vec(),
        ));

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut text = String::new();
    while Instant::now() < deadline {
        text = grid_text(&mut tabs, id);
        if text.contains("repterm-e2e-pty-ok") {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("PTY never rendered the expected output; grid was:\n{text}");
}
