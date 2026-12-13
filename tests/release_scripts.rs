//! Runs the release helper shell tests as part of `cargo test`.

#[cfg(unix)]
#[test]
fn release_helper_scripts() {
    use std::path::PathBuf;
    use std::process::Command;

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for runner in [
        "scripts/release/tests/run.sh",
        "scripts/release/tests/sbom-sign.sh",
    ] {
        let status = Command::new("bash")
            .arg(root.join(runner))
            .current_dir(&root)
            .status()
            .unwrap_or_else(|error| panic!("could not run {runner}: {error}"));

        assert!(
            status.success(),
            "release helper tests failed ({runner}): {status}"
        );
    }
}
