//! Verify the headless `--help` path the perf smoke test relies on.

#[test]
fn help_exits_zero() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_repterm"))
        .arg("--help")
        .output()
        .expect("could not run repterm --help");

    assert!(
        out.status.success(),
        "repterm --help failed: {}",
        out.status
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Usage: repterm"),
        "help output did not mention usage: {}",
        String::from_utf8_lossy(&out.stdout)
    );
}
