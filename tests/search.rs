//! Headless scrollback-search tests. They live at the repository root so
//! `cargo test` exercises the vendored search implementation directly instead
//! of relying on tests inside the `egui_term` path dependency.

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
use egui_term::{scroll_to_line_for_tests, search_term_for_tests, SearchResult};

const SEARCH_CHUNK_LINES: usize = 512;

fn terminal(columns: usize, lines: usize) -> Term<VoidListener> {
    Term::new(
        Config::default(),
        &TermSize::new(columns, lines),
        VoidListener,
    )
}

fn write(term: &mut Term<VoidListener>, text: &str) {
    Processor::<StdSyncHandler>::new().advance(term, text.as_bytes());
}

fn search(
    term: &FairMutex<Term<VoidListener>>,
    query: &str,
    use_regex: bool,
    case_sensitive: bool,
    whole_word: bool,
    max_matches: usize,
) -> SearchResult {
    search_term_for_tests(
        term,
        query,
        use_regex,
        case_sensitive,
        whole_word,
        max_matches,
        None,
    )
    .unwrap()
}

#[test]
fn plain_text_is_escaped_before_regex_compilation() {
    let mut term = terminal(30, 4);
    write(&mut term, "error[E1]\r\nplain error\r\n");
    let term = FairMutex::new(term);
    let result = search(&term, "error[E1]", false, true, false, 10);
    assert_eq!(result.matches.len(), 1);
}

#[test]
fn regex_case_and_whole_word_toggles_are_explicit() {
    let mut term = terminal(40, 6);
    write(&mut term, "FAILED failed errorless ERROR e2e\r\n");
    let term = FairMutex::new(term);

    let regex = search(&term, r"error\[?e?\d*\]?", true, false, false, 10);
    assert!(!regex.matches.is_empty());

    let insensitive = search(&term, "failed", false, false, false, 10);
    assert_eq!(insensitive.matches.len(), 2);

    let sensitive = search(&term, "failed", false, true, false, 10);
    assert_eq!(sensitive.matches.len(), 1);

    let whole = search(&term, "error", false, false, true, 10);
    assert_eq!(whole.matches.len(), 1);

    // Whole-word boundaries are meaningless for regexes with wildcard or
    // escape edges, so regex mode ignores the toggle instead of over-matching.
    let regex_whole = search(&term, "error", true, false, true, 10);
    let regex_only = search(&term, "error", true, false, false, 10);
    assert_eq!(regex_whole.matches.len(), regex_only.matches.len());
}

#[test]
fn matches_are_capped_and_report_truncation() {
    let mut term = terminal(20, 4);
    write(&mut term, "xxxxxxxxxx\r\n");
    let term = FairMutex::new(term);
    let result = search(&term, "x", false, false, false, 3);
    assert_eq!(result.matches.len(), 3);
    assert!(result.truncated);
    assert_eq!(result.total_lines, result.screen_lines);
}

#[test]
fn search_reaches_scrollback_above_the_viewport() {
    let mut term = terminal(20, 2);
    write(&mut term, "alpha\r\nbeta\r\ngamma\r\n");
    let term = FairMutex::new(term);
    let result = search(&term, "alpha", false, false, false, 10);
    assert_eq!(result.matches.len(), 1);
    assert!(result.matches[0].start.line.0 < 0);
    assert!(result.total_lines > result.screen_lines);
}

#[test]
fn chunked_search_finds_matches_across_lock_chunks() {
    let mut term = terminal(40, 4);
    let mut text = String::new();
    for line in 0..(SEARCH_CHUNK_LINES * 2 + 10) {
        text.push_str(&format!("needle-{line:04}\r\n"));
    }
    write(&mut term, &text);
    let term = FairMutex::new(term);
    let result = search(&term, "needle-1033", false, true, false, 10);
    assert_eq!(result.matches.len(), 1);
    assert!(result.total_lines > result.screen_lines);
}

#[test]
fn chunked_search_stops_when_cancelled() {
    let mut term = terminal(40, 4);
    let mut text = String::new();
    for line in 0..(SEARCH_CHUNK_LINES * 2 + 10) {
        text.push_str(&format!("needle-{line:04}\r\n"));
    }
    write(&mut term, &text);
    let term = FairMutex::new(term);
    let cancel = std::sync::atomic::AtomicBool::new(true);
    let result =
        search_term_for_tests(&term, "needle", false, true, false, 10, Some(&cancel)).unwrap();
    assert!(result.matches.is_empty());
    assert!(result.truncated);
}

#[test]
fn scroll_to_line_brings_an_off_screen_match_into_view() {
    let mut term = terminal(40, 4);
    let mut text = String::new();
    for line in 0..80 {
        text.push_str(&format!("needle-{line}\r\n"));
    }
    write(&mut term, &text);
    assert_eq!(term.grid().display_offset(), 0);

    scroll_to_line_for_tests(&mut term, -70);
    let offset = term.grid().display_offset();
    assert!(offset > 0);

    // Scrolling to an already visible line must not move the viewport.
    scroll_to_line_for_tests(&mut term, -70);
    assert_eq!(term.grid().display_offset(), offset);
}
