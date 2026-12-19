//! Runs the CI helper shell tests as part of `cargo test`.

#[cfg(unix)]
#[test]
fn ci_helper_scripts() {
    use std::path::PathBuf;
    use std::process::Command;

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for runner in [
        "scripts/ci/tests/run.sh",
        "scripts/ci/tests/audit-report.sh",
        "scripts/ci/tests/coverage.sh",
    ] {
        let status = Command::new("bash")
            .arg(root.join(runner))
            .current_dir(&root)
            .status()
            .unwrap_or_else(|error| panic!("could not run {runner}: {error}"));

        assert!(
            status.success(),
            "CI helper tests failed ({runner}): {status}"
        );
    }
}
