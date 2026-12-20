//! Security acceptance checks for the opt-in agent kernel sandbox.
//!
//! These tests do not require a real Bubblewrap install: they assert the
//! command line that would run and the fail-closed behavior when the sandbox is
//! required but unavailable.

use repterm::sandbox::{find_bwrap_in, is_safe_env_name, SandboxConfig, SandboxStatus};
use std::path::{Path, PathBuf};

fn required() -> SandboxConfig {
    SandboxConfig {
        required: true,
        network: false,
        env: Vec::new(),
    }
}

/// Bubblewrap can fail to create namespaces on hosts that do not allow
/// unprivileged user namespaces. Only those specific errors may skip the live
/// assertion; any other failure is a regression in the flags or mounts.
fn is_known_host_limitation(output: &std::process::Output) -> bool {
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    [
        "creating new namespace failed",
        "no permissions to creating new namespace",
        "can't create new user namespace",
        "setting up uid map",
        "unprivileged user namespaces",
        "user namespaces are not allowed",
        // An older/unsupported bwrap rejects flags such as --disable-userns
        // before it even tries to create a namespace.
        "unknown option",
        "invalid option",
    ]
    .iter()
    .any(|marker| stderr.contains(marker))
}

#[test]
fn disabled_sandbox_is_a_passthrough() {
    let config = SandboxConfig::default();
    assert_eq!(config.status(), SandboxStatus::Disabled);
    assert_eq!(
        config
            .wrap("cargo test", Path::new("/repo"), "/bin/bash")
            .unwrap(),
        "cargo test"
    );
}

#[test]
fn required_sandbox_fails_closed_when_unavailable() {
    let error = required()
        .wrap_with_status(
            SandboxStatus::Unavailable("bubblewrap (bwrap) was not found on PATH".to_owned()),
            "cargo test",
            Path::new("/repo"),
            "/bin/bash",
        )
        .unwrap_err();
    assert!(error.to_string().contains("not found"), "{error}");
}

#[test]
fn sandbox_restricts_writes_network_home_environment_and_pids() {
    let wrapped = required()
        .wrap_with(
            Path::new("/usr/bin/bwrap"),
            "cargo test",
            Path::new("/workspace/repo"),
            "/bin/bash",
        )
        .unwrap();

    // Only the approved workspace is writable; the rest of the host tree is
    // read-only.
    assert!(wrapped.contains("'--ro-bind' '/' '/'"), "{wrapped}");
    assert!(
        wrapped.contains("'--bind' '/workspace/repo' '/workspace/repo'"),
        "{wrapped}"
    );
    // The command cannot see host processes or reach the network, and it
    // cannot attach to or inject keystrokes into the user's terminal.
    assert!(wrapped.contains("'--unshare-all'"), "{wrapped}");
    assert!(wrapped.contains("'--unshare-user'"), "{wrapped}");
    assert!(wrapped.contains("'--disable-userns'"), "{wrapped}");
    assert!(!wrapped.contains("'--share-net'"), "{wrapped}");
    assert!(!wrapped.contains("'--new-session'"), "{wrapped}");
    assert!(wrapped.contains("'--proc' '/proc'"), "{wrapped}");
    assert!(wrapped.contains("'--cap-drop' 'ALL'"), "{wrapped}");
    // Host runtime sockets under /run are hidden with a bounded tmpfs.
    assert!(wrapped.contains("'--tmpfs' '/run'"), "{wrapped}");
    assert!(
        wrapped.contains("'--size' '67108864' '--tmpfs' '/tmp'"),
        "{wrapped}"
    );
    // The environment starts empty and the home directory is a tmpfs.
    assert!(wrapped.contains("'--clearenv'"), "{wrapped}");
    if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
        if let Ok(home) = std::fs::canonicalize(home) {
            if home != Path::new("/") {
                let hidden = if home.starts_with("/tmp") {
                    wrapped.contains("'--tmpfs' '/tmp'")
                } else {
                    wrapped.contains(&format!("'--tmpfs' '{}'", home.display()))
                };
                assert!(hidden, "{wrapped}");
            }
        }
    }
}

#[test]
fn workspace_bind_does_not_re_expose_masked_runtime_paths() {
    let wrapped = required()
        .wrap_with(
            Path::new("/usr/bin/bwrap"),
            "ls",
            Path::new("/"),
            "/bin/bash",
        )
        .unwrap();
    let bind = wrapped.find("'--bind' '/' '/'").expect("workspace bind");
    for flag in [
        "'--tmpfs' '/tmp'",
        "'--tmpfs' '/run'",
        "'--dev' '/dev'",
        "'--proc' '/proc'",
    ] {
        let mask = wrapped.rfind(flag).unwrap_or_else(|| panic!("{flag}"));
        assert!(
            mask > bind,
            "{flag} must follow the workspace bind: {wrapped}"
        );
    }
}

#[test]
fn runtime_paths_are_rejected_as_workspaces() {
    for path in [
        "/tmp",
        "/run",
        "/var/run",
        "/dev",
        "/dev/shm",
        "/proc",
        "/proc/self",
        "/sys",
        "/sys/kernel",
    ] {
        let error = required()
            .wrap_with(
                Path::new("/usr/bin/bwrap"),
                "ls",
                Path::new(path),
                "/bin/bash",
            )
            .unwrap_err();
        assert!(error.to_string().contains("workspace"), "{path}: {error}");
    }
}

#[test]
fn network_is_shared_only_when_explicitly_allowed() {
    let wrapped = SandboxConfig {
        network: true,
        ..required()
    }
    .wrap_with(
        Path::new("/usr/bin/bwrap"),
        "curl https://example.test",
        Path::new("/workspace/repo"),
        "/bin/bash",
    )
    .unwrap();
    assert!(wrapped.contains("'--share-net'"), "{wrapped}");
    // The masked `/run` usually holds the resolved `/etc/resolv.conf`; when
    // network access is allowed the file is bound back so DNS keeps working.
    if let Ok(resolv) = std::fs::canonicalize("/etc/resolv.conf") {
        if resolv.starts_with("/run") {
            let bind = format!("'--ro-bind' '{}' '{}'", resolv.display(), resolv.display());
            assert!(wrapped.contains(&bind), "{wrapped}");
        }
    }
}

#[test]
fn secret_like_environment_names_are_never_passed_through() {
    for name in [
        "AWS_SECRET_ACCESS_KEY",
        "AWS_ACCESS_KEY_ID",
        "MYSQL_PWD",
        "GITHUB_TOKEN",
        "SSH_AUTH_SOCK",
        "DATABASE_PASSWORD",
        "DB_PASS",
        "SSH_PASSPHRASE",
        "AWS_CREDS",
        "GITHUB_PAT",
        "MY_API_KEY",
        "LD_PRELOAD",
        "BASH_ENV",
        "PATH",
    ] {
        assert!(!is_safe_env_name(name), "{name}");
    }
    assert!(is_safe_env_name("CARGO_HOME"));
    assert!(is_safe_env_name("NO_COLOR"));

    let config = SandboxConfig {
        env: vec!["AWS_SECRET_ACCESS_KEY".to_owned(), "CARGO_HOME".to_owned()],
        ..required()
    };
    let wrapped = config
        .wrap_with(
            Path::new("/usr/bin/bwrap"),
            "cargo test",
            Path::new("/workspace/repo"),
            "/bin/bash",
        )
        .unwrap();
    assert!(!wrapped.contains("AWS_SECRET_ACCESS_KEY"), "{wrapped}");
}

#[test]
fn bwrap_lookup_requires_a_trusted_executable() {
    let dir = std::env::temp_dir().join(format!("repterm-sandbox-bin-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let bwrap = dir.join("bwrap");
    std::fs::write(&bwrap, "#!/bin/sh\n").unwrap();

    // A plain file without an executable bit is not accepted.
    assert_eq!(find_bwrap_in(Some(dir.as_os_str())), None);

    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // A group/world-writable launcher can be replaced by a sandboxed
        // command, so it is never trusted, even when the test runs as root.
        std::fs::set_permissions(&bwrap, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(find_bwrap_in(Some(dir.as_os_str())), None);

        std::fs::set_permissions(&bwrap, std::fs::Permissions::from_mode(0o755)).unwrap();
        let root_owned = std::fs::metadata(&bwrap).unwrap().uid() == 0;
        let found = find_bwrap_in(Some(dir.as_os_str()));
        if root_owned {
            assert_eq!(found, Some(bwrap));
        } else {
            // A user-owned `bwrap` is writable by the agent command itself.
            assert_eq!(found, None);
        }
    }

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn relative_path_entries_are_not_searched_for_bwrap() {
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("repterm-sandbox-relative-{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();
    let bwrap = base.join("bwrap");
    std::fs::write(&bwrap, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bwrap, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let Ok(cwd) = std::env::current_dir() else {
        std::fs::remove_dir_all(&base).ok();
        return;
    };
    if let Ok(relative) = base.strip_prefix(&cwd) {
        assert_eq!(find_bwrap_in(Some(relative.as_os_str())), None);
    }
    std::fs::remove_dir_all(&base).ok();
}

#[test]
fn bubblewrap_confines_writes_when_the_host_supports_it() {
    let SandboxStatus::Ready(bwrap) = required().status() else {
        // Bubblewrap is optional on developer and CI hosts. The pure tests
        // above still pin the command line and fail-closed behavior.
        return;
    };
    // Use a writable host path outside $HOME, /tmp, /run, /dev, /proc and
    // /sys. A path under CARGO_TARGET_TMPDIR may sit under $HOME, whose tmpfs
    // would absorb the write and hide a re-exposed workspace bind.
    let base =
        PathBuf::from("/var/tmp").join(format!("repterm-sandbox-e2e-{}", std::process::id()));
    if std::fs::create_dir_all(&base).is_err() {
        eprintln!("skipping live sandbox assertion: /var/tmp is not writable");
        return;
    }
    let workspace = base.join("workspace");
    let outside = base.join("outside.txt");
    std::fs::create_dir_all(&workspace).unwrap();

    // The workspace is writable; its parent is outside the approved directory
    // and must stay read-only even though both are owned by the test user. The
    // sentinel is set only on the child process so it does not race other tests.
    let command = "touch inside.txt; \
                   if touch ../outside.txt 2>/dev/null; then echo outside-writable; else echo outside-blocked; fi; \
                   printf '%s' \"${REPTERM_SANDBOX_SENTINEL:-missing}\" > env.txt; echo finished";
    let line = required()
        .wrap_with(&bwrap, command, &workspace, "/bin/sh")
        .unwrap();
    let output = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(&line)
        .env("REPTERM_SANDBOX_SENTINEL", "must-not-leak")
        .output()
        .expect("could not start the sandbox");

    if !output.status.success() {
        if !is_known_host_limitation(&output) {
            panic!("bwrap failed: {}", String::from_utf8_lossy(&output.stderr));
        }
        // Namespace setup can be denied in containers even when bwrap is
        // installed. That is a host limitation, and the real application would
        // report the failure and not run the command.
        eprintln!(
            "skipping live sandbox assertion: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        std::fs::remove_dir_all(&base).ok();
        return;
    }

    assert!(workspace.join("inside.txt").exists());
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("outside-blocked"),
        "the in-sandbox write to the read-only parent must fail: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(!outside.exists(), "a write escaped the approved workspace");
    assert_eq!(
        std::fs::read_to_string(workspace.join("env.txt")).unwrap(),
        "missing",
        "the sandbox must not inherit the host environment"
    );
    std::fs::remove_dir_all(&base).ok();
}

#[test]
fn approval_label_distinguishes_sandboxed_and_unsandboxed() {
    assert_eq!(
        SandboxConfig::default().label(),
        "off (runs unsandboxed as your user)"
    );
    let ready = SandboxStatus::Ready(std::path::PathBuf::from("/usr/bin/bwrap"));
    assert_eq!(ready.label(false), "bubblewrap (network blocked)");
    assert_eq!(ready.label(true), "bubblewrap (network allowed)");
    assert!(SandboxStatus::Unavailable("missing".to_owned())
        .label(false)
        .contains("will not run"));
}

#[cfg(unix)]
#[test]
fn sandboxed_process_group_receives_cancellation_signal() {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let SandboxStatus::Ready(bwrap) = required().status() else {
        return;
    };
    let base = std::path::PathBuf::from("/var/tmp")
        .join(format!("repterm-sandbox-cancel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let workspace = base.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let ready = workspace.join("ready");
    let signal = workspace.join("signal");
    let inner = format!(
        "trap \"builtin printf signal > {}; exit 42\" INT TERM; builtin printf ready > {}; while :; do sleep 1; done",
        signal.display(),
        ready.display()
    );
    let command = format!(
        "exec /usr/bin/env --default-signal=INT --default-signal=TERM /bin/sh -c '{inner}'"
    );
    let wrapped = required()
        .wrap_with(&bwrap, &command, &workspace, "/bin/sh")
        .expect("wrap sandbox");
    assert!(!wrapped.contains("--new-session"), "{wrapped}");
    let mut child = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(format!("trap '' INT TERM; {wrapped}"))
        .process_group(0)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() && Instant::now() < deadline {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if !ready.exists() {
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&base);
        return;
    }

    let pid = child.id() as i32;
    assert_eq!(unsafe { libc::kill(-pid, libc::SIGINT) }, 0);
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(&base);
            panic!("sandboxed command did not exit after process-group SIGINT");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let signal_deadline = Instant::now() + Duration::from_secs(2);
    while !signal.exists() && Instant::now() < signal_deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let signal_seen = signal.exists();
    let _ = std::fs::remove_dir_all(&base);
    assert!(
        signal_seen,
        "SIGINT did not reach the sandboxed command (status: {status:?})"
    );
}
