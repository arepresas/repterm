//! Layer 2 end-to-end tests: real binary, real PTY, and a GUI smoke run.
//!
//! Every test here is `#[ignore]` so a plain `cargo test` stays fast and works
//! without a display. Run them explicitly with a display server:
//!
//! ```bash
//! REPTERM_E2E=1 xvfb-run -a cargo test --test e2e -- --ignored
//! ```
//!
//! The harness deliberately keeps the coverage gate unchanged: E2E stays out
//! of `scripts/coverage.sh` and out of the default local test run.
//!
//! Dependencies used here:
//! - `assert_cmd` + `predicates` (dev): locate the built binary and assert CLI output.
//! - `libc` (target-specific Unix dependency): drive an interactive shell
//!   through a PTY, including repterm's OSC 133 prompt hooks from `crates/repterm-core/src/shell.rs`.
//! - `tempfile`: throwaway workspace, cwd, and data directories.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use repterm::persistence::{PaneSnapshot, TabSnapshot, Workspace};
use repterm::tabs::PaneTree;
use repterm::tabs::{SplitAxis, Tabs};

/// Slow E2E tests are opt-in even when `--ignored` is passed so a developer
/// cannot accidentally start a GUI or a long PTY session.
fn e2e_enabled() -> bool {
    if std::env::var("REPTERM_E2E").as_deref() == Ok("1") {
        true
    } else {
        eprintln!("skipping E2E test: set REPTERM_E2E=1 and run under xvfb-run");
        false
    }
}

fn wait_for_text(path: &Path, needle: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if std::fs::read_to_string(path).is_ok_and(|text| text.contains(needle)) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

#[test]
#[ignore]
fn binary_help_smoke() {
    if !e2e_enabled() {
        return;
    }
    assert_cmd::Command::cargo_bin("repterm")
        .expect("locate the repterm binary")
        .arg("--help")
        .assert()
        .success()
        .stdout(predicates::str::contains("Usage: repterm"));
}

#[cfg(unix)]
mod pty_session {
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    use std::thread;
    use std::time::{Duration, Instant};

    /// Minimal PTY session for the ignored E2E shell test. This replaces
    /// `expectrl`/`ptyprocess`, whose transitive `nix 0.26` dependency pulled in
    /// the unmaintained `pin-utils` crate (RUSTSEC-2026-0441).
    pub struct PtySession {
        master: OwnedFd,
        child: libc::pid_t,
        output: Vec<u8>,
    }

    impl PtySession {
        pub fn spawn(shell: &str, args: &[&str]) -> io::Result<Self> {
            let mut master: libc::c_int = -1;
            let pid = unsafe {
                libc::forkpty(
                    &mut master,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if pid < 0 {
                return Err(io::Error::last_os_error());
            }
            if pid == 0 {
                let _ = Command::new(shell).args(args).exec();
                unsafe { libc::_exit(127) };
            }
            let flags = unsafe { libc::fcntl(master, libc::F_GETFL) };
            if flags < 0
                || unsafe { libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
            {
                let err = io::Error::last_os_error();
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                    libc::close(master);
                    libc::waitpid(pid, std::ptr::null_mut(), 0);
                }
                return Err(err);
            }
            Ok(Self {
                master: unsafe { OwnedFd::from_raw_fd(master) },
                child: pid,
                output: Vec::new(),
            })
        }

        pub fn send_line(&mut self, line: &str) -> io::Result<()> {
            let data = format!("{line}\n");
            let mut bytes = data.as_bytes();
            while !bytes.is_empty() {
                let written = unsafe {
                    libc::write(self.master.as_raw_fd(), bytes.as_ptr().cast(), bytes.len())
                };
                if written > 0 {
                    bytes = &bytes[written as usize..];
                    continue;
                }
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if err.kind() == io::ErrorKind::WouldBlock {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                return Err(err);
            }
            Ok(())
        }

        pub fn expect(&mut self, needle: &str) {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut buf = [0u8; 4096];
            loop {
                if String::from_utf8_lossy(&self.output).contains(needle) {
                    return;
                }
                let read = unsafe {
                    libc::read(self.master.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len())
                };
                if read > 0 {
                    self.output.extend_from_slice(&buf[..read as usize]);
                    continue;
                }
                if read == 0 {
                    panic!(
                        "PTY closed before {needle:?}; output: {}",
                        String::from_utf8_lossy(&self.output)
                    );
                }
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::WouldBlock
                    && err.kind() != io::ErrorKind::Interrupted
                {
                    panic!("read PTY failed: {err}");
                }
                if Instant::now() >= deadline {
                    panic!(
                        "timed out waiting for {needle:?}; output: {}",
                        String::from_utf8_lossy(&self.output)
                    );
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
    }

    impl Drop for PtySession {
        fn drop(&mut self) {
            unsafe {
                libc::kill(self.child, libc::SIGKILL);
                libc::waitpid(self.child, std::ptr::null_mut(), 0);
            }
        }
    }
}

#[cfg(unix)]
#[test]
#[ignore]
fn shell_echo_roundtrip_and_osc_hooks() {
    if !e2e_enabled() {
        return;
    }

    let events_dir = tempfile::tempdir().unwrap();
    let events = events_dir.path().join("osc-events");
    let shell = repterm::shell::resolve_shell(Some("/bin/bash"));
    let setup = repterm::shell::notification_setup_command(&shell, &events)
        .expect("bash has OSC 133 prompt hooks");

    let mut session = pty_session::PtySession::spawn(&shell, &["--noprofile", "--norc", "-i"])
        .expect("spawn an interactive bash under a PTY");
    session.send_line(&setup).expect("install prompt hooks");
    // The setup line itself completes through the freshly installed hooks.
    // Drop its markers so the assertions below only cover the tested command.
    assert!(
        wait_for_text(&events, "133;D;0"),
        "hook setup did not finish: {}",
        events.display()
    );
    std::fs::remove_file(&events).ok();
    // The literal command must not contain the token we expect, otherwise the
    // PTY echo of the command line would satisfy the expectation by itself.
    session
        .send_line("printf 'repterm-e2e-%s\\n' ok")
        .expect("send echo command");
    session.expect("repterm-e2e-ok");

    assert!(
        wait_for_text(&events, "133;C;"),
        "shell hooks never emitted a command-start marker: {}",
        events.display()
    );
    assert!(
        wait_for_text(&events, "133;D;0"),
        "shell hooks never emitted a successful command-end marker: {}",
        events.display()
    );
}

#[test]
#[ignore]
fn tab_spawn_split_and_close() {
    if !e2e_enabled() {
        return;
    }
    let ctx = egui::Context::default();
    let cwd = tempfile::tempdir().unwrap();
    let mut tabs = Tabs::new();

    let id = tabs
        .add_at(&ctx, Some(cwd.path().to_path_buf()), false)
        .expect("spawn a tab");
    assert!(tabs
        .split(&ctx, SplitAxis::Vertical, None, false)
        .expect("split the tab"));
    let pane_ids: Vec<u64> = tabs
        .tab(id)
        .unwrap()
        .panes
        .iter()
        .map(|pane| pane.backend.id)
        .collect();
    assert_eq!(pane_ids.len(), 2);

    tabs.close_pane(pane_ids[1]);
    assert_eq!(tabs.tab(id).unwrap().panes.len(), 1);
    tabs.close_pane(pane_ids[0]);
    assert!(tabs.is_empty());
    assert_eq!(tabs.active(), None);
}

#[test]
#[ignore]
fn session_restore_smoke() {
    if !e2e_enabled() {
        return;
    }
    let ctx = egui::Context::default();
    let cwd = tempfile::tempdir().unwrap();
    let workspace = Workspace {
        tabs: vec![
            TabSnapshot {
                cwd: Some(cwd.path().to_string_lossy().into_owned()),
                title: Some("restored".to_owned()),
                panes: vec![
                    PaneSnapshot {
                        cwd: Some(cwd.path().to_string_lossy().into_owned()),
                        title: Some("one".to_owned()),
                        ..PaneSnapshot::default()
                    },
                    PaneSnapshot {
                        cwd: Some(cwd.path().to_string_lossy().into_owned()),
                        title: Some("two".to_owned()),
                        ..PaneSnapshot::default()
                    },
                ],
                layout: PaneTree::even_split(SplitAxis::Horizontal, 2),
                active_pane: 1,
            },
            TabSnapshot {
                cwd: Some(cwd.path().to_string_lossy().into_owned()),
                title: Some("second".to_owned()),
                panes: vec![PaneSnapshot {
                    cwd: Some(cwd.path().to_string_lossy().into_owned()),
                    title: Some("three".to_owned()),
                    ..PaneSnapshot::default()
                }],
                layout: PaneTree::pane(0),
                ..TabSnapshot::default()
            },
        ],
        active_tab: 1,
    };

    let mut tabs = Tabs::new();
    tabs.restore(&ctx, &workspace, false)
        .expect("restore the saved layout");
    let ids = tabs.ids();
    assert_eq!(ids.len(), 2);
    assert_eq!(tabs.active(), Some(ids[1]));
    assert_eq!(tabs.tab(ids[0]).unwrap().panes.len(), 2);
    assert_eq!(
        tabs.tab(ids[0]).unwrap().layout,
        PaneTree::even_split(SplitAxis::Horizontal, 2)
    );
    assert_eq!(tabs.title(ids[0]), Some("two"));
    assert_eq!(tabs.tab_cwd(ids[0]), Some(cwd.path()));
}

#[test]
#[ignore]
fn gui_smoke_keeps_the_window_alive() {
    if !e2e_enabled() {
        return;
    }
    let data = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let binary: PathBuf = assert_cmd::cargo::cargo_bin("repterm");
    let mut child = std::process::Command::new(binary)
        .env("XDG_DATA_HOME", data.path())
        .env("XDG_CONFIG_HOME", config.path())
        .args(["--workspace", "e2e-smoke"])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn the repterm GUI");

    // A successful launch opens a window and stays in the event loop. Poll for
    // a bounded window so an early crash fails instead of being killed after a
    // sleep and counted as a pass. Limitation: this only proves the process
    // stayed alive; a hang before window creation also passes, so combine it
    // with the Layer 1 PTY round-trip (`tests/tabs_e2e.rs`) for real coverage.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut exited = None;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("poll the GUI process") {
            exited = Some(status);
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    if let Some(status) = exited {
        let output = child.wait_with_output().expect("read GUI output");
        let stderr = String::from_utf8_lossy(&output.stderr);
        // Minimal containers can provide xvfb but omit winit's X11 keyboard
        // library. Skip there so the harness still runs everywhere else.
        if stderr.contains("libxkbcommon-x11")
            && (stderr.contains("could not be loaded")
                || stderr.contains("cannot open shared object file"))
        {
            eprintln!("skipping GUI smoke ({status}): missing X11 system library:\n{stderr}");
            return;
        }
        // Headless runners without a GPU can fail to create a wgpu surface
        // even under xvfb. The other Layer 2 tests still cover the binary,
        // PTY, and tab/session paths there; only the window smoke is skipped.
        if std::env::var("REPTERM_E2E_ALLOW_NO_SURFACE").as_deref() == Ok("1")
            && (stderr.contains("Failed to create surface")
                || stderr.contains("FailedToCreateSurfaceForAnyBackend"))
        {
            eprintln!("skipping GUI smoke ({status}): no wgpu surface available:\n{stderr}");
            return;
        }
        panic!("repterm exited during the GUI smoke run: {status}\n{stderr}");
    }

    child.kill().ok();
    child.wait().ok();
}
