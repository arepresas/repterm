//! Runs the agent helper shell tests as part of `cargo test`.

#[cfg(unix)]
#[test]
fn agent_helper_scripts() {
    use std::path::PathBuf;
    use std::process::Command;

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let runner = root.join("scripts/agent/tests/run.sh");
    let status = Command::new("bash")
        .arg(&runner)
        .current_dir(&root)
        .status()
        .expect("could not run scripts/agent/tests/run.sh");

    assert!(status.success(), "agent helper tests failed: {status}");
}
