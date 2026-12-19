use super::{
    branch_result_is_current, classify_diff_line, diff_result_is_current, files_noun,
    matches_query, probe_result_is_current, snapshot_at_prompt, DiffLine,
};
#[test]
fn diff_lines_are_classified() {
    assert_eq!(classify_diff_line("+++ b/a"), DiffLine::Meta);
    assert_eq!(classify_diff_line("@@ -1 +1 @@"), DiffLine::Meta);
    assert_eq!(classify_diff_line("+x"), DiffLine::Add);
    assert_eq!(classify_diff_line("-x"), DiffLine::Del);
    assert_eq!(classify_diff_line(" x"), DiffLine::Context);
}

#[test]
fn branch_filter_is_case_insensitive() {
    assert!(matches_query("origin/Feature-X", "feature"));
    assert!(matches_query("main", "  "));
    assert!(!matches_query("main", "dev"));
}

#[test]
fn checkout_uses_the_modal_open_prompt_snapshot() {
    // The snapshot was taken before the user typed the branch filter, so it
    // still proves the pane was idle and the checkout may proceed.
    assert!(snapshot_at_prompt(Some((7, true)), 7));
    assert!(!snapshot_at_prompt(Some((7, false)), 7));
    // Never apply another pane's snapshot.
    assert!(!snapshot_at_prompt(Some((8, true)), 7));
    assert!(!snapshot_at_prompt(None, 7));
}

#[test]
fn files_noun_pluralizes() {
    assert_eq!(files_noun(1), "file");
    assert_eq!(files_noun(2), "files");
}

#[test]
fn stale_git_results_are_rejected() {
    let key = ("/repo".to_owned(), "a.rs".to_owned(), false, 1, 2);
    let other = ("/repo".to_owned(), "b.rs".to_owned(), false, 1, 2);
    assert!(probe_result_is_current(Some("/repo"), "/repo"));
    assert!(!probe_result_is_current(Some("/other"), "/repo"));
    assert!(!probe_result_is_current(None, "/repo"));
    assert!(branch_result_is_current(true, Some("/repo"), "/repo"));
    assert!(!branch_result_is_current(false, Some("/repo"), "/repo"));
    assert!(!branch_result_is_current(true, Some("/other"), "/repo"));
    assert!(diff_result_is_current(Some(&key), &key));
    assert!(!diff_result_is_current(Some(&key), &other));
    assert!(!diff_result_is_current(None, &key));
}
