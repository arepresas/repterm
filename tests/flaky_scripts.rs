//! Runs the flaky-test helper shell tests as part of `cargo test`.
//!
//! Linux-only (not plain `unix`) because the helper relies on GNU tools:
//! `chmod --reference`, GNU `sed -E`, and `sort -u` semantics.

#[cfg(target_os = "linux")]
#[test]
fn flaky_helper_scripts() {
    use std::path::PathBuf;
    use std::process::Command;

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let runner = root.join("scripts/ci/flaky-tests/run.sh");
    let status = Command::new("bash")
        .arg(&runner)
        .current_dir(&root)
        .status()
        .expect("could not run scripts/ci/flaky-tests/run.sh");

    assert!(status.success(), "flaky helper tests failed: {status}");
}
