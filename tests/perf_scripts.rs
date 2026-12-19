//! Runs the perf helper shell tests as part of `cargo test`.

#[cfg(unix)]
#[test]
fn perf_helper_scripts() {
    use std::path::PathBuf;
    use std::process::Command;

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let runner = root.join("scripts/perf/tests/run.sh");
    let status = Command::new("bash")
        .arg(&runner)
        .current_dir(&root)
        .status()
        .expect("could not run scripts/perf/tests/run.sh");

    assert!(status.success(), "perf helper tests failed: {status}");
}
