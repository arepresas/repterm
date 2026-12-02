use super::{classify_diff_line, files_noun, matches_query, DiffLine};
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
fn files_noun_pluralizes() {
    assert_eq!(files_noun(1), "file");
    assert_eq!(files_noun(2), "files");
}
