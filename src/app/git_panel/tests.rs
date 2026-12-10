use super::{classify_diff_line, files_noun, matches_query, snapshot_at_prompt, DiffLine};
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
