//! Sandbox environment passthrough acceptance check.
//!
//! This lives in its own test binary because it mutates the process-wide
//! environment. Keeping it isolated avoids racing the other sandbox tests that
//! read `PATH`/`HOME` in parallel, following the `agent_audit.rs` pattern.

use repterm::sandbox::SandboxConfig;
use std::path::Path;

#[test]
fn configured_safe_environment_is_passed_through() {
    std::env::set_var("REPTERM_TEST_SANDBOX_ENV", "visible");
    let config = SandboxConfig {
        required: true,
        network: false,
        env: vec![
            "REPTERM_TEST_SANDBOX_ENV".to_owned(),
            "AWS_SECRET_KEY".to_owned(),
        ],
    };
    let wrapped = config
        .wrap_with(
            Path::new("/usr/bin/bwrap"),
            "env",
            Path::new("/repo"),
            "/bin/bash",
        )
        .unwrap();
    assert!(
        wrapped.contains("'REPTERM_TEST_SANDBOX_ENV' 'visible'"),
        "{wrapped}"
    );
    assert!(!wrapped.contains("AWS_SECRET_KEY"), "{wrapped}");
    std::env::remove_var("REPTERM_TEST_SANDBOX_ENV");
}
