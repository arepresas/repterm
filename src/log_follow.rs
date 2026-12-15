//! View-only log following for terminal panes.
//!
//! A followed pane keeps its PTY process, shell and terminal grid untouched.
//! This module only reads the rendered terminal grid into a bounded, in-memory
//! buffer, then applies severity/regex filters and bookmarks to that copy for
//! the side panel. Logical lines are reconstructed across terminal soft wraps;
//! output remains in the underlying terminal and scrollback.
//!
//! Assumptions for the simplest predictable behaviour:
//! - Follow mode is opt-in per pane so ordinary interactive shells are never
//!   captured.
//! - Pausing freezes the followed view while the command keeps running. The
//!   terminal scroll position is still tracked so resuming catches up on output
//!   that is still inside the terminal's scrollback.
//! - Invalid include/exclude regular expressions are reported in the panel and
//!   ignored for filtering instead of blanking the view.
//! - Bookmarks are in memory and are evicted with their line when the bounded
//!   buffer drops the oldest entries.

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use egui_term::RenderableContent;
use regex::{Regex, RegexBuilder};
use std::collections::VecDeque;
use std::time::Instant;

/// Maximum retained logical lines per followed pane.
pub const MAX_LOG_LINES: usize = 5_000;
/// Maximum retained text bytes per followed pane.
pub const MAX_LOG_BYTES: usize = 1_048_576;
/// Maximum bytes captured from one logical line.
pub const MAX_LOG_LINE_BYTES: usize = 4_096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LogSeverity {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Critical,
    Unknown,
}

impl LogSeverity {
    pub const ALL: [Self; 7] = [
        Self::Trace,
        Self::Debug,
        Self::Info,
        Self::Warn,
        Self::Error,
        Self::Critical,
        Self::Unknown,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
            Self::Critical => "CRIT",
            Self::Unknown => "OTHER",
        }
    }

    /// Best-effort severity detection from a rendered log line. Common plain
    /// text tokens, `level=...`/JSON values, syslog `<N>` priorities and
    /// Android-style `E/` prefixes are recognized; lines without a level are
    /// `Unknown`. The highest recognized severity on the line wins.
    pub fn parse(line: &str) -> Self {
        let line = line.trim_start();
        if let Some(prefix) = line.strip_prefix('<') {
            if let Some(end) = prefix.find('>') {
                if end <= 2 && all_digits(&prefix[..end]) {
                    if let Ok(priority) = prefix[..end].parse::<u8>() {
                        return match priority {
                            0..=2 => Self::Critical,
                            3 => Self::Error,
                            4 => Self::Warn,
                            5 | 6 => Self::Info,
                            7 => Self::Debug,
                            _ => Self::Unknown,
                        };
                    }
                }
            }
        }
        let bytes = line.as_bytes();
        if bytes.len() >= 2 && bytes[1] == b'/' {
            match bytes[0].to_ascii_lowercase() {
                b'f' => return Self::Critical,
                b'e' => return Self::Error,
                b'w' => return Self::Warn,
                b'i' => return Self::Info,
                b'd' => return Self::Debug,
                b'v' => return Self::Trace,
                _ => {}
            }
        }

        let mut best = Self::Unknown;
        let mut token_start = None;
        for (index, ch) in line.char_indices() {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                token_start.get_or_insert(index);
            } else if let Some(start) = token_start.take() {
                consider_token(&line[start..index], &mut best);
            }
        }
        if let Some(start) = token_start {
            consider_token(&line[start..], &mut best);
        }
        best
    }
}

fn all_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn consider_token(token: &str, best: &mut LogSeverity) {
    let severity = if token.eq_ignore_ascii_case("fatal")
        || token.eq_ignore_ascii_case("critical")
        || token.eq_ignore_ascii_case("crit")
        || token.eq_ignore_ascii_case("panic")
        || token.eq_ignore_ascii_case("emerg")
        || token.eq_ignore_ascii_case("emergency")
        || token.eq_ignore_ascii_case("alert")
    {
        LogSeverity::Critical
    } else if token.eq_ignore_ascii_case("error")
        || token.eq_ignore_ascii_case("err")
        || token.eq_ignore_ascii_case("severe")
    {
        LogSeverity::Error
    } else if token.eq_ignore_ascii_case("warn") || token.eq_ignore_ascii_case("warning") {
        LogSeverity::Warn
    } else if token.eq_ignore_ascii_case("info")
        || token.eq_ignore_ascii_case("information")
        || token.eq_ignore_ascii_case("notice")
    {
        LogSeverity::Info
    } else if token.eq_ignore_ascii_case("debug") || token.eq_ignore_ascii_case("dbg") {
        LogSeverity::Debug
    } else if token.eq_ignore_ascii_case("trace") || token.eq_ignore_ascii_case("verbose") {
        LogSeverity::Trace
    } else {
        LogSeverity::Unknown
    };
    if severity_rank(severity) > severity_rank(*best) {
        *best = severity;
    }
}

fn severity_rank(severity: LogSeverity) -> u8 {
    match severity {
        LogSeverity::Unknown => 0,
        LogSeverity::Trace => 1,
        LogSeverity::Debug => 2,
        LogSeverity::Info => 3,
        LogSeverity::Warn => 4,
        LogSeverity::Error => 5,
        LogSeverity::Critical => 6,
    }
}

/// Set of enabled severities for a log filter. All severities are enabled by
/// default so turning on follow mode shows every line immediately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeverityMask(u8);

impl Default for SeverityMask {
    fn default() -> Self {
        Self::all()
    }
}

impl SeverityMask {
    pub fn all() -> Self {
        Self(0b0111_1111)
    }

    #[allow(dead_code)]
    pub fn none() -> Self {
        Self(0)
    }

    fn bit(severity: LogSeverity) -> u8 {
        1 << severity as u8
    }

    pub fn contains(self, severity: LogSeverity) -> bool {
        self.0 & Self::bit(severity) != 0
    }

    pub fn set(&mut self, severity: LogSeverity, enabled: bool) {
        if enabled {
            self.0 |= Self::bit(severity);
        } else {
            self.0 &= !Self::bit(severity);
        }
    }

    #[allow(dead_code)]
    pub fn is_enabled(self, severity: LogSeverity) -> bool {
        self.contains(severity)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogFilter {
    pub severities: SeverityMask,
    pub include: String,
    pub exclude: String,
    pub case_sensitive: bool,
    pub bookmarks_only: bool,
}

impl LogFilter {
    /// Compiles the regular expressions. Invalid patterns are reported and left
    /// unconstrained so the rest of the filter still applies predictably.
    pub fn compile(&self) -> (CompiledFilter, Option<String>) {
        let mut errors = Vec::new();
        let include = compile_regex(&self.include, self.case_sensitive, "include", &mut errors);
        let exclude = compile_regex(&self.exclude, self.case_sensitive, "exclude", &mut errors);
        (
            CompiledFilter {
                severities: self.severities,
                include,
                exclude,
                bookmarks_only: self.bookmarks_only,
            },
            (!errors.is_empty()).then(|| errors.join("; ")),
        )
    }
}

fn compile_regex(
    pattern: &str,
    case_sensitive: bool,
    name: &str,
    errors: &mut Vec<String>,
) -> Option<Regex> {
    if pattern.trim().is_empty() {
        return None;
    }
    match RegexBuilder::new(pattern)
        .case_insensitive(!case_sensitive)
        .build()
    {
        Ok(regex) => Some(regex),
        Err(error) => {
            errors.push(format!("{name} regex: {error}"));
            None
        }
    }
}

#[derive(Clone, Debug)]
pub struct CompiledFilter {
    pub severities: SeverityMask,
    include: Option<Regex>,
    exclude: Option<Regex>,
    pub bookmarks_only: bool,
}

impl CompiledFilter {
    pub fn matches(&self, line: &LogLine) -> bool {
        if !self.severities.contains(line.severity) {
            return false;
        }
        if self.bookmarks_only && !line.bookmarked {
            return false;
        }
        if let Some(exclude) = &self.exclude {
            if exclude.is_match(&line.text) {
                return false;
            }
        }
        if let Some(include) = &self.include {
            if !include.is_match(&line.text) {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogLine {
    pub id: u64,
    pub text: String,
    /// Milliseconds since follow mode started for this pane.
    pub offset_ms: u64,
    pub severity: LogSeverity,
    pub bookmarked: bool,
    /// Monotonic terminal stream line for jumping back into scrollback.
    pub stream_line: Option<i64>,
}

#[derive(Clone, Debug, Default)]
struct CaptureState {
    initialized: bool,
    scroll: i64,
    history: usize,
    rows: Vec<u64>,
    /// Stream line of the last logical row examined, including blank rows.
    last_line: Option<i64>,
}

pub struct LogFollow {
    active: bool,
    paused: bool,
    started: Option<Instant>,
    lines: VecDeque<LogLine>,
    /// Ids of lines matching the compiled filter, in oldest-to-newest order.
    visible: VecDeque<u64>,
    total_bytes: usize,
    bookmarks: usize,
    next_id: u64,
    filter: LogFilter,
    compiled: CompiledFilter,
    filter_error: Option<String>,
    last_stream_line: Option<i64>,
    capture: CaptureState,
    max_lines: usize,
    max_bytes: usize,
}

impl Default for LogFollow {
    fn default() -> Self {
        Self::new()
    }
}

impl LogFollow {
    pub fn new() -> Self {
        Self::with_limits(MAX_LOG_LINES, MAX_LOG_BYTES)
    }

    pub fn with_limits(max_lines: usize, max_bytes: usize) -> Self {
        let max_lines = max_lines.max(1);
        let max_bytes = max_bytes.max(1);
        let filter = LogFilter::default();
        let (compiled, filter_error) = filter.compile();
        Self {
            active: false,
            paused: false,
            started: None,
            lines: VecDeque::new(),
            visible: VecDeque::new(),
            total_bytes: 0,
            bookmarks: 0,
            next_id: 0,
            filter,
            compiled,
            filter_error,
            last_stream_line: None,
            capture: CaptureState::default(),
            max_lines,
            max_bytes,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn filter(&self) -> &LogFilter {
        &self.filter
    }

    pub fn filter_error(&self) -> Option<&str> {
        self.filter_error.as_deref()
    }

    #[allow(dead_code)]
    pub fn started_at(&self) -> Option<Instant> {
        self.started
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.started
            .map(|started| started.elapsed().as_millis() as u64)
            .unwrap_or(0)
    }

    /// Enables follow mode for a fresh session. The filter settings are kept
    /// across sessions; captured lines and bookmarks start empty.
    pub fn start(&mut self) {
        self.active = true;
        self.paused = false;
        self.started = Some(Instant::now());
        self.capture = CaptureState::default();
        self.last_stream_line = None;
        self.clear();
    }

    /// Hides follow mode without touching the pane or its PTY process.
    pub fn stop(&mut self) {
        self.active = false;
        self.paused = false;
    }

    #[allow(dead_code)]
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    pub fn toggle_pause(&mut self) {
        self.paused = !self.paused;
    }

    /// Drops the captured view without changing the filter or the terminal.
    pub fn clear(&mut self) {
        self.lines.clear();
        self.visible.clear();
        self.total_bytes = 0;
        self.bookmarks = 0;
        self.next_id = 0;
    }

    pub fn set_filter(&mut self, filter: LogFilter) {
        let (compiled, error) = filter.compile();
        self.filter = filter;
        self.compiled = compiled;
        self.filter_error = error;
        self.rebuild_visible();
    }

    fn rebuild_visible(&mut self) {
        let visible = self
            .lines
            .iter()
            .filter(|line| self.compiled.matches(line))
            .map(|line| line.id)
            .collect();
        self.visible = visible;
    }

    pub fn total_count(&self) -> usize {
        self.lines.len()
    }

    pub fn visible_count(&self) -> usize {
        self.visible.len()
    }

    pub fn bookmark_count(&self) -> usize {
        self.bookmarks
    }

    pub fn visible_line(&self, index: usize) -> Option<&LogLine> {
        let id = *self.visible.get(index)?;
        self.line(id)
    }

    pub fn line(&self, id: u64) -> Option<&LogLine> {
        let index = self.index_of(id)?;
        self.lines.get(index)
    }

    #[allow(dead_code)]
    pub fn lines(&self) -> impl DoubleEndedIterator<Item = &LogLine> {
        self.lines.iter()
    }

    #[allow(dead_code)]
    pub fn visible_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.visible.iter().copied()
    }

    fn index_of(&self, id: u64) -> Option<usize> {
        let front = self.lines.front()?.id;
        if id < front {
            return None;
        }
        let index = (id - front) as usize;
        (index < self.lines.len()).then_some(index)
    }

    pub fn toggle_bookmark(&mut self, id: u64) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        let Some(line) = self.lines.get_mut(index) else {
            return false;
        };
        line.bookmarked = !line.bookmarked;
        let bookmarked = line.bookmarked;
        if bookmarked {
            self.bookmarks = self.bookmarks.saturating_add(1);
        } else {
            self.bookmarks = self.bookmarks.saturating_sub(1);
        }
        if self.compiled.bookmarks_only {
            self.rebuild_visible();
        }
        bookmarked
    }

    /// Current alacritty grid line for a stream line, used to jump back into
    /// the pane's scrollback without modifying its contents.
    pub fn current_grid_line(&self, stream_line: i64) -> i32 {
        stream_line
            .saturating_sub(self.capture.scroll)
            .clamp(i32::MIN as i64, i32::MAX as i64) as i32
    }

    /// Fine-grained ingestion used by the capture path and tests. Updates the
    /// newest logical line in place when its stream line is unchanged.
    pub fn ingest_line(&mut self, stream_line: i64, raw: &str, offset_ms: u64) {
        if self.paused {
            return;
        }
        let text = raw.trim_end_matches(['\r', '\n']);
        if text.trim().is_empty() {
            return;
        }
        let max_line_bytes = MAX_LOG_LINE_BYTES.min(self.max_bytes).max(1);
        let text = truncate_line(text, max_line_bytes);

        match self.last_stream_line {
            Some(last) if stream_line < last => {}
            Some(last) if stream_line == last => {
                if let Some(index) = self.lines.len().checked_sub(1) {
                    let line = &mut self.lines[index];
                    if line.stream_line == Some(stream_line) {
                        if line.text == text {
                            return;
                        }
                        self.total_bytes = self.total_bytes.saturating_sub(line.text.len());
                        line.text = text;
                        self.total_bytes = self.total_bytes.saturating_add(line.text.len());
                        line.severity = LogSeverity::parse(&line.text);
                        let id = line.id;
                        let now_matches = self.compiled.matches(line);
                        let was_visible = self.visible.back().copied() == Some(id);
                        if was_visible && !now_matches {
                            self.visible.pop_back();
                        } else if !was_visible && now_matches {
                            self.visible.push_back(id);
                        }
                        self.enforce_bounds();
                        return;
                    }
                }
                if !self.lines.is_empty() {
                    self.push_ingested(stream_line, text, offset_ms);
                }
            }
            _ => {
                self.push_ingested(stream_line, text, offset_ms);
            }
        }
    }

    fn push_ingested(&mut self, stream_line: i64, text: String, offset_ms: u64) {
        self.next_id = self.next_id.saturating_add(1).max(1);
        let id = self.next_id;
        let severity = LogSeverity::parse(&text);
        let line = LogLine {
            id,
            text,
            offset_ms,
            severity,
            bookmarked: false,
            stream_line: Some(stream_line),
        };
        self.total_bytes = self.total_bytes.saturating_add(line.text.len());
        let matches = self.compiled.matches(&line);
        self.lines.push_back(line);
        if matches {
            self.visible.push_back(id);
        }
        self.last_stream_line = Some(stream_line);
        self.enforce_bounds();
    }

    /// Convenience ingestion for non-terminal callers/tests: assigns the next
    /// sequential stream line and returns the new or updated line id.
    #[allow(dead_code)]
    pub fn push_line(&mut self, text: &str, offset_ms: u64) -> Option<u64> {
        let stream_line = self
            .last_stream_line
            .map_or(0, |line| line.saturating_add(1));
        self.ingest_line(stream_line, text, offset_ms);
        self.lines.back().map(|line| line.id)
    }

    fn enforce_bounds(&mut self) {
        while self.lines.len() > self.max_lines || self.total_bytes > self.max_bytes {
            let Some(front) = self.lines.pop_front() else {
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(front.text.len());
            if front.bookmarked {
                self.bookmarks = self.bookmarks.saturating_sub(1);
            }
            if self.visible.front().copied() == Some(front.id) {
                self.visible.pop_front();
            }
        }
    }

    /// Updates the scroll baseline and, unless paused, captures new logical
    /// lines from the rendered terminal grid. The grid is only read.
    pub fn ingest_content(&mut self, content: &RenderableContent, now_ms: u64) {
        if !self.active {
            return;
        }
        let history = content.grid.history_size();
        let rows = screen_row_hashes(content);
        if !self.capture.initialized {
            self.capture.initialized = true;
            self.capture.history = history;
            self.capture.rows = rows;
            self.capture.scroll = 0;
        } else {
            let delta = scroll_delta(self.capture.history, &self.capture.rows, history, &rows);
            self.capture.scroll = self.capture.scroll.saturating_add(delta);
            self.capture.history = history;
            self.capture.rows = rows;
        }
        if self.paused {
            return;
        }
        self.capture_lines(content, now_ms);
    }

    fn capture_lines(&mut self, content: &RenderableContent, now_ms: u64) {
        let columns = content.grid.columns();
        if columns == 0 || content.grid.screen_lines() == 0 {
            return;
        }
        let top = content.grid.topmost_line().0;
        let bottom = content.grid.bottommost_line().0;
        let cursor = content.grid.cursor.point.line.0.clamp(top, bottom);
        let scroll = self.capture.scroll;
        let start = match self.capture.last_line {
            Some(last) => last
                .saturating_sub(scroll)
                .clamp(i64::from(top), i64::from(cursor)) as i32,
            None => top,
        };
        if start > cursor {
            return;
        }
        let last_column = content.grid.last_column();
        let mut row = start;
        while row <= cursor {
            let start_row = row;
            let mut text = String::new();
            loop {
                let grid_row = &content.grid[Line(row)];
                for column in 0..columns {
                    let cell = &grid_row[Column(column)];
                    if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                        continue;
                    }
                    text.push(cell.c);
                }
                let wraps = row < cursor
                    && content.grid[Line(row)][last_column]
                        .flags
                        .contains(Flags::WRAPLINE);
                if wraps {
                    row += 1;
                } else {
                    break;
                }
            }
            let stream_line = i64::from(start_row) + scroll;
            let cleaned = text.trim_end().to_owned();
            if !cleaned.is_empty() {
                self.ingest_line(stream_line, &cleaned, now_ms);
            }
            self.capture.last_line = Some(stream_line);
            row += 1;
        }
    }
}

fn truncate_line(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    if max_bytes <= 3 {
        return text.chars().take(max_bytes).collect();
    }
    let mut end = max_bytes - 3;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + 3);
    out.push_str(&text[..end]);
    out.push_str("...");
    out
}

pub fn format_relative_ms(offset_ms: u64) -> String {
    let seconds = offset_ms / 1000;
    let tenths = (offset_ms % 1000) / 100;
    if seconds < 60 {
        format!("+{seconds}.{tenths}s")
    } else if seconds < 3600 {
        format!("+{}m{:02}s", seconds / 60, seconds % 60)
    } else {
        format!(
            "+{}h{:02}m{:02}s",
            seconds / 3600,
            (seconds % 3600) / 60,
            seconds % 60
        )
    }
}

fn screen_row_hashes(content: &RenderableContent) -> Vec<u64> {
    let screen = content.grid.screen_lines();
    let columns = content.grid.columns();
    let mut hashes: Vec<u64> = (0..screen as i32)
        .map(|line| {
            let row = &content.grid[Line(line)];
            let mut hash = 0xcbf2_9ce4_8422_2325u64;
            for column in 0..columns {
                hash ^= u64::from(row[Column(column)].c as u32);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            hash
        })
        .collect();
    let mut blank = 0xcbf2_9ce4_8422_2325u64;
    for _ in 0..columns {
        blank ^= u64::from(' ' as u32);
        blank = blank.wrapping_mul(0x0000_0100_0000_01b3);
    }
    while hashes.last() == Some(&blank) {
        hashes.pop();
    }
    hashes
}

fn scroll_delta(prev_history: usize, prev_rows: &[u64], history: usize, rows: &[u64]) -> i64 {
    if history > prev_history {
        let by_history = (history - prev_history) as i64;
        let by_screen = screen_scroll_delta(prev_rows, rows) as i64;
        return by_history.max(by_screen);
    }
    // History can shrink without the visible rows moving (for example CSI 3J
    // clears scrollback). Never move stream coordinates backwards; otherwise
    // subsequent output falls below `last_stream_line` and is dropped.
    screen_scroll_delta(prev_rows, rows) as i64
}

fn screen_scroll_delta(prev: &[u64], current: &[u64]) -> usize {
    let len = prev.len().min(current.len());
    if len < 2 || prev[..len] == current[..len] {
        return 0;
    }
    for shift in 1..len {
        let overlap = len - shift;
        if overlap == 0 {
            break;
        }
        if (0..overlap).all(|index| prev[index + shift] == current[index]) {
            return shift;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::term::{Config, Term};
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    fn renderable(term: &mut Term<VoidListener>) -> RenderableContent {
        RenderableContent {
            grid: term.grid().clone(),
            cursor: term.grid_mut().cursor_cell().clone(),
            terminal_mode: *term.mode(),
            ..RenderableContent::default()
        }
    }

    fn terminal(columns: usize, lines: usize) -> Term<VoidListener> {
        terminal_with_history(columns, lines, Config::default().scrolling_history)
    }

    fn terminal_with_history(columns: usize, lines: usize, history: usize) -> Term<VoidListener> {
        Term::new(
            Config {
                scrolling_history: history,
                ..Config::default()
            },
            &TermSize::new(columns, lines),
            VoidListener,
        )
    }

    fn write(term: &mut Term<VoidListener>, text: &str) {
        Processor::<StdSyncHandler>::new().advance(term, text.as_bytes());
    }

    fn texts(log: &LogFollow) -> Vec<&str> {
        (0..log.visible_count())
            .filter_map(|index| log.visible_line(index))
            .map(|line| line.text.as_str())
            .collect()
    }

    #[test]
    fn severity_parsing_covers_common_log_formats() {
        assert_eq!(
            LogSeverity::parse("2026-01-01 ERROR failed to connect"),
            LogSeverity::Error
        );
        assert_eq!(
            LogSeverity::parse("level=warning retrying"),
            LogSeverity::Warn
        );
        assert_eq!(
            LogSeverity::parse(r#"{"level":"info","msg":"ready"}"#),
            LogSeverity::Info
        );
        assert_eq!(LogSeverity::parse("[debug] cache hit"), LogSeverity::Debug);
        assert_eq!(LogSeverity::parse("TRACE span"), LogSeverity::Trace);
        assert_eq!(
            LogSeverity::parse("FATAL: cannot continue"),
            LogSeverity::Critical
        );
        assert_eq!(LogSeverity::parse("<3>host app: boom"), LogSeverity::Error);
        assert_eq!(
            LogSeverity::parse("E/ActivityManager: died"),
            LogSeverity::Error
        );
        assert_eq!(
            LogSeverity::parse("F/libc: fatal crash"),
            LogSeverity::Critical
        );
        assert_eq!(
            LogSeverity::parse("plain output line"),
            LogSeverity::Unknown
        );
        // Substrings inside ordinary words must not be classified.
        assert_eq!(
            LogSeverity::parse("terrorize the info desk"),
            LogSeverity::Info
        );
        assert_eq!(LogSeverity::parse("errorless"), LogSeverity::Unknown);
    }

    #[test]
    fn severity_and_regex_filters_update_visible_lines() {
        let mut log = LogFollow::new();
        log.start();
        log.push_line("INFO ready", 0);
        log.push_line("WARN disk almost full", 100);
        log.push_line("ERROR connection refused", 200);
        log.push_line("DEBUG retry 1", 300);

        let mut filter = LogFilter::default();
        filter.severities.set(LogSeverity::Error, false);
        filter.severities.set(LogSeverity::Warn, true);
        filter.severities.set(LogSeverity::Info, true);
        filter.severities.set(LogSeverity::Debug, false);
        filter.severities.set(LogSeverity::Trace, false);
        filter.severities.set(LogSeverity::Critical, false);
        filter.severities.set(LogSeverity::Unknown, false);
        log.set_filter(filter.clone());
        assert_eq!(texts(&log), vec!["INFO ready", "WARN disk almost full"]);

        filter.severities.set(LogSeverity::Error, true);
        filter.include = "connection|disk".to_owned();
        log.set_filter(filter.clone());
        assert_eq!(
            texts(&log),
            vec!["WARN disk almost full", "ERROR connection refused"]
        );

        filter.exclude = "disk".to_owned();
        log.set_filter(filter.clone());
        assert_eq!(texts(&log), vec!["ERROR connection refused"]);

        // Case-insensitive by default, explicit case sensitivity is honoured.
        filter.exclude.clear();
        filter.include = "ERROR".to_owned();
        log.set_filter(filter.clone());
        assert_eq!(log.visible_count(), 1);
        filter.include = "error".to_owned();
        log.set_filter(filter.clone());
        assert_eq!(log.visible_count(), 1);
        filter.case_sensitive = true;
        log.set_filter(filter);
        assert_eq!(log.visible_count(), 0);
    }

    #[test]
    fn invalid_regex_is_reported_and_does_not_blank_the_view() {
        let mut log = LogFollow::new();
        log.start();
        log.push_line("ERROR one", 0);
        log.push_line("INFO two", 1);
        let filter = LogFilter {
            include: "[".to_owned(),
            ..LogFilter::default()
        };
        log.set_filter(filter);
        assert!(log.filter_error().unwrap().contains("include regex"));
        assert_eq!(log.visible_count(), 2);
    }

    #[test]
    fn buffer_bounds_trim_oldest_lines_and_keep_visible_cache_valid() {
        let mut log = LogFollow::with_limits(4, 64);
        log.start();
        for index in 0..10 {
            log.push_line(&format!("INFO line-{index}"), index);
        }
        assert!(log.total_count() <= 4);
        assert_eq!(texts(&log).last().copied(), Some("INFO line-9"));
        assert!(log.lines().all(|line| line.text.len() <= 64));

        let mut byte_log = LogFollow::with_limits(100, 40);
        byte_log.start();
        for index in 0..10 {
            byte_log.push_line(&format!("ERROR entry-{index}-xxxxxxxx"), index);
        }
        assert!(byte_log.total_count() <= 10);
        let stored: usize = byte_log.lines().map(|line| line.text.len()).sum();
        assert!(stored <= 40, "stored {stored} bytes");
        assert_eq!(
            byte_log.lines().last().map(|line| line.id),
            byte_log
                .visible_line(byte_log.visible_count().saturating_sub(1))
                .map(|line| line.id)
        );
    }

    #[test]
    fn long_lines_are_truncated_without_breaking_utf8() {
        let mut log = LogFollow::with_limits(10, 64);
        log.start();
        let long = format!("INFO {}", "é".repeat(100));
        log.push_line(&long, 0);
        let stored = log.lines().last().unwrap();
        assert!(stored.text.len() <= 64);
        assert!(stored.text.is_char_boundary(stored.text.len()));
        assert!(stored.text.ends_with("..."));
    }

    #[test]
    fn bookmarks_survive_filters_and_bookmark_only_view() {
        let mut log = LogFollow::new();
        log.start();
        log.push_line("INFO one", 0);
        let bookmarked_id = log.push_line("ERROR two", 10).unwrap();
        log.push_line("WARN three", 20);
        assert!(log.toggle_bookmark(bookmarked_id));
        assert_eq!(log.bookmark_count(), 1);

        let mut filter = LogFilter {
            bookmarks_only: true,
            ..LogFilter::default()
        };
        log.set_filter(filter.clone());
        assert_eq!(texts(&log), vec!["ERROR two"]);
        assert!(!log.toggle_bookmark(bookmarked_id));
        assert_eq!(log.visible_count(), 0);
        assert_eq!(log.bookmark_count(), 0);

        filter.bookmarks_only = false;
        log.set_filter(filter);
        assert_eq!(log.visible_count(), 3);
        assert!(!log.toggle_bookmark(999));
    }

    #[test]
    fn wrapped_lines_are_joined_and_bookmarked_as_one_entry() {
        let mut term = terminal(12, 6);
        write(&mut term, "ERROR long message wraps here\r\nINFO next\r\n");
        let content = renderable(&mut term);
        let mut log = LogFollow::new();
        log.start();
        log.ingest_content(&content, 100);

        assert_eq!(log.total_count(), 2);
        assert_eq!(texts(&log)[0], "ERROR long message wraps here");
        assert_eq!(texts(&log)[1], "INFO next");
        let id = log.visible_line(0).unwrap().id;
        assert_eq!(log.visible_line(0).unwrap().severity, LogSeverity::Error);
        log.toggle_bookmark(id);
        assert!(log.visible_line(0).unwrap().bookmarked);
        log.toggle_bookmark(id);
        assert!(!log.visible_line(0).unwrap().bookmarked);
    }

    #[test]
    fn scrollback_lines_are_captured_and_bookmarks_follow_new_output() {
        let mut term = terminal(24, 3);
        write(
            &mut term,
            "ERROR first\r\nINFO second\r\nINFO third\r\nINFO fourth\r\n",
        );
        let mut log = LogFollow::new();
        log.start();
        let content = renderable(&mut term);
        log.ingest_content(&content, 0);
        assert_eq!(
            texts(&log),
            vec!["ERROR first", "INFO second", "INFO third", "INFO fourth"]
        );
        let id = log.visible_line(0).unwrap().id;
        log.toggle_bookmark(id);

        write(&mut term, "ERROR fifth\r\n");
        let content = renderable(&mut term);
        log.ingest_content(&content, 50);
        assert_eq!(
            texts(&log),
            vec![
                "ERROR first",
                "INFO second",
                "INFO third",
                "INFO fourth",
                "ERROR fifth"
            ]
        );
        assert!(log.line(id).unwrap().bookmarked);
        assert_eq!(log.bookmark_count(), 1);
    }

    #[test]
    fn capped_scrollback_keeps_capturing_real_crlf_output() {
        let mut term = terminal_with_history(24, 3, 2);
        let mut log = LogFollow::new();
        log.start();
        for index in 0..12 {
            write(&mut term, &format!("INFO line-{index}\r\n"));
            log.ingest_content(&renderable(&mut term), index);
        }
        let captured = texts(&log);
        for index in 0..12 {
            let expected = format!("INFO line-{index}");
            assert!(
                captured.contains(&expected.as_str()),
                "missing {expected} in {captured:?}"
            );
        }
    }

    #[test]
    fn pause_freezes_view_while_terminal_keeps_running_then_resume_catches_up() {
        let mut term = terminal(24, 4);
        write(&mut term, "INFO before pause\r\n");
        let mut log = LogFollow::new();
        log.start();
        log.ingest_content(&renderable(&mut term), 0);
        assert_eq!(texts(&log), vec!["INFO before pause"]);

        log.set_paused(true);
        write(&mut term, "ERROR during pause\r\n");
        let content = renderable(&mut term);
        // The rendered terminal still contains the new line; the view stays frozen.
        let rendered = content
            .grid
            .display_iter()
            .filter(|indexed| "ERROR during pause".contains(indexed.c))
            .count();
        assert!(rendered > 0);
        log.ingest_content(&content, 100);
        assert_eq!(texts(&log), vec!["INFO before pause"]);

        log.set_paused(false);
        log.ingest_content(&renderable(&mut term), 200);
        assert_eq!(texts(&log), vec!["INFO before pause", "ERROR during pause"]);
    }

    #[test]
    fn updating_same_line_preserves_bookmark_and_timestamp() {
        let mut term = terminal(20, 3);
        write(&mut term, "INFO progress 10%");
        let mut log = LogFollow::new();
        log.start();
        log.ingest_content(&renderable(&mut term), 0);
        let id = log.visible_line(0).unwrap().id;
        log.toggle_bookmark(id);

        write(&mut term, "\rINFO progress 90%");
        log.ingest_content(&renderable(&mut term), 500);
        assert_eq!(log.total_count(), 1);
        let line = log.visible_line(0).unwrap();
        assert_eq!(line.id, id);
        assert_eq!(line.text, "INFO progress 90%");
        assert_eq!(line.offset_ms, 0);
        assert!(line.bookmarked);
    }

    #[test]
    fn relative_timestamps_format_predictably() {
        assert_eq!(format_relative_ms(0), "+0.0s");
        assert_eq!(format_relative_ms(12_345), "+12.3s");
        assert_eq!(format_relative_ms(62_000), "+1m02s");
        assert_eq!(format_relative_ms(3_661_000), "+1h01m01s");
    }

    #[test]
    fn shrinking_history_does_not_drop_subsequent_output() {
        let mut term = terminal(24, 3);
        write(
            &mut term,
            "INFO first\r\nINFO second\r\nINFO third\r\nINFO fourth\r\n",
        );
        let mut log = LogFollow::new();
        log.start();
        log.ingest_content(&renderable(&mut term), 0);
        assert!(texts(&log).contains(&"INFO fourth"));

        write(&mut term, "\x1b[3J");
        assert_eq!(term.grid().history_size(), 0);
        log.ingest_content(&renderable(&mut term), 10);
        write(&mut term, "ERROR after shrink\r\n");
        log.ingest_content(&renderable(&mut term), 20);
        assert!(texts(&log).contains(&"ERROR after shrink"));
    }

    #[test]
    fn clear_does_not_reingest_current_cursor_line() {
        let mut term = terminal(24, 3);
        write(&mut term, "INFO keep\r\nWARN current");
        let mut log = LogFollow::new();
        log.start();
        log.ingest_content(&renderable(&mut term), 0);
        assert_eq!(texts(&log), vec!["INFO keep", "WARN current"]);

        log.clear();
        assert_eq!(log.total_count(), 0);
        log.ingest_content(&renderable(&mut term), 10);
        assert_eq!(log.total_count(), 0);

        write(&mut term, "\r\nERROR next\r\n");
        log.ingest_content(&renderable(&mut term), 20);
        assert_eq!(texts(&log), vec!["ERROR next"]);
    }

    #[test]
    fn stream_line_mapping_tracks_scroll_for_jumping_back() {
        let mut term = terminal(20, 3);
        write(&mut term, "INFO a\r\nINFO b\r\nINFO c\r\nINFO d\r\n");
        let mut log = LogFollow::new();
        log.start();
        log.ingest_content(&renderable(&mut term), 0);
        let stream = log.visible_line(0).unwrap().stream_line.unwrap();
        let before = log.current_grid_line(stream);
        write(&mut term, "INFO e\r\nINFO f\r\n");
        log.ingest_content(&renderable(&mut term), 10);
        let after = log.current_grid_line(stream);
        assert!(after < before, "scroll should shift earlier lines up");
    }
}
