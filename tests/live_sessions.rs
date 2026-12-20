//! Headless integration tests for opt-in tmux-backed live sessions.
//!
//! Real tmux tests use an isolated per-test runtime directory and are skipped
//! when tmux is not installed so `cargo test` stays portable.

use repterm::live_session::{
    find_tmux_in, new_session_name, LiveSession, LiveSessionHost, LiveSessionState, RestoreDecision,
};
use repterm::persistence::{PaneSnapshot, TabSnapshot, Workspace};
use repterm::tabs::{PaneTree, Tabs};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn unique_seed() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0)
        ^ ((std::process::id() as u64) << 32)
}

struct TestHost {
    host: LiveSessionHost,
    base: PathBuf,
}

impl TestHost {
    fn new() -> Option<Self> {
        let detected = LiveSessionHost::detect().ok()?;
        let base = std::env::temp_dir().join(format!(
            "repterm-live-integration-{}-{:016x}",
            std::process::id(),
            unique_seed()
        ));
        std::fs::create_dir_all(&base).ok()?;
        let host = LiveSessionHost::with_runtime_base(
            detected.tmux_binary().to_path_buf(),
            base.clone(),
            detected.uid(),
        );
        Some(Self { host, base })
    }
}

impl Drop for TestHost {
    fn drop(&mut self) {
        // Kill any leftover test server, then remove the isolated runtime.
        let _ = std::process::Command::new(self.host.tmux_binary())
            .args(["-L", self.host.socket_name(), "kill-server"])
            .env("TMUX_TMPDIR", self.host.runtime_dir())
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .output();
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

#[cfg(unix)]
#[test]
fn live_session_lifecycle_attaches_detached_and_recovers_missing() {
    if find_tmux_in(std::env::var_os("PATH").as_deref()).is_none() {
        return;
    }
    let Some(test) = TestHost::new() else {
        return;
    };
    let uid = test.host.uid();
    let session = LiveSession::new(new_session_name(uid, unique_seed()));
    let args = vec!["-c".to_owned(), "exec sleep 30".to_owned()];
    test.host
        .create_session(
            &session,
            Some(&test.base),
            "/bin/sh",
            &args,
            &HashMap::new(),
            &[],
        )
        .unwrap();

    assert_eq!(
        test.host.inspect(&session).unwrap(),
        LiveSessionState::Detached
    );

    let attach = test.host.attach_command(&session).unwrap();
    assert_eq!(attach.program, test.host.tmux_binary());
    assert_eq!(
        attach.args,
        vec![
            "-L".to_owned(),
            test.host.socket_name().to_owned(),
            "attach-session".to_owned(),
            "-t".to_owned(),
            session.name.clone()
        ]
    );
    assert_eq!(
        attach.env,
        vec![(
            "TMUX_TMPDIR".to_owned(),
            test.host.runtime_dir().to_string_lossy().into_owned()
        )]
    );

    // The dedicated runtime directory and socket are private to this user.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let runtime = std::fs::metadata(test.host.runtime_dir()).unwrap();
        assert_eq!(runtime.permissions().mode() & 0o777, 0o700);
        let socket = std::fs::metadata(test.host.socket_path()).unwrap();
        assert_eq!(socket.permissions().mode() & 0o077, 0);
    }

    test.host.kill_session(&session).unwrap();
    assert_eq!(
        test.host.inspect(&session).unwrap(),
        LiveSessionState::Missing
    );
    // Killing a dead session is idempotent.
    test.host.kill_session(&session).unwrap();
}

#[cfg(unix)]
#[test]
fn live_session_environment_is_scoped_per_session() {
    if find_tmux_in(std::env::var_os("PATH").as_deref()).is_none() {
        return;
    }
    let Some(test) = TestHost::new() else {
        return;
    };
    let uid = test.host.uid();
    let first_path = test.base.join("first.env");
    let second_path = test.base.join("second.env");
    let capture_env = |path: &std::path::Path| {
        vec![
            "-c".to_owned(),
            "printf '%s' \"${REPTERM_LIVE_TEST_ENV-unset}\" > \"$1\"; exec sleep 30".to_owned(),
            "sh".to_owned(),
            path.to_string_lossy().into_owned(),
        ]
    };
    let first = LiveSession::new(new_session_name(uid, unique_seed()));
    let second = LiveSession::new(new_session_name(uid, unique_seed()));
    let mut env = HashMap::new();
    env.insert("REPTERM_LIVE_TEST_ENV".to_owned(), "first".to_owned());
    test.host
        .create_session(
            &first,
            Some(&test.base),
            "/bin/sh",
            &capture_env(&first_path),
            &env,
            &[],
        )
        .unwrap();
    test.host
        .create_session(
            &second,
            Some(&test.base),
            "/bin/sh",
            &capture_env(&second_path),
            &HashMap::new(),
            &[],
        )
        .unwrap();

    let mut first_value = String::new();
    let mut second_value = String::new();
    for _ in 0..100 {
        first_value = std::fs::read_to_string(&first_path).unwrap_or_default();
        second_value = std::fs::read_to_string(&second_path).unwrap_or_default();
        if !first_value.is_empty() && !second_value.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(first_value, "first");
    // A later session on the already-running server must not inherit the
    // first session's project environment.
    assert_eq!(second_value, "unset");
    test.host.kill_session(&first).unwrap();
    test.host.kill_session(&second).unwrap();
}

#[cfg(unix)]
#[test]
fn live_session_preserves_tmux_pane_identity_and_terminal_variables() {
    if find_tmux_in(std::env::var_os("PATH").as_deref()).is_none() {
        return;
    }
    let Some(test) = TestHost::new() else {
        return;
    };
    let uid = test.host.uid();
    let capture_path = test.base.join("pane-env.txt");
    let session = LiveSession::new(new_session_name(uid, unique_seed()));
    let args = vec![
        "-c".to_owned(),
        "printf '%s|%s|%s' \"$TERM\" \"${TMUX:+set}\" \"${TMUX_PANE:+set}\" > \"$1\"; exec sleep 30"
            .to_owned(),
        "sh".to_owned(),
        capture_path.to_string_lossy().into_owned(),
    ];
    // TERM from the repterm process must not overwrite tmux's pane TERM.
    let mut env = HashMap::new();
    env.insert("TERM".to_owned(), "repterm-stale-term".to_owned());
    test.host
        .create_session(&session, Some(&test.base), "/bin/sh", &args, &env, &[])
        .unwrap();
    let mut captured = String::new();
    for _ in 0..100 {
        captured = std::fs::read_to_string(&capture_path).unwrap_or_default();
        if !captured.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let fields: Vec<&str> = captured.split('|').collect();
    assert_eq!(fields.len(), 3);
    assert!(!fields[0].is_empty());
    assert_ne!(fields[0], "repterm-stale-term");
    assert_eq!(fields[1], "set");
    assert_eq!(fields[2], "set");
    test.host.kill_session(&session).unwrap();
}

#[cfg(unix)]
#[test]
fn live_session_restart_refreshes_changed_and_removed_baseline_variables() {
    if find_tmux_in(std::env::var_os("PATH").as_deref()).is_none() {
        return;
    }
    let Some(test) = TestHost::new() else {
        return;
    };
    let uid = test.host.uid();
    let first_path = test.base.join("restart-first.env");
    let second_path = test.base.join("restart-second.env");
    let capture_env = |path: &std::path::Path| {
        vec![
            "-c".to_owned(),
            "printf '%s|%s' \"${REPTERM_LIVE_BASELINE-unset}\" \"${REPTERM_LIVE_REMOVED-unset}\" > \"$1\"; exec sleep 30"
                .to_owned(),
            "sh".to_owned(),
            path.to_string_lossy().into_owned(),
        ]
    };
    let first = LiveSession::new(new_session_name(uid, unique_seed()));
    let mut first_env = HashMap::new();
    first_env.insert("REPTERM_LIVE_BASELINE".to_owned(), "old".to_owned());
    first_env.insert("REPTERM_LIVE_REMOVED".to_owned(), "stale".to_owned());
    test.host
        .create_session(
            &first,
            Some(&test.base),
            "/bin/sh",
            &capture_env(&first_path),
            &first_env,
            &[],
        )
        .unwrap();
    let mut first_value = String::new();
    for _ in 0..100 {
        first_value = std::fs::read_to_string(&first_path).unwrap_or_default();
        if !first_value.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(first_value, "old|stale");

    // Simulate variables left in the private server's global environment by an
    // older repterm process.
    for (key, value) in [
        ("REPTERM_LIVE_BASELINE", "stale-old"),
        ("REPTERM_LIVE_REMOVED", "stale"),
    ] {
        let output = std::process::Command::new(test.host.tmux_binary())
            .args([
                "-L",
                test.host.socket_name(),
                "set-environment",
                "-g",
                key,
                value,
            ])
            .env("TMUX_TMPDIR", test.host.runtime_dir())
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .output()
            .unwrap();
        assert!(output.status.success());
    }

    let second = LiveSession::new(new_session_name(uid, unique_seed()));
    let mut second_env = HashMap::new();
    second_env.insert("REPTERM_LIVE_BASELINE".to_owned(), "new".to_owned());
    test.host
        .create_session(
            &second,
            Some(&test.base),
            "/bin/sh",
            &capture_env(&second_path),
            &second_env,
            &[],
        )
        .unwrap();
    let mut second_value = String::new();
    for _ in 0..100 {
        second_value = std::fs::read_to_string(&second_path).unwrap_or_default();
        if !second_value.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(second_value, "new|unset");
    test.host.kill_session(&first).unwrap();
    test.host.kill_session(&second).unwrap();
}

#[cfg(unix)]
#[test]
fn restore_reattaches_a_detached_live_session_to_its_tab() {
    let Some(default_host) = LiveSessionHost::detect().ok() else {
        return;
    };
    let cwd = std::env::temp_dir();
    let session = LiveSession::new(new_session_name(default_host.uid(), unique_seed()));
    let args = vec!["-c".to_owned(), "exec sleep 30".to_owned()];
    if default_host
        .create_session(&session, Some(&cwd), "/bin/sh", &args, &HashMap::new(), &[])
        .is_err()
    {
        return;
    }
    let workspace = Workspace {
        tabs: vec![TabSnapshot {
            cwd: Some(cwd.to_string_lossy().into_owned()),
            title: Some("live".to_owned()),
            panes: vec![PaneSnapshot {
                cwd: Some(cwd.to_string_lossy().into_owned()),
                title: Some("live".to_owned()),
                live_session: Some(session.clone()),
                ..PaneSnapshot::default()
            }],
            layout: PaneTree::pane(0),
            active_pane: 0,
        }],
        active_tab: 0,
    };
    let ctx = egui::Context::default();
    let mut tabs = Tabs::new();
    tabs.set_live_sessions(true);
    tabs.restore(&ctx, &workspace, false)
        .expect("restore should attach to the detached session");
    let ids = tabs.ids();
    assert_eq!(ids.len(), 1);
    let pane_id = tabs.active_pane_id().unwrap();
    assert_eq!(tabs.pane_live_session(pane_id), Some(&session));
    // Dropping the attach client detaches without terminating the session.
    tabs.clear();
    assert_eq!(
        default_host.inspect(&session).unwrap(),
        LiveSessionState::Detached
    );
    default_host.kill_session(&session).unwrap();
    let _ = default_host.inspect(&session);
}

#[cfg(unix)]
#[test]
fn layout_only_restore_never_attaches_when_opt_in_is_off() {
    let Some(default_host) = LiveSessionHost::detect().ok() else {
        return;
    };
    let cwd = std::env::temp_dir();
    let session = LiveSession::new(new_session_name(default_host.uid(), unique_seed()));
    let args = vec!["-c".to_owned(), "exec sleep 30".to_owned()];
    if default_host
        .create_session(&session, Some(&cwd), "/bin/sh", &args, &HashMap::new(), &[])
        .is_err()
    {
        return;
    }
    let workspace = Workspace {
        tabs: vec![TabSnapshot {
            cwd: Some(cwd.to_string_lossy().into_owned()),
            panes: vec![PaneSnapshot {
                cwd: Some(cwd.to_string_lossy().into_owned()),
                live_session: Some(session.clone()),
                ..PaneSnapshot::default()
            }],
            layout: PaneTree::pane(0),
            active_pane: 0,
            ..TabSnapshot::default()
        }],
        active_tab: 0,
    };
    let ctx = egui::Context::default();
    let mut tabs = Tabs::new();
    // Live sessions are opt-in; default restore remains layout-only.
    tabs.restore(&ctx, &workspace, false).unwrap();
    let pane_id = tabs.active_pane_id().unwrap();
    assert_eq!(tabs.pane_live_session(pane_id), None);
    // The untouched saved session still exists and is detached.
    assert_eq!(
        default_host.inspect(&session).unwrap(),
        LiveSessionState::Detached
    );
    tabs.clear();
    default_host.kill_session(&session).unwrap();
}

#[test]
fn restore_decision_is_explicit_for_foreign_attached_and_dead_sessions() {
    let saved = LiveSession::new(new_session_name(1000, 9));
    assert_eq!(
        repterm::live_session::restore_decision(
            Some(&saved),
            1000,
            Some(&LiveSessionState::Attached { clients: 1 })
        ),
        RestoreDecision::Conflict { clients: 1 }
    );
    assert_eq!(
        repterm::live_session::restore_decision(
            Some(&saved),
            1001,
            Some(&LiveSessionState::Detached)
        ),
        RestoreDecision::LayoutOnly
    );
}
