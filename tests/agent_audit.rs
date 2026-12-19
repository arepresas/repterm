//! Audit log acceptance check.
//!
//! This lives in its own test binary because it mutates the process-wide
//! `XDG_STATE_HOME` variable. Keeping it isolated avoids racing the other
//! integration tests that read the environment through the policy helpers.

#[test]
fn audit_log_writes_metadata_without_contents() {
    let root = std::env::temp_dir().join(format!("repterm-e2e-audit-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let previous = std::env::var_os("XDG_STATE_HOME");
    std::env::set_var("XDG_STATE_HOME", &root);

    let cwd = root.join("repo");
    std::fs::create_dir_all(&cwd).unwrap();
    repterm::exec::audit_tool(
        "write_file",
        &cwd.join("notes.txt"),
        &cwd,
        repterm::exec::ExecDecision::Approve,
    );
    repterm::exec::audit_tool(
        "read_pdf",
        &cwd.join("report.pdf"),
        &cwd,
        repterm::exec::ExecDecision::Allow,
    );

    let audit = std::fs::read_to_string(root.join("repterm/audit.jsonl")).unwrap();
    assert!(audit.contains("\"tool\":\"write_file\""), "{audit}");
    assert!(audit.contains("\"tool\":\"read_pdf\""), "{audit}");
    assert!(audit.contains("\"decision\":\"approve\""), "{audit}");
    assert!(audit.contains("notes.txt"), "{audit}");
    assert!(audit.contains("report.pdf"), "{audit}");
    assert!(!audit.contains("content"), "{audit}");
    assert!(!audit.contains("PDF:"), "{audit}");
    assert!(!audit.contains("sk-"), "{audit}");

    match previous {
        Some(value) => std::env::set_var("XDG_STATE_HOME", value),
        None => std::env::remove_var("XDG_STATE_HOME"),
    }
    std::fs::remove_dir_all(&root).ok();
}
