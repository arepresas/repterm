//! Layer 1 session persistence and restore smoke tests.
//!
//! The save/load path writes into a temporary `XDG_DATA_HOME`, and restore
//! spawns real shells in temporary directories. No display server is needed.

use repterm::persistence::{self, PaneSnapshot, TabSnapshot, Workspace};
use repterm::tabs::{PaneTree, SplitAxis, Tabs};

/// Restores a process-wide environment variable on drop, including on panic.
struct EnvGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

#[test]
fn saved_workspace_round_trips_and_restores_tabs() {
    // `persistence::data_dir()` reads XDG_DATA_HOME process-wide. This is the
    // only test in this binary that touches it, so the temporary override
    // cannot leak into another test and is restored even on panic.
    let data = tempfile::tempdir().unwrap();
    let _guard = EnvGuard::set("XDG_DATA_HOME", data.path());

    let first_cwd = tempfile::tempdir().unwrap();
    let second_cwd = tempfile::tempdir().unwrap();
    let mixed_layout = PaneTree::split(
        SplitAxis::Vertical,
        0.6,
        PaneTree::pane(0),
        PaneTree::split(
            SplitAxis::Horizontal,
            0.5,
            PaneTree::pane(1),
            PaneTree::pane(2),
        ),
    );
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
                        title: Some("first-active".to_owned()),
                        ..PaneSnapshot::default()
                    },
                    PaneSnapshot {
                        cwd: Some(first_cwd.path().to_string_lossy().into_owned()),
                        title: Some("first-third".to_owned()),
                        ..PaneSnapshot::default()
                    },
                ],
                layout: mixed_layout.clone(),
                active_pane: 1,
            },
            TabSnapshot {
                cwd: Some(second_cwd.path().to_string_lossy().into_owned()),
                title: Some("second".to_owned()),
                panes: vec![PaneSnapshot {
                    cwd: Some(second_cwd.path().to_string_lossy().into_owned()),
                    title: Some("second-only".to_owned()),
                    ..PaneSnapshot::default()
                }],
                layout: PaneTree::pane(0),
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
    assert_eq!(tabs.tab(ids[0]).unwrap().panes.len(), 3);
    assert_eq!(tabs.tab(ids[0]).unwrap().layout, mixed_layout);
    assert_eq!(tabs.tab(ids[0]).unwrap().active_pane, 1);
    assert_eq!(tabs.title(ids[0]), Some("first-active"));
    assert_eq!(tabs.tab_cwd(ids[0]), Some(first_cwd.path()));
    assert_eq!(tabs.tab(ids[1]).unwrap().panes.len(), 1);
    assert_eq!(tabs.title(ids[1]), Some("second-only"));
    assert_eq!(tabs.tab_cwd(ids[1]), Some(second_cwd.path()));
}
