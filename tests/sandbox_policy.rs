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
    let wrapped = required().wrap_with(
        Path::new("/usr/bin/bwrap"),
        "cargo test",
        Path::new("/workspace/repo"),
        "/bin/bash",
    );

    // Only the approved workspace is writable; the rest of the host tree is
    // read-only.
    assert!(wrapped.contains("'--ro-bind' '/' '/'"), "{wrapped}");
    assert!(
        wrapped.contains("'--bind' '/workspace/repo' '/workspace/repo'"),
        "{wrapped}"
    );
    // The command cannot see host processes or reach the network by default.
    assert!(wrapped.contains("'--unshare-all'"), "{wrapped}");
    assert!(!wrapped.contains("'--share-net'"), "{wrapped}");
    assert!(wrapped.contains("'--proc' '/proc'"), "{wrapped}");
    assert!(wrapped.contains("'--cap-drop' 'ALL'"), "{wrapped}");
    // The environment starts empty and the home directory is a tmpfs.
    assert!(wrapped.contains("'--clearenv'"), "{wrapped}");
    if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
        if let Ok(home) = std::fs::canonicalize(home) {
            let hidden = if home == Path::new("/tmp") {
                wrapped.contains("'--tmpfs' '/tmp'")
            } else {
                wrapped.contains(&format!("'--tmpfs' '{}'", home.display()))
            };
            assert!(hidden, "{wrapped}");
        }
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
    );
    assert!(wrapped.contains("'--share-net'"), "{wrapped}");
}

#[test]
fn secret_like_environment_names_are_never_passed_through() {
    for name in [
        "AWS_SECRET_ACCESS_KEY",
        "GITHUB_TOKEN",
        "SSH_AUTH_SOCK",
        "DATABASE_PASSWORD",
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
    let wrapped = config.wrap_with(
        Path::new("/usr/bin/bwrap"),
        "cargo test",
        Path::new("/workspace/repo"),
        "/bin/bash",
    );
    assert!(!wrapped.contains("AWS_SECRET_ACCESS_KEY"), "{wrapped}");
}

#[test]
fn bwrap_lookup_requires_an_executable_file() {
    let dir = std::env::temp_dir().join(format!("repterm-sandbox-bin-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let bwrap = dir.join("bwrap");
    std::fs::write(&bwrap, "#!/bin/sh\n").unwrap();

    // A plain file without an executable bit is not accepted.
    assert_eq!(find_bwrap_in(Some(dir.as_os_str())), None);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bwrap, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find_bwrap_in(Some(dir.as_os_str())), Some(bwrap));
    }

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn bubblewrap_confines_writes_when_the_host_supports_it() {
    let SandboxStatus::Ready(bwrap) = required().status() else {
        // Bubblewrap is optional on developer and CI hosts. The pure tests
        // above still pin the command line and fail-closed behavior.
        return;
    };
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("repterm-sandbox-e2e-{}", std::process::id()));
    let workspace = base.join("workspace");
    let outside = base.join("outside.txt");
    std::fs::create_dir_all(&workspace).unwrap();

    // The workspace is writable; its parent is outside the approved directory
    // and must stay read-only even though both are owned by the test user.
    std::env::set_var("REPTERM_SANDBOX_SENTINEL", "must-not-leak");
    let command = "touch inside.txt; touch ../outside.txt 2>/dev/null; \
                   printf '%s' \"${REPTERM_SANDBOX_SENTINEL:-missing}\" > env.txt; echo finished";
    let line = required().wrap_with(&bwrap, command, &workspace, "/bin/sh");
    let output = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(&line)
        .output()
        .expect("could not start the sandbox");

    std::env::remove_var("REPTERM_SANDBOX_SENTINEL");

    if !output.status.success() {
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
