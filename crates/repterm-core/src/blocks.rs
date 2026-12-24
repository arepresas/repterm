//! Command blocks: group a prompt, command, and its output.
//!
//! The live terminal grid remains the source of truth for scrollback. Blocks
//! add the metadata shell hooks already emit (OSC 133/633) plus a bounded copy
//! of the output so the UI can copy, re-run, bookmark, or explain a command
//! without a manual selection. Only the last [`MAX_BLOCKS`] blocks are kept per
//! pane; bookmarks are the only block state persisted across restarts.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Maximum number of in-memory blocks per pane.
pub const MAX_BLOCKS: usize = 200;
/// Output longer than this many lines can be manually collapsed.
/// Blocks always start expanded; this threshold only enables the toolbar action.
pub const AUTO_COLLAPSE_LINES: usize = 200;
/// Shared terminal-context budget used when explaining a failure.
pub const MAX_TERMINAL_CONTEXT_CHARS: usize = 8000;
/// Bound the in-memory and persisted copy of a block's output.
pub const MAX_BLOCK_OUTPUT_BYTES: usize = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockStatus {
    Running,
    Success,
    Failure,
}

impl BlockStatus {
    pub fn is_running(&self) -> bool {
        *self == Self::Running
    }

    pub fn is_failure(&self) -> bool {
        *self == Self::Failure
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Success => "success",
            Self::Failure => "failed",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandBlock {
    pub id: u64,
    pub command: String,
    pub cwd: Option<String>,
    pub exit_code: Option<i32>,
    /// Milliseconds since the Unix epoch.
    pub started_ms: u64,
    pub ended_ms: Option<u64>,
    pub output: String,
    /// Lines in the stored copy. Capped with the 64 KiB tail, so it is not the
    /// displayed span.
    pub output_lines: usize,
    /// Displayed output rows on the grid (`end_line - start_line + 1`). Collapse
    /// uses this, not the truncated copy, so long output hides the right rows.
    pub displayed_lines: usize,
    /// Absolute alacritty grid line recorded when the command started.
    pub start_line: Option<i32>,
    /// Absolute alacritty grid line recorded when the command finished.
    pub end_line: Option<i32>,
    pub bookmarked: bool,
    /// Set only by an explicit user collapse action; long output starts
    /// expanded and the terminal grid is never modified.
    #[serde(skip)]
    pub collapsed: bool,
    /// Structured compiler, test, and linter problems parsed from the captured
    /// output. Kept in memory only, like the raw output copy.
    #[serde(skip)]
    pub diagnostics: Vec<crate::diagnostics::Diagnostic>,
    /// Structured test-runner summary parsed from the captured output. Also
    /// in memory only, and refreshed while a test command is still running.
    #[serde(skip)]
    pub test_results: Option<crate::test_results::TestSummary>,
}

impl CommandBlock {
    pub fn status(&self) -> BlockStatus {
        if self.ended_ms.is_none() {
            BlockStatus::Running
        } else if self.exit_code == Some(0) {
            BlockStatus::Success
        } else {
            BlockStatus::Failure
        }
    }

    pub fn duration(&self) -> Option<Duration> {
        self.ended_ms
            .map(|ended| Duration::from_millis(ended.saturating_sub(self.started_ms)))
    }

    pub fn failed(&self) -> bool {
        self.status().is_failure()
    }

    pub fn toggle_bookmark(&mut self) {
        self.bookmarked = !self.bookmarked;
    }

    pub fn toggle_collapsed(&mut self) {
        if self.collapse_span() > AUTO_COLLAPSE_LINES {
            self.collapsed = !self.collapsed;
        }
    }

    /// Rows the collapse overlay should cover. Prefer the live grid span; fall
    /// back to the stored copy when the block was restored without coordinates.
    pub fn collapse_span(&self) -> usize {
        if self.displayed_lines > 0 {
            self.displayed_lines
        } else {
            self.output_lines
        }
    }

    /// The number of output lines hidden by the current collapse state.
    pub fn hidden_lines(&self) -> usize {
        if self.collapsed {
            self.collapse_span().saturating_sub(AUTO_COLLAPSE_LINES)
        } else {
            0
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockStore {
    blocks: VecDeque<CommandBlock>,
    next_id: u64,
}

impl BlockStore {
    /// Starts a block and returns its id. A still-running block is closed as a
    /// failed block so a lost finish marker cannot leave the spinner forever.
    pub fn begin(
        &mut self,
        command: impl Into<String>,
        cwd: Option<String>,
        start_line: Option<i32>,
        now_ms: u64,
    ) -> u64 {
        self.finish_active(None, now_ms);
        self.next_id = self.next_id.saturating_add(1).max(1);
        let id = self.next_id;
        self.blocks.push_back(CommandBlock {
            id,
            command: command.into(),
            cwd,
            exit_code: None,
            started_ms: now_ms,
            ended_ms: None,
            output: String::new(),
            output_lines: 0,
            displayed_lines: 0,
            start_line,
            end_line: None,
            bookmarked: false,
            collapsed: false,
            diagnostics: Vec::new(),
            test_results: None,
        });
        self.trim();
        id
    }

    pub fn finish(
        &mut self,
        id: u64,
        exit_code: Option<i32>,
        output: impl Into<String>,
        end_line: Option<i32>,
        now_ms: u64,
    ) -> bool {
        let output = truncate_output(output.into());
        let output_lines = output.lines().count();
        let Some(block) = self.blocks.iter_mut().find(|block| block.id == id) else {
            return false;
        };
        let displayed_lines = match (block.start_line, end_line) {
            (Some(start), Some(end)) if end > start => (end - start) as usize,
            _ => output_lines,
        };
        block.exit_code = exit_code;
        block.ended_ms = Some(now_ms.max(block.started_ms));
        block.output_lines = output_lines;
        block.displayed_lines = displayed_lines;
        block.diagnostics = crate::diagnostics::parse(&output);
        block.test_results = crate::test_results::parse(&output);
        block.output = output;
        block.end_line = end_line;
        // Never auto-collapse long output: only an explicit user action may
        // set `collapsed`. Preserve any manual choice already made.
        true
    }

    /// Refreshes a still-running block with the output captured so far. The
    /// stored copy stays bounded to the tail and only the test summary is
    /// parsed live so long-running test commands show progress before they end.
    pub fn update_streaming(&mut self, id: u64, output: impl Into<String>) {
        let output = truncate_output(output.into());
        let output_lines = output.lines().count();
        let Some(block) = self.blocks.iter_mut().find(|block| block.id == id) else {
            return;
        };
        if block.ended_ms.is_some() {
            return;
        }
        block.output_lines = output_lines;
        block.test_results = crate::test_results::parse(&output);
        block.output = output;
    }

    fn finish_active(&mut self, code: Option<i32>, now_ms: u64) {
        let Some(id) = self
            .blocks
            .iter()
            .rev()
            .find(|block| block.ended_ms.is_none())
            .map(|block| block.id)
        else {
            return;
        };
        self.finish(id, code, String::new(), None, now_ms);
    }

    /// Keeps stored grid coordinates valid when scrollback grows or shrinks.
    pub fn shift_lines(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        for block in &mut self.blocks {
            if let Some(line) = block.start_line.as_mut() {
                *line = line.saturating_sub(delta);
            }
            if let Some(line) = block.end_line.as_mut() {
                *line = line.saturating_sub(delta);
            }
        }
    }

    pub fn block(&self, id: u64) -> Option<&CommandBlock> {
        self.blocks.iter().find(|block| block.id == id)
    }

    pub fn block_mut(&mut self, id: u64) -> Option<&mut CommandBlock> {
        self.blocks.iter_mut().find(|block| block.id == id)
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &CommandBlock> {
        self.blocks.iter()
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.blocks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    pub fn bookmarks(&self) -> impl Iterator<Item = &CommandBlock> {
        self.blocks.iter().filter(|block| block.bookmarked)
    }

    pub fn toggle_bookmark(&mut self, id: u64) -> bool {
        let Some(block) = self.block_mut(id) else {
            return false;
        };
        block.toggle_bookmark();
        block.bookmarked
    }

    /// Restores persisted bookmarks, assigning fresh in-memory ids. Restored
    /// entries are already finished, so no spinner or start line is carried in.
    pub fn restore_bookmarks(&mut self, bookmarks: impl IntoIterator<Item = CommandBlock>) {
        let mut restored: VecDeque<CommandBlock> = bookmarks
            .into_iter()
            .filter(|block| block.bookmarked && block.ended_ms.is_some())
            .map(|mut block| {
                self.next_id = self.next_id.saturating_add(1).max(1);
                block.id = self.next_id;
                block.start_line = None;
                block.end_line = None;
                // Restored bookmarks start expanded; collapse is opt-in.
                block.collapsed = false;
                block
            })
            .collect();
        while restored.len() > MAX_BLOCKS {
            restored.pop_front();
        }
        self.blocks.extend(restored);
        self.trim();
    }

    /// Keeps the newest blocks while preferring to evict non-bookmarked ones.
    /// The newest block itself is never evicted, so an all-bookmarked history
    /// still makes room for each new command.
    fn trim(&mut self) {
        while self.blocks.len() > MAX_BLOCKS {
            let victim = self
                .blocks
                .iter()
                .enumerate()
                .find(|(index, block)| !block.bookmarked && *index + 1 < self.blocks.len())
                .map(|(index, _)| index)
                .unwrap_or(0);
            self.blocks.remove(victim);
        }
    }
}

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn truncate_output(output: String) -> String {
    if output.len() <= MAX_BLOCK_OUTPUT_BYTES {
        return output;
    }
    // Keep the tail: failures report their real error at the end of the
    // output, and `explain_prompt` truncates the tail again for the AI.
    let mut start = output.len() - MAX_BLOCK_OUTPUT_BYTES;
    while !output.is_char_boundary(start) {
        start += 1;
    }
    let mut tail = String::from("[output truncated]\n");
    tail.push_str(&output[start..]);
    tail
}

/// Builds the AI prompt for a failed block. The output is tail-truncated to
/// [`MAX_TERMINAL_CONTEXT_CHARS`], so the most recent error lines are kept.
pub fn explain_prompt(block: &CommandBlock) -> String {
    let mut prompt = String::from("Explain this error and suggest a fix.\n\n");
    prompt.push_str("Command: ");
    prompt.push_str(block.command.trim());
    prompt.push('\n');
    if let Some(cwd) = block.cwd.as_deref().filter(|cwd| !cwd.trim().is_empty()) {
        prompt.push_str("Directory: ");
        prompt.push_str(cwd.trim());
        prompt.push('\n');
    }
    prompt.push_str(&format!(
        "Exit code: {}\n",
        block
            .exit_code
            .map(|code| code.to_string())
            .unwrap_or_else(|| "signal".to_owned())
    ));
    prompt.push_str("Output:\n<exec-output>\n");
    let output = block
        .output
        .trim()
        .replace("<exec-output>", "<exec-output >")
        .replace("</exec-output>", "</exec-output >");
    if output.is_empty() {
        prompt.push_str("(no output captured)");
    } else {
        prompt.push_str(&tail_chars(&output, MAX_TERMINAL_CONTEXT_CHARS));
    }
    prompt.push_str("\n</exec-output>\n");
    prompt
}

fn tail_chars(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        text.to_owned()
    } else {
        text.chars().skip(count - max).collect()
    }
}

/// A prompt line split into the prompt prefix and the text after it. The
/// fallback is used when OSC markers are unavailable (for example a shell
/// without hooks) and trims prompt echoes from captured output.
pub fn split_prompt(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_end_matches(['\r', '\n']);
    // zsh robbyrussell: `➜  repo git:(main) ✗` (the arrow is the reliable part).
    if let Some(arrow) = line.find('➜') {
        let prefix = line[..arrow].trim();
        // Oh My Zsh and conda often prefix the arrow with `(venv)` or a time.
        let parenthesized = prefix.starts_with('(') && prefix.ends_with(')');
        let clock = prefix
            .split(':')
            .all(|part| !part.is_empty() && part.chars().all(|ch| ch.is_ascii_digit()));
        if !prefix.is_empty() && !parenthesized && !clock {
            return None;
        }
        let mut index = skip_spaces(line, arrow + '➜'.len_utf8());
        // Consume the directory token.
        match line[index..].find([' ', '\t']) {
            Some(offset) => index += offset,
            None => return Some((line, "")),
        }
        index = skip_spaces(line, index);
        // Consume git status and the clean/dirty marker, if present.
        if line[index..].starts_with("git:(") {
            if let Some(offset) = line[index..].find(')') {
                index += offset + ')'.len_utf8();
            }
        }
        index = skip_spaces(line, index);
        if let Some(marker) = line[index..].chars().next() {
            if matches!(marker, '✗' | '✔') {
                index += marker.len_utf8();
            }
        }
        index = skip_spaces(line, index);
        return Some((&line[..index], &line[index..]));
    }

    // Generic `user@host:~/repo$ command`, `$ command` and `# command`.
    // Require a prompt-shaped prefix so ordinary output such as `100% done`
    // or a shell snippet is not mistaken for a prompt.
    for (index, ch) in line.char_indices().take_while(|(index, _)| *index < 128) {
        let prefix = &line[..index];
        let prompt_shaped = prefix.contains(['@', ':', '~', '/']);
        let recognized = match ch {
            '$' | '#' | '%' => index == 0 || prefix.contains('@') || prefix.contains(':'),
            // Fish's default prompt ends in `>`; zsh themes commonly use `❯`.
            // Require a prompt-shaped prefix for `>` so diff or markdown output
            // such as `> quoted` is not mistaken for a prompt.
            '>' => index > 0 && prefix.contains(['@', ':', '~']),
            '❯' => index == 0 || prompt_shaped,
            _ => false,
        };
        if !recognized {
            continue;
        }
        let after = &line[index + ch.len_utf8()..];
        let rest = after.trim_start_matches([' ', '\t']);
        if rest.len() != after.len() {
            let prefix_end = index + ch.len_utf8() + (after.len() - rest.len());
            return Some((&line[..prefix_end], &line[prefix_end..]));
        }
    }
    None
}

fn skip_spaces(text: &str, mut index: usize) -> usize {
    while let Some(ch) = text[index..].chars().next() {
        if !matches!(ch, ' ' | '\t') {
            break;
        }
        index += ch.len_utf8();
    }
    index
}

/// Whether the line is a bare prompt with no command typed after it. Trailing
/// output such as `# comment` or `$ /bin/sh` must not be mistaken for a prompt.
pub fn is_prompt_only_line(line: &str) -> bool {
    let line = line.trim_end();
    // Captured rows have their trailing spaces trimmed, so retry with the space
    // `split_prompt` needs to recognize a prompt with no command after it.
    let bare = |text: &str| {
        split_prompt(text).is_some_and(|(prefix, rest)| {
            let prefix = prefix.trim().to_ascii_lowercase();
            rest.trim().is_empty()
                && !prefix.starts_with("progress:")
                && !prefix.starts_with("usage:")
                && !prefix.starts_with("coverage:")
                && !prefix.starts_with("error:")
                && !prefix.starts_with("warning:")
        })
    };
    bare(line) || bare(&format!("{line} "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finished(command: &str, code: Option<i32>, output: &str) -> CommandBlock {
        CommandBlock {
            id: 1,
            command: command.to_owned(),
            cwd: Some("/repo".to_owned()),
            exit_code: code,
            started_ms: 1_000,
            ended_ms: Some(1_500),
            output: output.to_owned(),
            output_lines: output.lines().count(),
            displayed_lines: output.lines().count(),
            start_line: Some(3),
            end_line: Some(8),
            bookmarked: false,
            collapsed: false,
            diagnostics: Vec::new(),
            test_results: None,
        }
    }

    #[test]
    fn blocks_track_status_duration_and_exit_code() {
        let mut store = BlockStore::default();
        let id = store.begin("cargo test", Some("/repo".to_owned()), Some(1), 1_000);
        let block = store.block(id).unwrap();
        assert_eq!(block.status(), BlockStatus::Running);
        assert!(!block.failed());

        assert!(store.finish(id, Some(1), "error: nope", Some(5), 1_500));
        let block = store.block(id).unwrap();
        assert_eq!(block.status(), BlockStatus::Failure);
        assert!(block.failed());
        assert_eq!(block.duration(), Some(Duration::from_millis(500)));
        assert_eq!(block.output, "error: nope");
        assert_eq!(block.output_lines, 1);
    }

    #[test]
    fn finishing_a_block_parses_structured_diagnostics() {
        let mut store = BlockStore::default();
        let id = store.begin("cargo build", Some("/repo".to_owned()), None, 1_000);
        assert!(store.finish(
            id,
            Some(101),
            "src/main.rs:12:5: error: mismatched types",
            None,
            1_500
        ));
        let block = store.block(id).unwrap();
        assert_eq!(block.diagnostics.len(), 1);
        assert_eq!(
            block.diagnostics[0].location().as_deref(),
            Some("src/main.rs:12:5")
        );
    }

    #[test]
    fn finishing_a_block_parses_structured_test_results() {
        let mut store = BlockStore::default();
        let id = store.begin("cargo test", Some("/repo".to_owned()), None, 1_000);
        let output = "\
running 2 tests
test tests::adds ... ok
test tests::fails ... FAILED

failures:
    tests::fails

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
";
        assert!(store.finish(id, Some(101), output, None, 1_500));
        let results = store
            .block(id)
            .unwrap()
            .test_results
            .as_ref()
            .expect("test summary should be attached");
        assert_eq!(results.passed, 1);
        assert_eq!(results.failed, 1);
        assert_eq!(results.failures[0].name, "tests::fails");
    }

    #[test]
    fn streaming_updates_show_partial_test_results_before_finish() {
        let mut store = BlockStore::default();
        let id = store.begin("cargo test", Some("/repo".to_owned()), None, 1_000);
        store.update_streaming(id, "running 2 tests\ntest tests::adds ... ok\n");
        let block = store.block(id).unwrap();
        assert_eq!(block.status(), BlockStatus::Running);
        let partial = block.test_results.as_ref().unwrap();
        assert_eq!(partial.passed, 1);
        assert_eq!(partial.failed, 0);
        assert!(store.finish(id, Some(1), "test tests::adds ... FAILED", None, 1_500));
        let block = store.block(id).unwrap();
        assert_eq!(block.test_results.as_ref().unwrap().failed, 1);
        // A late streaming sample must not overwrite the finished block.
        store.update_streaming(id, "running 0 tests");
        assert_eq!(
            store
                .block(id)
                .unwrap()
                .test_results
                .as_ref()
                .unwrap()
                .failed,
            1
        );
    }

    #[test]
    fn only_the_last_200_blocks_are_kept() {
        let mut store = BlockStore::default();
        for index in 0..MAX_BLOCKS + 10 {
            let id = store.begin(format!("cmd {index}"), None, None, index as u64);
            store.finish(id, Some(0), "", None, index as u64 + 1);
        }
        assert_eq!(store.len(), MAX_BLOCKS);
        assert_eq!(store.iter().next().unwrap().command, "cmd 10");
    }

    #[test]
    fn trimming_prefers_to_keep_bookmarks() {
        let mut store = BlockStore::default();
        let first = store.begin("keep me", None, None, 0);
        store.finish(first, Some(0), "", None, 1);
        store.toggle_bookmark(first);
        for index in 0..MAX_BLOCKS {
            let id = store.begin(format!("cmd {index}"), None, None, index as u64 + 2);
            store.finish(id, Some(0), "", None, index as u64 + 3);
        }
        assert_eq!(store.len(), MAX_BLOCKS);
        assert!(store.block(first).is_some());
        assert_eq!(store.bookmarks().count(), 1);
    }

    #[test]
    fn trimming_keeps_each_new_block_when_older_blocks_are_bookmarked() {
        let mut store = BlockStore::default();
        let mut oldest = None;
        for index in 0..MAX_BLOCKS {
            let id = store.begin(format!("bookmark {index}"), None, None, index as u64);
            store.finish(id, Some(0), "", None, index as u64 + 1);
            store.toggle_bookmark(id);
            oldest.get_or_insert(id);
        }
        let newest = store.begin("new command", None, None, 500);
        store.finish(newest, Some(0), "", None, 501);
        assert_eq!(store.len(), MAX_BLOCKS);
        assert!(store.block(newest).is_some());
        assert!(store.block(oldest.unwrap()).is_none());
    }

    #[test]
    fn long_output_starts_expanded_and_can_be_manually_collapsed() {
        let mut store = BlockStore::default();
        let id = store.begin("seq 300", None, None, 0);
        let output = (0..AUTO_COLLAPSE_LINES + 5)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        store.finish(id, Some(0), output.clone(), None, 1);
        let block = store.block_mut(id).unwrap();
        assert_eq!(block.output_lines, AUTO_COLLAPSE_LINES + 5);
        assert_eq!(block.displayed_lines, AUTO_COLLAPSE_LINES + 5);
        assert!(!block.collapsed);
        assert_eq!(block.hidden_lines(), 0);
        assert_eq!(block.output, output);

        block.toggle_collapsed();
        assert!(block.collapsed);
        assert_eq!(block.hidden_lines(), 5);
        // Collapse only changes the overlay state, not captured output.
        assert_eq!(block.output, output);

        block.toggle_collapsed();
        assert!(!block.collapsed);
        assert_eq!(block.hidden_lines(), 0);
        assert_eq!(block.output, output);
    }

    #[test]
    fn restored_long_bookmark_starts_expanded() {
        let mut original = BlockStore::default();
        let id = original.begin("seq 300", None, None, 0);
        let output = (0..AUTO_COLLAPSE_LINES + 10)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        original.finish(id, Some(0), output, None, 1);
        original.block_mut(id).unwrap().collapsed = true;
        original.toggle_bookmark(id);
        let persisted: Vec<_> = original.bookmarks().cloned().collect();

        let mut restored = BlockStore::default();
        restored.restore_bookmarks(persisted);
        let block = restored.bookmarks().next().unwrap();
        assert!(!block.collapsed);
        assert_eq!(block.hidden_lines(), 0);
        assert_eq!(block.output_lines, AUTO_COLLAPSE_LINES + 10);
    }

    #[test]
    fn shifting_lines_keeps_old_blocks_at_their_scrolled_position() {
        let mut store = BlockStore::default();
        let id = store.begin("cmd", None, Some(4), 0);
        store.finish(id, Some(0), "", Some(6), 1);
        store.shift_lines(3);
        let block = store.block(id).unwrap();
        assert_eq!(block.start_line, Some(1));
        assert_eq!(block.end_line, Some(3));
    }

    #[test]
    fn explain_prompt_keeps_the_tail_of_the_output() {
        let prefix = "DISCARDED_FIRST_LINES";
        let output = format!("{prefix}\n{}", "x".repeat(MAX_TERMINAL_CONTEXT_CHARS + 100));
        let block = finished("cargo test", Some(101), &output);
        let prompt = explain_prompt(&block);
        assert!(prompt.contains("Command: cargo test"));
        assert!(prompt.contains("Exit code: 101"));
        assert!(!prompt.contains(prefix));
        assert!(prompt.contains("<exec-output>"));
        assert!(prompt.contains("</exec-output>"));
    }

    #[test]
    fn stored_output_is_truncated_from_the_front_so_explain_sees_the_error_tail() {
        let mut store = BlockStore::default();
        let id = store.begin("cargo test", Some("/repo".to_owned()), None, 1_000);
        let output = format!(
            "HEAD_MARKER\n{}\nTAIL_MARKER",
            "x".repeat(MAX_BLOCK_OUTPUT_BYTES + 100)
        );
        store.finish(id, Some(101), output, None, 1_500);
        let block = store.block(id).unwrap();
        assert!(block.output.contains("TAIL_MARKER"));
        assert!(!block.output.contains("HEAD_MARKER"));
        let prompt = explain_prompt(block);
        assert!(prompt.contains("TAIL_MARKER"));
    }

    #[test]
    fn bookmarks_survive_restore_with_fresh_ids() {
        let mut original = BlockStore::default();
        let id = original.begin("cargo test", Some("/repo".to_owned()), None, 0);
        original.finish(id, Some(1), "fail", None, 5);
        original.toggle_bookmark(id);
        let persisted: Vec<_> = original.bookmarks().cloned().collect();

        let mut restored = BlockStore::default();
        restored.restore_bookmarks(persisted);
        assert_eq!(restored.len(), 1);
        let block = restored.bookmarks().next().unwrap();
        assert_eq!(block.command, "cargo test");
        assert!(block.bookmarked);
        assert_eq!(restored.len(), 1);
    }

    #[test]
    fn running_bookmark_is_dropped_on_restore() {
        let mut original = BlockStore::default();
        let id = original.begin("sleep 60", None, Some(4), 1_000);
        original.toggle_bookmark(id);
        let persisted: Vec<_> = original.bookmarks().cloned().collect();

        let mut restored = BlockStore::default();
        restored.restore_bookmarks(persisted);
        assert!(restored.bookmarks().next().is_none());
    }

    #[test]
    fn parses_robbyrussell_prompt_and_generic_prompts() {
        let (prefix, command) = split_prompt("➜  repterm git:(main) cargo test").unwrap();
        assert_eq!(prefix, "➜  repterm git:(main) ");
        assert_eq!(command, "cargo test");
        assert_eq!(split_prompt("➜  ~ ").unwrap().1, "");
        assert_eq!(
            split_prompt("user@host:~/repo$ cargo test").unwrap().1,
            "cargo test"
        );
        assert_eq!(split_prompt("$ ls").unwrap().1, "ls");
        assert_eq!(
            split_prompt("user@host ~> cargo test").unwrap().1,
            "cargo test"
        );
        assert_eq!(split_prompt("~/repo ❯ cargo test").unwrap().1, "cargo test");
        assert_eq!(split_prompt("❯ ls").unwrap().1, "ls");
        assert!(is_prompt_only_line("% "));
        assert!(is_prompt_only_line("user@host ~> "));
        assert!(is_prompt_only_line("❯ "));
        assert!(!is_prompt_only_line("ls -la"));
        assert!(!is_prompt_only_line("100% done"));
        assert!(!is_prompt_only_line("echo $HOME"));
        assert!(!is_prompt_only_line("a > b"));
        assert!(!is_prompt_only_line("> quoted output"));
        assert!(!is_prompt_only_line("# comment"));
        assert!(!is_prompt_only_line("$ /bin/sh"));
        assert_eq!(
            split_prompt("(venv) ➜  repterm git:(main) cargo test")
                .unwrap()
                .1,
            "cargo test"
        );
        assert!(!is_prompt_only_line("progress: 100%"));
        assert!(!is_prompt_only_line("usage: foo <bar>"));
        assert!(!is_prompt_only_line("coverage: 100%"));
        assert!(!is_prompt_only_line("error: 100%"));
        assert!(!is_prompt_only_line("warning: 100%"));
        assert!(split_prompt("12:34 ➜  repo git:(main) cargo test").is_some());
    }

    #[test]
    fn collapse_uses_displayed_span_not_truncated_copy() {
        let mut store = BlockStore::default();
        let id = store.begin("cargo test", None, Some(10), 1_000);
        let long = "x".repeat(MAX_BLOCK_OUTPUT_BYTES + 8_000);
        assert!(store.finish(id, Some(1), long, Some(10 + 4_000), 2_000));
        let displayed_lines = {
            let block = store.block(id).unwrap();
            assert!(block.output_lines < block.displayed_lines);
            assert_eq!(block.displayed_lines, 4_000);
            assert!(!block.collapsed);
            assert_eq!(block.hidden_lines(), 0);
            block.displayed_lines
        };
        store.block_mut(id).unwrap().toggle_collapsed();
        let block = store.block(id).unwrap();
        assert!(block.collapsed);
        assert_eq!(block.hidden_lines(), displayed_lines - AUTO_COLLAPSE_LINES);
    }

    #[test]
    fn bookmark_toggle_and_restore_handle_missing_and_overflow_ids() {
        let mut store = BlockStore::default();
        assert!(!store.toggle_bookmark(99));
        let id = store.begin("cargo test", Some("/repo".to_owned()), Some(10), 1_000);
        store.finish(id, Some(0), "", Some(12), 2_000);
        assert!(store.toggle_bookmark(id));
        assert_eq!(store.bookmarks().count(), 1);
        assert!(!store.toggle_bookmark(id));
        assert_eq!(store.bookmarks().count(), 0);
        assert!(store.toggle_bookmark(id));

        let mut persisted = Vec::new();
        for index in 0..(MAX_BLOCKS + 5) {
            let mut block = finished(&format!("cmd {index}"), Some(0), "");
            block.bookmarked = true;
            block.start_line = Some(index as i32);
            block.end_line = Some(index as i32 + 1);
            persisted.push(block);
        }
        let mut restored = BlockStore::default();
        restored.restore_bookmarks(persisted);
        assert_eq!(restored.len(), MAX_BLOCKS);
        assert_eq!(restored.iter().next().unwrap().command, "cmd 5");
        let newest = restored.iter().last().unwrap();
        assert_eq!(newest.id, (MAX_BLOCKS + 5) as u64);
        assert_eq!(newest.start_line, None);
        assert_eq!(newest.end_line, None);
        assert!(restored.bookmarks().all(|block| block.bookmarked));

        let mut keep = finished("keep", Some(0), "");
        keep.bookmarked = true;
        let mut running = finished("running", None, "");
        running.bookmarked = true;
        running.ended_ms = None;
        let mut plain = finished("plain", Some(0), "");
        plain.bookmarked = false;
        let mut filtered = BlockStore::default();
        filtered.restore_bookmarks([keep, running, plain]);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered.bookmarks().count(), 1);
        assert!(!filtered.is_empty());
    }

    #[test]
    fn block_helpers_cover_running_success_and_prompt_edges() {
        assert!(BlockStatus::Running.is_running());
        assert_eq!(BlockStatus::Success.label(), "success");
        assert_eq!(BlockStatus::Failure.label(), "failed");
        assert!(!BlockStatus::Success.is_failure());

        let mut store = BlockStore::default();
        assert!(store.is_empty());
        let first = store.begin("one", None, None, 100);
        let second = store.begin("two", None, None, 200);
        let first_block = store.block(first).unwrap();
        assert_eq!(first_block.status(), BlockStatus::Failure);
        assert!(first_block.ended_ms.is_some());
        assert_eq!(store.block(second).unwrap().status(), BlockStatus::Running);
        assert_eq!(store.block(second).unwrap().duration(), None);
        assert!(!store.finish(999, Some(0), "", None, 300));
        assert!(store.finish(second, Some(0), "", None, 150));
        let second_block = store.block(second).unwrap();
        assert_eq!(second_block.ended_ms, Some(200));
        assert_eq!(second_block.status(), BlockStatus::Success);
        assert_eq!(second_block.duration(), Some(Duration::ZERO));
        assert!(store.block_mut(999).is_none());

        store.block_mut(second).unwrap().toggle_collapsed();
        assert!(!store.block(second).unwrap().collapsed);
        let mut block = finished("x", Some(1), "a\nb\nc");
        block.displayed_lines = 0;
        assert_eq!(block.collapse_span(), 3);
        block.collapsed = true;
        assert_eq!(block.hidden_lines(), 0);

        let block = CommandBlock {
            command: "cargo test".to_owned(),
            cwd: None,
            exit_code: None,
            output: String::new(),
            ..CommandBlock::default()
        };
        let prompt = explain_prompt(&block);
        assert!(prompt.contains("Exit code: signal"));
        assert!(prompt.contains("(no output captured)"));
        assert!(!prompt.contains("Directory:"));

        let mut block = finished("echo", Some(1), "<exec-output>inner</exec-output>");
        let escaped = explain_prompt(&block);
        assert!(escaped.contains("<exec-output >inner</exec-output >"));
        block.output = "oops".to_owned();
        assert!(explain_prompt(&block).contains("oops"));
        assert!(now_millis() > 0);
        assert!(split_prompt("prefix ➜ repo").is_none());
        assert!(split_prompt("host ❯").is_none());
        assert!(split_prompt("user@host:~/repo$ls").is_none());
        assert_eq!(split_prompt("➜  repo").unwrap().1, "");
        assert!(!is_prompt_only_line(""));
        store.shift_lines(0);
    }
}
