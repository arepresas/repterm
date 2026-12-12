//! Layer 1 session persistence and restore smoke tests.
//!
//! The save/load path writes into a temporary `XDG_DATA_HOME`, and restore
//! spawns real shells in temporary directories. No display server is needed.

use repterm::persistence::{self, PaneSnapshot, TabSnapshot, Workspace};
use repterm::tabs::{SplitAxis, Tabs};

#[test]
fn saved_workspace_round_trips_and_restores_tabs() {
    // `persistence::data_dir()` reads XDG_DATA_HOME process-wide. This is the
    // only test in this binary that touches it, so the temporary override
    // cannot leak into another test.
    let data = tempfile::tempdir().unwrap();
    std::env::set_var("XDG_DATA_HOME", data.path());

    let first_cwd = tempfile::tempdir().unwrap();
    let second_cwd = tempfile::tempdir().unwrap();
    let workspace = Workspace {
        tabs: vec![
            TabSnapshot {
                cwd: Some(first_cwd.path().to_string_lossy().into_owned()),
                title: Some("first".to_owned()),
                panes: vec![
                    PaneSnapshot {
                        cwd: Some(first_cwd.path().to_string_lossy().into_owned()),
                        title: Some("first-pane".to_owned()),
                        ..PaneSnapshot::default()
                    },
                    PaneSnapshot {
                        cwd: Some(first_cwd.path().to_string_lossy().into_owned()),
                        title: Some("second-pane".to_owned()),
                        ..PaneSnapshot::default()
                    },
                ],
                split: SplitAxis::Horizontal,
                active_pane: 1,
            },
            TabSnapshot {
                cwd: Some(second_cwd.path().to_string_lossy().into_owned()),
                title: Some("second".to_owned()),
                panes: vec![PaneSnapshot {
                    cwd: Some(second_cwd.path().to_string_lossy().into_owned()),
                    title: Some("second-pane".to_owned()),
                    ..PaneSnapshot::default()
                }],
                split: SplitAxis::Vertical,
                active_pane: 0,
            },
        ],
        active_tab: 1,
    };

    persistence::save_workspace("e2e", &workspace, true).unwrap();
    persistence::set_active_workspace("e2e").unwrap();

    let state = persistence::load().expect("load the saved workspace");
    assert_eq!(state.active_workspace, "e2e");
    assert_eq!(state.clean.get("e2e"), Some(&true));
    assert_eq!(state.workspaces.get("e2e"), Some(&workspace));

    let ctx = egui::Context::default();
    let mut tabs = Tabs::new();
    tabs.restore(&ctx, &state.workspaces["e2e"], false)
        .expect("restore tabs from the saved workspace");

    let ids = tabs.ids();
    assert_eq!(ids.len(), 2);
    assert_eq!(tabs.active(), Some(ids[1]));
    assert_eq!(tabs.tab(ids[0]).unwrap().panes.len(), 2);
    assert_eq!(tabs.tab(ids[0]).unwrap().split, SplitAxis::Horizontal);
    assert_eq!(tabs.tab(ids[0]).unwrap().active_pane, 1);
    assert_eq!(tabs.title(ids[0]), Some("second-pane"));
    assert_eq!(tabs.tab_cwd(ids[0]), Some(first_cwd.path()));
    assert_eq!(tabs.tab(ids[1]).unwrap().panes.len(), 1);
    assert_eq!(tabs.title(ids[1]), Some("second-pane"));
    assert_eq!(tabs.tab_cwd(ids[1]), Some(second_cwd.path()));

    std::env::remove_var("XDG_DATA_HOME");
}
