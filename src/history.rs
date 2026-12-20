//! Local shell history used for ghost suggestions and the `Ctrl+R` palette.
//!
//! History never leaves the machine. The files are read locally at startup,
//! and commands observed through the existing OSC 633 command-start markers are
//! merged in for the current session so recent commands are searchable before
//! the shell writes them to disk.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// Cap the retained commands so a very large history file cannot make the
/// palette or the per-keystroke fuzzy search slow.
pub const MAX_ENTRIES: usize = 10_000;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    command: String,
    count: u64,
    last_used: u64,
}

#[derive(Clone, Debug, Default)]
pub struct History {
    entries: Vec<Entry>,
}

/// A completion for the command line currently being edited.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    /// The full command from history.
    pub command: String,
    /// The part that is not on screen yet.
    pub suffix: String,
}

impl History {
    /// Loads the history for the shell in `$SHELL`.
    pub fn load() -> Self {
        Self::load_for(std::env::var("SHELL").ok().as_deref())
    }

    /// Loads the history file for `shell`. Unknown shells start empty and rely
    /// on [`Self::record`] for current-session commands.
    pub fn load_for(shell: Option<&str>) -> Self {
        let shell = shell.map(crate::shell::shell_name).unwrap_or("");
        let mut raw = Vec::new();
        for path in history_files(shell) {
            match read_history_file(&path) {
                Ok(text) => raw.extend(parse_history(shell, &text)),
                Err(err) => log::debug!("could not read history {}: {err}", path.display()),
            }
        }
        Self::from_raw(raw)
    }

    /// Parses a history file body. Kept separate from [`Self::load_for`] so the
    /// formats can be tested without touching the user's home directory.
    #[cfg(test)]
    pub fn from_text(shell: &str, text: &str) -> Self {
        Self::from_raw(parse_history(crate::shell::shell_name(shell), text))
    }

    fn from_raw(raw: Vec<RawEntry>) -> Self {
        let mut by_command: HashMap<String, Entry> = HashMap::new();
        for raw in raw.into_iter().rev().take(MAX_ENTRIES).rev() {
            let Some(command) = clean_command(&raw.command) else {
                continue;
            };
            let entry = by_command.entry(command.clone()).or_insert(Entry {
                command,
                count: 0,
                last_used: 0,
            });
            entry.count = entry.count.saturating_add(1);
            entry.last_used = entry.last_used.max(raw.when);
        }
        // `HashMap` iteration order is unspecified; sort so equal-frecency
        // suggestions are stable across restarts.
        let mut entries: Vec<_> = by_command.into_values().collect();
        entries.sort_by(|a, b| a.command.cmp(&b.command));
        Self { entries }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Adds a command observed in the current session. This keeps `Ctrl+R` and
    /// ghost text useful before the shell flushes its history file. Commands
    /// with a leading whitespace are still dropped by [`clean_command`].
    pub fn record(&mut self, command: &str) {
        self.record_at(command, now_secs());
    }

    fn record_at(&mut self, command: &str, when: u64) {
        let Some(command) = clean_command(command) else {
            return;
        };
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.command == command)
        {
            entry.count = entry.count.saturating_add(1);
            entry.last_used = entry.last_used.max(when);
            return;
        }
        self.entries.push(Entry {
            command,
            count: 1,
            last_used: when,
        });
        if self.entries.len() > MAX_ENTRIES {
            // Drop the least useful entry, not necessarily the oldest.
            if let Some(index) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| frecency(entry, when))
                .map(|(index, _)| index)
            {
                self.entries.swap_remove(index);
            }
        }
    }

    /// Returns the best completion for the command text before the cursor.
    /// The whole typed text must be a prefix of the history command; matching
    /// an arbitrary suffix would turn argument fragments into false
    /// completions (`echo c` must not suggest the rest of `cat file`).
    pub fn suggest(&self, line: &str) -> Option<Suggestion> {
        let line = line.trim_start();
        if line.is_empty() {
            return None;
        }
        let now = now_secs();
        let mut best: Option<&Entry> = None;
        for entry in &self.entries {
            if line.len() >= entry.command.len() || !entry.command.starts_with(line) {
                continue;
            }
            let better = match best {
                None => true,
                Some(current) => frecency(entry, now) > frecency(current, now),
            };
            if better {
                best = Some(entry);
            }
        }
        best.map(|entry| Suggestion {
            command: entry.command.clone(),
            suffix: entry.command[line.len()..].to_owned(),
        })
    }

    /// Fuzzy-searches history and returns up to `limit` commands. An empty query
    /// lists the most frecent entries.
    pub fn search(&self, query: &str, limit: usize) -> Vec<String> {
        let now = now_secs();
        if query.trim().is_empty() {
            let mut entries: Vec<&Entry> = self.entries.iter().collect();
            entries.sort_by(|a, b| {
                frecency(b, now)
                    .cmp(&frecency(a, now))
                    .then_with(|| b.last_used.cmp(&a.last_used))
                    .then_with(|| a.command.cmp(&b.command))
            });
            return entries
                .into_iter()
                .take(limit)
                .map(|entry| entry.command.clone())
                .collect();
        }
        let mut scored: Vec<(i32, u64, &Entry)> = self
            .entries
            .iter()
            .filter_map(|entry| {
                fuzzy_score(query, &entry.command).map(|score| (score, frecency(entry, now), entry))
            })
            .collect();
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.command.cmp(&b.2.command))
        });
        scored
            .into_iter()
            .take(limit)
            .map(|(_, _, entry)| entry.command.clone())
            .collect()
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn frecency(entry: &Entry, now: u64) -> u64 {
    let age = now.saturating_sub(entry.last_used);
    let recency = if entry.last_used == 0 {
        0
    } else if age <= 60 * 60 {
        4
    } else if age <= 24 * 60 * 60 {
        3
    } else if age <= 7 * 24 * 60 * 60 {
        2
    } else {
        1
    };
    entry.count.saturating_mul(4).saturating_add(recency)
}

fn clean_command(command: &str) -> Option<String> {
    // A leading space is the shell's HIST_IGNORE_SPACE convention: the user
    // asked for the command to stay out of history. Never retain it here,
    // even if it arrived through an OSC 633 marker before the shell filtered it.
    if command.chars().next().is_some_and(char::is_whitespace) {
        return None;
    }
    if crate::tabs::is_internal_history_command(command) {
        return None;
    }
    let command = command.trim();
    // Multi-line entries would execute immediately when inserted into the PTY.
    // Commands are still fully usable from the shell's own history.
    if command.is_empty() || command.contains(['\n', '\r']) || command.ends_with('\\') {
        None
    } else {
        Some(command.to_owned())
    }
}

/// Cap the bytes read from one history file. `MAX_ENTRIES` only bounds the
/// parsed entries, so a huge file would still be read into memory first.
const MAX_HISTORY_FILE_BYTES: u64 = 4 * 1024 * 1024;

fn history_files(shell: &str) -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let histfile = std::env::var_os("HISTFILE")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty());
    match shell {
        "zsh" => histfile
            .or_else(|| home.map(|home| home.join(".zsh_history")))
            .into_iter()
            .collect(),
        "bash" => histfile
            .or_else(|| home.map(|home| home.join(".bash_history")))
            .into_iter()
            .collect(),
        // Fish does not honour `$HISTFILE`; reading one inherited from a
        // bash/zsh parent would parse zero entries and hide current-session
        // commands.
        "fish" => {
            let base = std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .filter(|path| !path.as_os_str().is_empty())
                .or_else(|| home.map(|home| home.join(".local/share")));
            base.map(|base| base.join("fish/fish_history"))
                .into_iter()
                .collect()
        }
        _ => Vec::new(),
    }
}

#[derive(Clone, Debug)]
struct RawEntry {
    command: String,
    when: u64,
}

fn read_history_file(path: &std::path::Path) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let mut bytes = Vec::new();
    if len > MAX_HISTORY_FILE_BYTES {
        file.seek(SeekFrom::Start(len - MAX_HISTORY_FILE_BYTES))?;
        file.read_to_end(&mut bytes)?;
        // Drop the partial first line so the parser does not see a truncated
        // command.
        if let Some(newline) = bytes.iter().position(|byte| *byte == b'\n') {
            bytes.drain(..=newline);
        }
    } else {
        file.read_to_end(&mut bytes)?;
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn parse_history(shell: &str, text: &str) -> Vec<RawEntry> {
    match shell {
        "zsh" => parse_zsh(text),
        "bash" => parse_bash(text),
        "fish" => parse_fish(text),
        _ => Vec::new(),
    }
}

fn parse_zsh(text: &str) -> Vec<RawEntry> {
    let mut entries = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(": ") {
            // Extended history: `: 1234567890:0;command`.
            let Some((meta, command)) = rest.split_once(';') else {
                continue;
            };
            let when = meta
                .split(':')
                .next()
                .and_then(|value| value.trim().parse().ok())
                .unwrap_or(0);
            entries.push(RawEntry {
                command: command.to_owned(),
                when,
            });
        } else if !line.starts_with(':') {
            entries.push(RawEntry {
                command: line.to_owned(),
                when: 0,
            });
        }
    }
    entries
}

fn parse_bash(text: &str) -> Vec<RawEntry> {
    let mut entries = Vec::new();
    let mut when = 0;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix('#') {
            if let Ok(timestamp) = value.trim().parse() {
                when = timestamp;
                continue;
            }
        }
        entries.push(RawEntry {
            command: line.to_owned(),
            when,
        });
        when = 0;
    }
    entries
}

fn parse_fish(text: &str) -> Vec<RawEntry> {
    let mut entries = Vec::new();
    let mut pending: Option<RawEntry> = None;
    for line in text.lines() {
        if let Some(command) = line.strip_prefix("- cmd: ") {
            if let Some(entry) = pending.take() {
                entries.push(entry);
            }
            pending = Some(RawEntry {
                command: fish_unescape(command),
                when: 0,
            });
        } else if let Some(value) = line.strip_prefix("  when: ") {
            if let Some(entry) = pending.as_mut() {
                entry.when = value.trim().parse().unwrap_or(0);
            }
        }
    }
    if let Some(entry) = pending {
        entries.push(entry);
    }
    entries
}

fn fish_unescape(command: &str) -> String {
    command.replace("\\n", "\n").replace("\\\\", "\\")
}

struct LowerChars {
    chars: Vec<char>,
}

impl LowerChars {
    fn new(text: &str) -> Self {
        Self {
            chars: text.chars().flat_map(|ch| ch.to_lowercase()).collect(),
        }
    }
}

/// Greedy subsequence score with bonuses for consecutive and word-boundary
/// matches. It is intentionally small so matching 10k entries stays fast.
fn fuzzy_score(query: &str, candidate: &str) -> Option<i32> {
    let query = LowerChars::new(query);
    let candidate = LowerChars::new(candidate);
    if query.chars.is_empty() {
        return Some(0);
    }
    let mut cursor = 0;
    let mut previous: Option<usize> = None;
    let mut score = 0;
    for wanted in query.chars {
        let index =
            (cursor..candidate.chars.len()).find(|&index| candidate.chars[index] == wanted)?;
        if let Some(previous) = previous {
            if index == previous + 1 {
                score += 5;
            } else {
                score -= (index - previous - 1).min(20) as i32;
            }
        }
        let boundary = index == 0
            || candidate.chars[index - 1].is_whitespace()
            || matches!(candidate.chars[index - 1], '/' | '\\' | '-' | '_' | '.');
        if boundary {
            score += 3;
        }
        score += 1;
        previous = Some(index);
        cursor = index + 1;
    }
    Some(score)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zsh_extended_history_uses_timestamp_and_plain_lines() {
        let text =
            ": 1700000000:0;cargo test -- --nocapture\nplain command\n: 1700000100:0;git status\n";
        let history = History::from_text("/bin/zsh", text);
        assert_eq!(history.len(), 3);
        let suggestions = history.search("", 10);
        assert!(suggestions.contains(&"cargo test -- --nocapture".to_owned()));
        assert!(suggestions.contains(&"git status".to_owned()));
    }

    #[test]
    fn bash_timestamp_comments_are_not_commands() {
        let history = History::from_text("/bin/bash", "#1700000000\nls -la\n#1700000100\npwd\n");
        assert_eq!(history.len(), 2);
        assert!(!history
            .search("", 10)
            .iter()
            .any(|command| command.starts_with('#')));
    }

    #[test]
    fn fish_history_reads_cmd_entries_and_skips_metadata() {
        let text = "- cmd: gh pr view\n  when: 1700000000\n  paths:\n    - /tmp\n- cmd: echo hi\\n\n  when: 1700000100\n";
        let history = History::from_text("/usr/bin/fish", text);
        assert!(history.search("", 10).contains(&"gh pr view".to_owned()));
        // Multi-line commands are deliberately not offered because Enter
        // would run them immediately.
        assert!(!history
            .search("", 10)
            .iter()
            .any(|command| command.contains('\n')));
    }

    #[test]
    fn suggestion_matches_the_typed_command_prefix() {
        let mut history = History::default();
        history.record_at("cargo test -- --nocapture", 1);
        history.record_at("git checkout main", 2);

        let suggestion = history.suggest("cargo te").unwrap();
        assert_eq!(suggestion.command, "cargo test -- --nocapture");
        assert_eq!(suggestion.suffix, "st -- --nocapture");
        // A prompt-stripped line may keep the separating space.
        assert_eq!(
            history.suggest(" cargo te").unwrap().command,
            suggestion.command
        );
        assert!(history.suggest("").is_none());
    }

    #[test]
    fn suggestion_rejects_argument_fragments() {
        let mut history = History::default();
        history.record_at("cat file", 1);
        // The typed command is `echo`, so the trailing `c` must not match the
        // start of another command.
        assert!(history.suggest("echo c").is_none());
    }

    #[test]
    fn suggestion_prefers_more_frecent_commands() {
        let mut history = History::default();
        history.record_at("git checkout main", 10);
        history.record_at("git checkout feature", 10);
        history.record_at("git checkout feature", 10);

        let suggestion = history.suggest("git checkout").unwrap();
        assert_eq!(suggestion.command, "git checkout feature");
    }

    #[test]
    fn fuzzy_search_is_case_insensitive_and_ordered() {
        let mut history = History::default();
        history.record_at("cargo test -- --nocapture", 1);
        history.record_at("git checkout main", 2);
        history.record_at("gh pr view", 3);

        let results = history.search("ct", 10);
        assert_eq!(
            results.first().map(String::as_str),
            Some("cargo test -- --nocapture")
        );
        assert!(results.contains(&"git checkout main".to_owned()));
    }

    #[test]
    fn search_handles_ten_thousand_entries() {
        let mut history = History::default();
        for index in 0..MAX_ENTRIES {
            history.record_at(&format!("command-{index} --flag"), index as u64);
        }
        let results = history.search("cmd9999", 10);
        assert_eq!(
            results.first().map(String::as_str),
            Some("command-9999 --flag")
        );
    }

    #[test]
    fn duplicate_history_entries_are_merged() {
        let text = "ls\nls\nls\npwd\n";
        let history = History::from_text("/bin/bash", text);
        assert_eq!(history.len(), 2);
        let suggestions = history.search("", 10);
        assert_eq!(suggestions.first().map(String::as_str), Some("ls"));
    }

    #[test]
    fn fuzzy_score_requires_a_subsequence() {
        assert!(fuzzy_score("abc", "a-b-c").is_some());
        assert!(fuzzy_score("abc", "acb").is_none());
        assert!(fuzzy_score("", "anything").is_some());
    }

    #[test]
    fn suggestion_handles_multibyte_prefixes() {
        let mut history = History::default();
        history.record_at("echo café", 1);
        let suggestion = history.suggest("echo caf").unwrap();
        assert_eq!(suggestion.suffix, "é");
    }

    #[test]
    fn commands_with_a_leading_space_are_never_recorded() {
        let mut history = History::default();
        history.record_at(" secret-token", 1);
        history.record_at("\tsecret-token", 2);
        assert_eq!(history.len(), 0);
        assert!(history.search("", 10).is_empty());
    }

    #[test]
    fn exec_wrapper_fragments_are_never_recorded() {
        let mut history = History::default();
        for command in [
            "builtin cd -- '/repo' && eval 'git log --oneline'",
            "__repterm_status=$?",
            "(exit \"$__repterm_status\")",
            "builtin printf '\\n__REPTERM_EXEC_END_1__:%s\\n' \"$__repterm_status\"",
            "REPTERM_EVENTS=/tmp/events; __repterm_in_command=0",
            "__repterm_preexec",
        ] {
            history.record(command);
        }
        assert_eq!(history.len(), 0);
        assert!(history.search("", 10).is_empty());
    }

    #[test]
    fn legitimate_commands_mentioning_wrapper_names_are_recorded() {
        let mut history = History::default();
        for command in [
            "echo REPTERM_EVENTS",
            "git commit -m '__repterm_status'",
            "grep __REPTERM_EXEC_BEGIN_ src/app/exec_run.rs",
            "builtin cd -- /tmp && git status",
            "(exit 1)",
        ] {
            history.record(command);
        }
        assert_eq!(history.len(), 5);
        for command in [
            "echo REPTERM_EVENTS",
            "git commit -m '__repterm_status'",
            "grep __REPTERM_EXEC_BEGIN_ src/app/exec_run.rs",
            "builtin cd -- /tmp && git status",
            "(exit 1)",
        ] {
            assert!(history.search(command, 10).contains(&command.to_owned()));
        }
    }

    #[test]
    fn history_files_with_leading_space_entries_are_skipped() {
        let history = History::from_text("/bin/bash", " ls\npwd\n");
        assert_eq!(history.len(), 1);
        assert_eq!(history.search("", 10), vec!["pwd".to_owned()]);
    }

    #[test]
    fn marker_history_is_merged_when_a_history_file_was_loaded() {
        let mut history = History::from_text("/bin/bash", "ls\n");
        history.record("git status");
        assert_eq!(history.len(), 2);
        assert_eq!(
            history.search("git status", 10),
            vec!["git status".to_owned()]
        );
    }

    #[test]
    fn marker_history_is_recorded_without_a_history_file() {
        let mut history = History::default();
        history.record("secret-token");
        assert_eq!(history.len(), 1);
        assert_eq!(
            history.search("secret", 10),
            vec!["secret-token".to_owned()]
        );
    }
}
