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
#[cfg(unix)]
use repterm::ssh::SshHost;
use repterm::tabs::{PaneTree, SplitAxis, Tabs};

/// `REPTERM_SSH` is process-wide, so SSH tests must not run concurrently.
#[cfg(unix)]
static SSH_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Restores a process-wide environment variable on drop, including on panic.
#[cfg(unix)]
struct EnvGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

#[cfg(unix)]
impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

#[cfg(unix)]
impl Drop for EnvGuard {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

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
    // Split the new pane on the other axis to create a mixed tree.
    assert!(tabs
        .split(&ctx, SplitAxis::Horizontal, None, false)
        .expect("split the active pane horizontally"));
    let pane_ids: Vec<u64> = tabs
        .tab(id)
        .unwrap()
        .panes
        .iter()
        .map(|pane| pane.backend.id)
        .collect();
    assert_eq!(pane_ids.len(), 3);
    let expected_layout = PaneTree::split(
        SplitAxis::Vertical,
        0.5,
        PaneTree::pane(0),
        PaneTree::split(
            SplitAxis::Horizontal,
            0.5,
            PaneTree::pane(1),
            PaneTree::pane(2),
        ),
    );
    assert_eq!(tabs.tab(id).unwrap().layout, expected_layout);
    assert_eq!(tabs.active_pane_id(), Some(pane_ids[2]));

    // Mouse focus uses the pane id and clears the previous active pane.
    tabs.focus_pane(pane_ids[0]);
    assert_eq!(tabs.tab(id).unwrap().active_pane, 0);
    assert_eq!(tabs.active_pane_id(), Some(pane_ids[0]));
    tabs.select_pane_relative(1);
    assert_eq!(tabs.tab(id).unwrap().active_pane, 1);
    assert_eq!(tabs.active_pane_id(), Some(pane_ids[1]));

    // Closing the active pane collapses its split and keeps a valid tree.
    tabs.close_pane(pane_ids[1]);
    assert!(tabs.tab(id).is_some());
    assert_eq!(tabs.tab(id).unwrap().panes.len(), 2);
    assert_eq!(tabs.tab(id).unwrap().active_pane, 1);
    assert!(tabs.tab(id).unwrap().layout.sanitized(2).is_some());

    // The four-pane limit still stops further splits.
    assert!(tabs
        .split(&ctx, SplitAxis::Vertical, None, false)
        .expect("split a third time"));
    assert!(tabs
        .split(&ctx, SplitAxis::Vertical, None, false)
        .expect("split a fourth time"));
    assert!(!tabs
        .split(&ctx, SplitAxis::Vertical, None, false)
        .expect("pane limit returns false"));

    // Closing panes down to the last removes the tab.
    let remaining: Vec<u64> = tabs
        .tab(id)
        .unwrap()
        .panes
        .iter()
        .map(|pane| pane.backend.id)
        .collect();
    for pane_id in remaining.iter().skip(1) {
        tabs.close_pane(*pane_id);
    }
    assert!(tabs.tab(id).is_some());
    assert_eq!(tabs.tab(id).unwrap().panes.len(), 1);
    tabs.close_pane(remaining[0]);
    assert!(tabs.is_empty());
    assert_eq!(tabs.active(), None);
}

#[test]
fn pane_navigation_follows_visual_tree_order() {
    let ctx = egui::Context::default();
    let cwd = tempfile::tempdir().unwrap();
    let mut tabs = Tabs::new();
    let id = tabs
        .add_at(&ctx, Some(cwd.path().to_path_buf()), false)
        .unwrap();
    assert!(tabs
        .split(&ctx, SplitAxis::Vertical, None, false)
        .expect("split the active pane"));
    tabs.focus_pane(tabs.tab(id).unwrap().panes[0].backend.id);
    assert!(tabs
        .split(&ctx, SplitAxis::Vertical, None, false)
        .expect("split the first pane again"));

    let tab = tabs.tab(id).unwrap();
    assert_eq!(tab.panes.len(), 3);
    // Flat pane order is [0, 1, 2], while visual leaf order is [0, 2, 1].
    assert_eq!(tab.layout.pane_indices(), vec![0, 2, 1]);
    assert_eq!(tab.active_pane, 2);
    assert_eq!(tabs.pane_position(), Some((2, 3)));

    tabs.select_pane_relative(1);
    assert_eq!(tabs.tab(id).unwrap().active_pane, 1);
    assert_eq!(tabs.pane_position(), Some((3, 3)));
    tabs.focus_pane(tabs.tab(id).unwrap().panes[2].backend.id);
    tabs.select_pane_relative(-1);
    assert_eq!(tabs.tab(id).unwrap().active_pane, 0);
    assert_eq!(tabs.pane_position(), Some((1, 3)));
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

#[cfg(unix)]
#[test]
fn kitty_image_output_is_opt_in_and_clears_when_disabled() {
    let ctx = egui::Context::default();
    let cwd = tempfile::tempdir().unwrap();
    let mut tabs = Tabs::new();
    tabs.set_terminal_images(true);
    let id = tabs
        .add_at(&ctx, Some(cwd.path().to_path_buf()), false)
        .expect("spawn a shell-backed tab");

    tabs.tab_mut(id)
        .unwrap()
        .backend_mut()
        .process_command(BackendCommand::Write(
            b"printf '\\033_Ga=T,f=32,t=d,s=1,v=1;/////w==\\033\\\\'\n".to_vec(),
        ));

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let content = tabs.tab_mut(id).unwrap().backend_mut().sync();
        if content.images.len() == 1 && content.images[0].image.width == 1 {
            break;
        }
        if Instant::now() >= deadline {
            panic!(
                "PTY never rendered the Kitty image; grid was:\n{}",
                grid_text(&mut tabs, id)
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    tabs.set_terminal_images(false);
    let content = tabs.tab_mut(id).unwrap().backend_mut().sync();
    assert!(content.images.is_empty());
}

#[cfg(unix)]
#[test]
fn disabled_kitty_apc_split_across_reads_does_not_leak() {
    let ctx = egui::Context::default();
    let cwd = tempfile::tempdir().unwrap();
    let mut tabs = Tabs::new();
    tabs.set_terminal_images(false);
    let id = tabs
        .add_at(&ctx, Some(cwd.path().to_path_buf()), false)
        .expect("spawn a shell-backed tab");

    tabs.tab_mut(id)
        .unwrap()
        .backend_mut()
        .process_command(BackendCommand::Write(
        b"printf '\\033_Ga=T;%s%s' sec ret; sleep 0.1; printf '%s\\033\\\\%s\\n' pay load af ter\n"
            .to_vec(),
    ));

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut text = String::new();
    while Instant::now() < deadline {
        text = grid_text(&mut tabs, id);
        if text.contains("after") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        text.contains("after"),
        "PTY never rendered the trailing text; grid was:\n{text}"
    );
    assert!(
        !text.contains("secretpayload"),
        "disabled Kitty payload leaked into the grid:\n{text}"
    );
}

#[cfg(unix)]
#[test]
fn new_tab_applies_explicitly_loaded_project_environment() {
    use repterm::project_env::{
        EnvChange, EnvironmentState, LoadedEnvironment, ProjectEnvironmentKind,
    };
    use std::collections::BTreeSet;

    let ctx = egui::Context::default();
    let cwd = tempfile::tempdir().unwrap();
    let _guard = EnvGuard::set("REPTERM_PROJECT_ENV_REMOVE", "stale-value");
    let mut tabs = Tabs::new();
    let old_id = tabs
        .add_at(&ctx, Some(cwd.path().to_path_buf()), false)
        .expect("spawn the existing tab");
    assert!(tabs.active_environment().is_none());

    let mut vars = BTreeMap::new();
    vars.insert(
        "REPTERM_PROJECT_ENV_TEST".to_owned(),
        "active-value".to_owned(),
    );
    let loaded = LoadedEnvironment {
        kind: ProjectEnvironmentKind::Direnv,
        source: cwd.path().join(".envrc"),
        root: cwd.path().to_path_buf(),
        vars,
        unset: BTreeSet::from(["REPTERM_PROJECT_ENV_REMOVE".to_owned()]),
        changes: vec![
            EnvChange {
                name: "REPTERM_PROJECT_ENV_TEST".to_owned(),
                value: Some("active-value".to_owned()),
                redacted: false,
            },
            EnvChange {
                name: "REPTERM_PROJECT_ENV_REMOVE".to_owned(),
                value: None,
                redacted: false,
            },
        ],
    };
    let id = tabs
        .add_at_with_env(&ctx, Some(cwd.path().to_path_buf()), false, Some(&loaded))
        .expect("spawn a tab inside the loaded environment");

    let active = tabs.active_environment().expect("loaded environment state");
    assert_eq!(active.kind, ProjectEnvironmentKind::Direnv);
    assert_eq!(active.state, EnvironmentState::Loaded);
    assert_eq!(active.var_count, 1);
    assert_eq!(
        tabs.tab(id).unwrap().panes[0].environment.as_ref(),
        Some(active)
    );

    tabs.tab_mut(id)
        .unwrap()
        .backend_mut()
        .process_command(BackendCommand::Write(
            b"printf 'project-env-%s remove-%s\\n' \"$REPTERM_PROJECT_ENV_TEST\" \"${REPTERM_PROJECT_ENV_REMOVE-unset-marker}\"\n".to_vec(),
        ));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut text = String::new();
    while Instant::now() < deadline {
        text = grid_text(&mut tabs, id);
        if text.contains("project-env-active-value") && text.contains("remove-unset-marker") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        text.contains("project-env-active-value"),
        "new tab did not inherit the loaded environment; grid:\n{text}"
    );
    assert!(
        text.contains("remove-unset-marker"),
        "new tab retained a variable the environment asked to unset; grid:\n{text}"
    );

    tabs.set_active(old_id);
    assert!(
        tabs.active_environment().is_none(),
        "existing tabs must keep their original environment"
    );
}

#[cfg(unix)]
#[test]
fn ssh_tab_passes_the_config_alias_and_marks_connection_failure() {
    use std::os::unix::fs::PermissionsExt;

    let _lock = SSH_ENV_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = tempfile::tempdir().unwrap();
    let args_path = dir.path().join("ssh-args");
    let fake_ssh = dir.path().join("ssh");
    std::fs::write(
        &fake_ssh,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nprintf 'Permission denied (publickey).\\n'\nexit 255\n",
            args_path.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
    let _guard = EnvGuard::set("REPTERM_SSH", &fake_ssh);

    let ctx = egui::Context::default();
    let mut tabs = Tabs::new();
    let host = SshHost {
        alias: "prod".to_owned(),
        host_name: "prod.example.com".to_owned(),
        user: Some("deploy".to_owned()),
        port: Some(2222),
        ..SshHost::default()
    };
    let id = tabs
        .add_ssh(&ctx, &host, false, false)
        .expect("spawn the SSH-backed tab");

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut args = String::new();
    while Instant::now() < deadline {
        args = std::fs::read_to_string(&args_path).unwrap_or_default();
        if !args.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        args.lines().collect::<Vec<_>>(),
        vec!["-t", "-o", "RemoteCommand=none", "prod"]
    );

    // The app applies the backend child exit; simulate that decision here so
    // the failure path is covered without a display or a real SSH server.
    tabs.mark_pane_exited(id, Some(255));
    assert!(!tabs.pane_running(id));
    assert_eq!(
        tabs.pane_title(id),
        Some("deploy@prod.example.com:2222 (SSH connection failed)")
    );
    assert!(!tabs.pane_remote(id).unwrap().connected);
    assert_eq!(tabs.tab_remote(id).unwrap().alias, "prod");

    // The backend may report Exit after ChildExit; the specific failure label
    // must survive the second event.
    tabs.mark_pane_exited(id, None);
    assert_eq!(
        tabs.pane_title(id),
        Some("deploy@prod.example.com:2222 (SSH connection failed)")
    );
    assert!(
        tabs.tab(id).is_some(),
        "remote tab stays open on disconnect"
    );
}

#[cfg(unix)]
#[test]
fn ssh_marker_probe_waits_for_authentication() {
    use std::os::unix::fs::PermissionsExt;

    let _lock = SSH_ENV_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = tempfile::tempdir().unwrap();
    let args_path = dir.path().join("ssh-args");
    let password_path = dir.path().join("ssh-password");
    let probe_path = dir.path().join("ssh-probe");
    let fake_ssh = dir.path().join("ssh");
    // The fake client waits for a password the same way OpenSSH's
    // readpassphrase does. If the probe is written at spawn, it becomes the
    // recorded password instead of reaching the remote shell.
    std::fs::write(
        &fake_ssh,
        format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$@\" > '{args}'\n\
             printf 'demo password: '\n\
             IFS= read -r password\n\
             printf '%s' \"$password\" > '{password}'\n\
             printf 'Authenticated.\\n'\n\
             IFS= read -r probe\n\
             printf '%s\\n' \"$probe\" > '{probe}'\n\
             printf '\\033]2;repterm:shell;%s\\007' '/bin/bash'\n",
            args = args_path.display(),
            password = password_path.display(),
            probe = probe_path.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
    let _guard = EnvGuard::set("REPTERM_SSH", &fake_ssh);

    let ctx = egui::Context::default();
    let mut tabs = Tabs::new();
    let host = SshHost {
        alias: "demo".to_owned(),
        host_name: "demo.example.com".to_owned(),
        ..SshHost::default()
    };
    let id = tabs
        .add_ssh(&ctx, &host, true, true)
        .expect("spawn the SSH-backed tab");

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let text = grid_text(&mut tabs, id);
        if text.contains("demo password:") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "fake ssh never showed a password prompt; grid:\n{text}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // Past the initial probe delay the prompt is still waiting. The probe must
    // stay queued instead of being swallowed by the authentication read.
    let quiet_until = Instant::now() + Duration::from_millis(1600);
    while Instant::now() < quiet_until {
        tabs.pump_remote_probes(Instant::now());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !password_path.exists(),
        "the marker probe was written before authentication"
    );
    assert!(!probe_path.exists());

    tabs.pane_mut(id)
        .unwrap()
        .backend
        .process_command(BackendCommand::Write(b"s3cret\n".to_vec()));

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        tabs.pump_remote_probes(Instant::now());
        if probe_path.exists() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the marker probe was never sent after authentication"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(std::fs::read_to_string(&password_path).unwrap(), "s3cret");
    assert!(std::fs::read_to_string(&probe_path)
        .unwrap()
        .contains("repterm:shell"));
}

#[cfg(unix)]
#[test]
fn raw_output_sink_captures_pty_bytes_and_stops_when_cleared() {
    use std::sync::{Arc, Mutex};

    let ctx = egui::Context::default();
    let cwd = tempfile::tempdir().unwrap();
    let mut tabs = Tabs::new();
    let id = tabs
        .add_at(&ctx, Some(cwd.path().to_path_buf()), false)
        .expect("spawn a shell-backed tab");
    let (cols, rows) = tabs.tab_mut(id).unwrap().backend_mut().terminal_size();
    assert!(cols > 0 && rows > 0);

    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let tx = Arc::new(Mutex::new(tx));
    let sink = Arc::new(move |bytes: &[u8]| {
        if let Ok(tx) = tx.lock() {
            let _ = tx.send(bytes.to_vec());
        }
    });
    tabs.tab_mut(id)
        .unwrap()
        .backend_mut()
        .set_output_sink(Some(sink));
    tabs.tab_mut(id)
        .unwrap()
        .backend_mut()
        .process_command(BackendCommand::Write(
            b"printf 'repterm-record-%s\\n' captured\n".to_vec(),
        ));

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut captured = Vec::new();
    while Instant::now() < deadline {
        while let Ok(chunk) = rx.try_recv() {
            captured.extend_from_slice(&chunk);
        }
        if String::from_utf8_lossy(&captured).contains("repterm-record-captured") {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        String::from_utf8_lossy(&captured).contains("repterm-record-captured"),
        "raw output sink never saw the expected output: {:?}",
        String::from_utf8_lossy(&captured)
    );

    tabs.tab_mut(id)
        .unwrap()
        .backend_mut()
        .set_output_sink(None);
    // Drain whatever was already in flight, then verify new output is not sent.
    while rx.try_recv().is_ok() {}
    tabs.tab_mut(id)
        .unwrap()
        .backend_mut()
        .process_command(BackendCommand::Write(
            b"printf 'repterm-record-%s\\n' after-clear\n".to_vec(),
        ));
    std::thread::sleep(Duration::from_millis(200));
    let mut after = Vec::new();
    while let Ok(chunk) = rx.try_recv() {
        after.extend_from_slice(&chunk);
    }
    assert!(
        !String::from_utf8_lossy(&after).contains("repterm-record-after-clear"),
        "output sink kept capturing after being cleared"
    );
}
