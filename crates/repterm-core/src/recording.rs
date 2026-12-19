//! Opt-in asciicast v2 terminal session recording.
//!
//! The recorder stores raw PTY output events and resize events in the
//! [asciicast v2](https://docs.asciinema.org/manual/asciicast/v2/) JSON-lines
//! format. It never records keyboard input, never starts implicitly, and never
//! writes or uploads anything until the caller explicitly saves a finished
//! recording.
//!
//! Assumptions for the simplest predictable behaviour:
//! - Recording is output-only: input events are not stored, but normal shell
//!   echo of typed commands appears as terminal output while un-echoed
//!   password input does not.
//! - Timestamps are monotonic microseconds from the start of the recording.
//! - Output bytes are decoded as a streaming UTF-8 sequence so a multibyte
//!   character split across PTY reads is preserved; malformed bytes become
//!   U+FFFD instead of failing the recording.
//! - Captured output is bounded by a byte limit. Once the limit is reached the
//!   recording stops accepting new output/resize events and reports truncation.

use regex::Regex;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

/// Maximum raw output bytes kept in memory for one recording.
pub const DEFAULT_MAX_RECORDING_BYTES: usize = 16 * 1024 * 1024;
/// Fallback terminal width when the pane has not reported a usable size.
pub const DEFAULT_COLS: u16 = 80;
/// Fallback terminal height when the pane has not reported a usable size.
pub const DEFAULT_ROWS: u16 = 24;
/// Marker used by the default redaction pass.
pub const REDACTED: &str = "<redacted>";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingMeta {
    pub width: u16,
    pub height: u16,
    pub timestamp: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordingEventKind {
    Output(String),
    Resize { cols: u16, rows: u16 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingEvent {
    pub time_us: u64,
    pub kind: RecordingEventKind,
}

/// A finished recording, ready for preview, redaction and export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recording {
    meta: RecordingMeta,
    events: Vec<RecordingEvent>,
    captured_bytes: usize,
    truncated: bool,
}

impl Recording {
    pub fn meta(&self) -> &RecordingMeta {
        &self.meta
    }

    pub fn events(&self) -> &[RecordingEvent] {
        &self.events
    }

    pub fn captured_bytes(&self) -> usize {
        self.captured_bytes
    }

    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    fn redacted_outputs(&self, redaction: &RedactionOptions) -> Vec<String> {
        let outputs: Vec<&str> = self
            .events
            .iter()
            .filter_map(|event| match &event.kind {
                RecordingEventKind::Output(text) => Some(text.as_str()),
                RecordingEventKind::Resize { .. } => None,
            })
            .collect();
        redact_recorded_outputs(&outputs, redaction)
    }

    /// Encodes the recording as a complete asciicast v2 file.
    pub fn to_asciicast(&self, redaction: &RedactionOptions) -> String {
        let mut out = String::new();
        let width = if self.meta.width == 0 {
            DEFAULT_COLS
        } else {
            self.meta.width
        };
        let height = if self.meta.height == 0 {
            DEFAULT_ROWS
        } else {
            self.meta.height
        };
        out.push_str(&format!(
            "{{\"version\":2,\"width\":{width},\"height\":{height}"
        ));
        if let Some(timestamp) = self.meta.timestamp {
            out.push_str(&format!(",\"timestamp\":{timestamp}"));
        }
        out.push_str("}\n");
        let redacted = redaction.enabled.then(|| self.redacted_outputs(redaction));
        let mut output_index = 0usize;
        for event in &self.events {
            let (code, data) = match &event.kind {
                RecordingEventKind::Output(text) => {
                    let data = if let Some(redacted) = &redacted {
                        let value = redacted.get(output_index).cloned().unwrap_or_default();
                        output_index += 1;
                        value
                    } else {
                        text.clone()
                    };
                    ("o", data)
                }
                RecordingEventKind::Resize { cols, rows } => ("r", format!("{cols}x{rows}")),
            };
            if data.is_empty() {
                continue;
            }
            let time = format_time_us(event.time_us);
            let code = serde_json::to_string(code).expect("static string is valid JSON");
            let data = serde_json::to_string(&data).expect("string is valid JSON");
            out.push_str(&format!("[{time},{code},{data}]\n"));
        }
        out
    }

    /// ANSI-stripped output preview, with the same optional redaction applied
    /// before export. `max_chars` bounds the returned text for the review UI.
    pub fn preview(&self, redaction: &RedactionOptions, max_chars: usize) -> String {
        let mut raw = String::new();
        if redaction.enabled {
            for text in self.redacted_outputs(redaction) {
                raw.push_str(&text);
            }
        } else {
            for event in &self.events {
                if let RecordingEventKind::Output(text) = &event.kind {
                    raw.push_str(text);
                }
            }
        }
        let normalized = strip_terminal_sequences(&raw);
        if max_chars == 0 {
            return String::new();
        }
        let count = normalized.chars().count();
        if count <= max_chars {
            normalized
        } else {
            let mut clipped: String = normalized.chars().take(max_chars).collect();
            clipped.push_str("\n… preview truncated");
            clipped
        }
    }
}

/// Streaming asciicast recorder fed by raw PTY output chunks.
pub struct AsciicastRecorder {
    meta: RecordingMeta,
    events: Vec<RecordingEvent>,
    decoder: Utf8Stream,
    last_time_us: u64,
    last_resize: (u16, u16),
    max_bytes: usize,
    captured_bytes: usize,
    truncated: bool,
}

impl AsciicastRecorder {
    pub fn new(width: u16, height: u16, timestamp: Option<u64>) -> Self {
        Self::with_limits(width, height, timestamp, DEFAULT_MAX_RECORDING_BYTES)
    }

    pub fn with_limits(width: u16, height: u16, timestamp: Option<u64>, max_bytes: usize) -> Self {
        let width = if width == 0 { DEFAULT_COLS } else { width };
        let height = if height == 0 { DEFAULT_ROWS } else { height };
        Self {
            meta: RecordingMeta {
                width,
                height,
                timestamp,
            },
            events: Vec::new(),
            decoder: Utf8Stream::default(),
            last_time_us: 0,
            last_resize: (width, height),
            max_bytes,
            captured_bytes: 0,
            truncated: false,
        }
    }

    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    /// Marks the recording as truncated after a bounded output queue rejects a
    /// chunk before it reaches the recorder.
    pub fn mark_truncated(&mut self) {
        self.truncated = true;
    }

    fn next_time(&mut self, elapsed: Duration) -> u64 {
        let micros = elapsed.as_micros();
        let requested = u64::try_from(micros).unwrap_or(u64::MAX);
        let time = self.last_time_us.max(requested);
        self.last_time_us = time;
        time
    }

    /// Records one raw PTY output chunk. Once the byte limit is hit, further
    /// bytes are dropped and the recording is marked truncated.
    pub fn record_output(&mut self, elapsed: Duration, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if self.truncated || self.captured_bytes >= self.max_bytes {
            self.truncated = true;
            return;
        }
        let available = self.max_bytes - self.captured_bytes;
        let accepted = if bytes.len() > available {
            self.truncated = true;
            &bytes[..available]
        } else {
            bytes
        };
        self.captured_bytes += accepted.len();
        let text = self.decoder.push(accepted);
        if text.is_empty() && !self.truncated {
            return;
        }
        let time = self.next_time(elapsed);
        if !text.is_empty() {
            self.events.push(RecordingEvent {
                time_us: time,
                kind: RecordingEventKind::Output(text),
            });
        }
    }

    /// Records a terminal grid resize. Duplicate or invalid sizes are ignored.
    pub fn record_resize(&mut self, elapsed: Duration, cols: u16, rows: u16) {
        if cols == 0 || rows == 0 || self.truncated {
            return;
        }
        if self.last_resize == (cols, rows) {
            return;
        }
        self.last_resize = (cols, rows);
        let time = self.next_time(elapsed);
        self.events.push(RecordingEvent {
            time_us: time,
            kind: RecordingEventKind::Resize { cols, rows },
        });
    }

    /// Flushes any pending UTF-8 state and returns the finished recording.
    pub fn finish(mut self) -> Recording {
        let tail = self.decoder.finish();
        if !tail.is_empty() {
            let time = self.last_time_us;
            self.events.push(RecordingEvent {
                time_us: time,
                kind: RecordingEventKind::Output(tail),
            });
        }
        Recording {
            meta: self.meta,
            events: self.events,
            captured_bytes: self.captured_bytes,
            truncated: self.truncated,
        }
    }
}

fn format_time_us(time_us: u64) -> String {
    format!("{}.{:06}", time_us / 1_000_000, time_us % 1_000_000)
}

/// Streaming UTF-8 decoder that keeps an incomplete trailing sequence between
/// PTY reads. Invalid bytes are replaced with U+FFFD.
#[derive(Default)]
struct Utf8Stream {
    pending: Vec<u8>,
}

impl Utf8Stream {
    fn push(&mut self, bytes: &[u8]) -> String {
        let mut data = Vec::with_capacity(self.pending.len() + bytes.len());
        data.append(&mut self.pending);
        data.extend_from_slice(bytes);

        let mut out = String::new();
        let mut index = 0;
        while index < data.len() {
            match std::str::from_utf8(&data[index..]) {
                Ok(valid) => {
                    out.push_str(valid);
                    index = data.len();
                }
                Err(error) => {
                    let valid_up_to = error.valid_up_to();
                    if valid_up_to > 0 {
                        // `valid_up_to` guarantees this prefix is valid UTF-8.
                        let valid = std::str::from_utf8(&data[index..index + valid_up_to])
                            .expect("valid_up_to describes valid UTF-8");
                        out.push_str(valid);
                    }
                    index += valid_up_to;
                    if let Some(error_len) = error.error_len() {
                        out.push('\u{FFFD}');
                        index += error_len;
                    } else {
                        break;
                    }
                }
            }
        }
        self.pending = data[index..].to_vec();
        out
    }

    fn finish(&mut self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        // Incomplete trailing bytes cannot become valid text on their own.
        let out = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        out
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RedactionOptions {
    pub enabled: bool,
    pub extra_terms: Vec<String>,
}

impl RedactionOptions {
    /// Built-in secret redaction with no custom terms.
    pub fn secrets() -> Self {
        Self {
            enabled: true,
            extra_terms: Vec::new(),
        }
    }
}

/// Splits the review dialog's comma/newline-separated custom terms.
pub fn parse_extra_terms(raw: &str) -> Vec<String> {
    raw.split([',', '\n'])
        .map(str::trim)
        .filter(|term| !term.is_empty())
        .map(str::to_owned)
        .collect()
}

static REDACTION_RULES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    vec![
        (
            Regex::new(r"(?i)\b(bearer)\s+[A-Za-z0-9._~+/=-]+").unwrap(),
            "$1 <redacted>",
        ),
        (
            Regex::new(
                r"(?i)([a-z][a-z0-9+.-]*://)([^/\s:@\x1b\x07]+):([^/\s@\x1b\x07]+)@",
            )
            .unwrap(),
            "$1$2:<redacted>@",
        ),
        (
            Regex::new(
                r"\b(?:gh[pousr]_[A-Za-z0-9_]+|github_pat_[A-Za-z0-9_]+|sk-[A-Za-z0-9_-]+|AKIA[0-9A-Z]+|xox[a-z]-[A-Za-z0-9-]+|glpat-[A-Za-z0-9_-]+|npm_[A-Za-z0-9]+)",
            )
            .unwrap(),
            "<redacted>",
        ),
        (
            Regex::new(
                r#"(?i)("(?:(?:[^"\\\x1b\x07]|\\.)*[_-])?(?:TOKEN|SECRET|PASSWORD|PASSWD|PASSPHRASE|API_?KEY|ACCESS_KEY|PRIVATE_KEY|KEY|AUTH|AUTHORIZATION|CREDENTIALS?|COOKIE|SESSION|PWD|PASS|DATABASE_URL|CONNECTION_STRING)(?:[_-](?:[^"\\\x1b\x07]|\\.)*)?"\s*:\s*)"(?:[^"\\\x1b\x07]|\\.)*""#,
            )
            .unwrap(),
            "$1\"<redacted>\"",
        ),
        (
            Regex::new(
                r#"(?i)\b((?:[A-Za-z0-9]+[_-])*(?:TOKEN|SECRET|PASSWORD|PASSWD|PASSPHRASE|API_?KEY|ACCESS_KEY|PRIVATE_KEY|KEY|AUTH|AUTHORIZATION|CREDENTIALS?|COOKIE|SESSION|PWD|PASS|DATABASE_URL|CONNECTION_STRING)(?:[_-][A-Za-z0-9]+)*)(\s*[:=]\s*)("[^"\x1b\x07\r\n]*"|'[^'\x1b\x07\r\n]*'|[^\s,;{}\[\]"'\x1b\x07]+)"#,
            )
            .unwrap(),
            "$1$2<redacted>",
        ),
        (
            Regex::new(
                r#"(?i)(--pass(?:word|wd)?(?:=|\s+))("[^"\x1b\x07]*"|'[^'\x1b\x07]*'|[^\s\x1b\x07]+)"#,
            )
            .unwrap(),
            "$1<redacted>",
        ),
        (
            Regex::new(
                r"(?i)(^|[\s])(--user(?:=|\s+)|-u\s+)([^\s:\x1b\x07]+):([^\s\x1b\x07]+)",
            )
            .unwrap(),
            "$1$2$3:<redacted>",
        ),
        (
            Regex::new(
                r#"(?i)\b(sshpass|mysql|mysqldump|psql)\b([^\r\n\x1b]*?\s)-p("[^"\x1b]*"|'[^'\x1b]*'|[^\s\x1b\x07]+)"#,
            )
            .unwrap(),
            "$1$2-p<redacted>",
        ),
    ]
});

#[derive(Clone)]
struct RedactionPiece {
    text: String,
    event: usize,
    escape: bool,
}

struct RedactionEdit {
    start: usize,
    end: usize,
    replacement: String,
}

fn push_redaction_piece(pieces: &mut Vec<RedactionPiece>, piece: RedactionPiece) {
    if !piece.escape {
        if let Some(last) = pieces.last_mut() {
            if !last.escape && last.event == piece.event {
                last.text.push_str(&piece.text);
                return;
            }
        }
    }
    pieces.push(piece);
}

#[derive(Clone, Copy, Debug)]
struct EscapeSequence {
    prefix_end: usize,
    payload_end: usize,
    end: usize,
}

impl EscapeSequence {
    fn protected(end: usize) -> Self {
        Self {
            prefix_end: end,
            payload_end: end,
            end,
        }
    }
}

/// Upper bound for a single escape sequence, so a malformed or truncated
/// introducer cannot swallow the rest of the recording.
const MAX_ESCAPE_SEQUENCE_BYTES: usize = 4096;

/// Protects an OSC command identifier (`Ps;`) while leaving the following
/// payload text visible to redaction.
fn osc_command_prefix_end(text: &str, start: usize, body_end: usize) -> usize {
    let body = &text[start..body_end];
    let mut prefix_end = start;
    let mut saw_command = false;
    for (offset, ch) in body.char_indices() {
        let abs = start + offset;
        if ch.is_ascii_digit() || ch == '?' {
            saw_command = true;
            prefix_end = abs + ch.len_utf8();
        } else if ch == ';' && saw_command {
            return abs + ch.len_utf8();
        } else {
            break;
        }
    }
    if saw_command {
        prefix_end
    } else {
        start
    }
}

/// Scans one escape sequence at the start of `text`. Terminal string payloads
/// (OSC/DCS/SOS/PM/APC) are split into protected framing and a redactable
/// payload span. Malformed or overlong sequences keep only their introducer
/// protected so later bytes stay visible to redaction and preview.
fn scan_escape_sequence(text: &str) -> EscapeSequence {
    let mut chars = text.char_indices();
    let Some((_, first)) = chars.next() else {
        return EscapeSequence::protected(0);
    };
    if first != '\x1b' {
        return EscapeSequence::protected(first.len_utf8());
    }
    let Some((kind_index, kind)) = chars.next() else {
        return EscapeSequence::protected(1);
    };
    let introducer_end = kind_index + kind.len_utf8();
    match kind {
        '[' => {
            for (offset, ch) in text[introducer_end..].char_indices() {
                let abs = introducer_end + offset;
                if abs >= MAX_ESCAPE_SEQUENCE_BYTES || ch == '\n' || ch == '\r' {
                    return EscapeSequence::protected(introducer_end);
                }
                if ('@'..='~').contains(&ch) {
                    return EscapeSequence::protected(abs + ch.len_utf8());
                }
            }
            EscapeSequence::protected(introducer_end)
        }
        ']' | 'P' | '^' | '_' | 'X' => {
            let is_osc = kind == ']';
            let start = introducer_end;
            let mut body_end = start;
            let mut after_esc = false;
            let mut termination = None;
            for (offset, ch) in text[start..].char_indices() {
                let abs = start + offset;
                if abs >= MAX_ESCAPE_SEQUENCE_BYTES || ch == '\n' || ch == '\r' {
                    break;
                }
                if is_osc && ch == '\x07' {
                    termination = Some((abs, abs + ch.len_utf8()));
                    body_end = abs;
                    break;
                }
                if after_esc && ch == '\\' {
                    termination = Some((abs - 1, abs + ch.len_utf8()));
                    body_end = abs - 1;
                    break;
                }
                body_end = abs + ch.len_utf8();
                after_esc = ch == '\x1b';
            }
            let (payload_end, end) = match termination {
                Some((payload_end, end)) => (payload_end, end),
                None => (body_end, body_end),
            };
            let prefix_end = if is_osc {
                osc_command_prefix_end(text, start, payload_end)
            } else {
                start
            };
            EscapeSequence {
                prefix_end: prefix_end.min(payload_end),
                payload_end,
                end,
            }
        }
        _ => EscapeSequence::protected(introducer_end),
    }
}

fn push_piece_range(
    pieces: &mut Vec<RedactionPiece>,
    raw: &str,
    ranges: &[(usize, usize)],
    start: usize,
    end: usize,
    escape: bool,
) {
    if start >= end || ranges.is_empty() {
        return;
    }
    let mut event = ranges.partition_point(|&(_, range_end)| range_end <= start);
    let mut cursor = start;
    while cursor < end && event < ranges.len() {
        let range_end = ranges[event].1;
        if cursor >= range_end {
            event += 1;
            continue;
        }
        let piece_end = end.min(range_end);
        if piece_end > cursor {
            push_redaction_piece(
                pieces,
                RedactionPiece {
                    text: raw[cursor..piece_end].to_owned(),
                    event,
                    escape,
                },
            );
            cursor = piece_end;
        }
        if cursor >= range_end {
            event += 1;
        }
    }
}

fn tokenize_redaction_stream(outputs: &[&str]) -> Vec<RedactionPiece> {
    let mut raw = String::new();
    let mut ranges = Vec::with_capacity(outputs.len());
    for output in outputs {
        let start = raw.len();
        raw.push_str(output);
        ranges.push((start, raw.len()));
    }
    let mut pieces = Vec::new();
    let mut byte = 0usize;
    while byte < raw.len() {
        if raw[byte..].starts_with('\x1b') {
            let scan = scan_escape_sequence(&raw[byte..]);
            let sequence_start = byte;
            let prefix_end = sequence_start + scan.prefix_end;
            let payload_end = sequence_start + scan.payload_end;
            let sequence_end = (sequence_start + scan.end).max(sequence_start + 1);
            push_piece_range(&mut pieces, &raw, &ranges, sequence_start, prefix_end, true);
            push_piece_range(&mut pieces, &raw, &ranges, prefix_end, payload_end, false);
            push_piece_range(&mut pieces, &raw, &ranges, payload_end, sequence_end, true);
            byte = sequence_end;
        } else {
            let mut end = byte;
            while end < raw.len() {
                let ch = raw[end..]
                    .chars()
                    .next()
                    .expect("byte index is on a char boundary");
                if ch == '\x1b' {
                    break;
                }
                end += ch.len_utf8();
            }
            push_piece_range(&mut pieces, &raw, &ranges, byte, end, false);
            byte = end;
        }
    }
    pieces
}

fn visible_redaction_text(pieces: &[RedactionPiece]) -> String {
    let mut visible = String::new();
    for piece in pieces {
        if !piece.escape {
            visible.push_str(&piece.text);
        }
    }
    visible
}

fn literal_edits(visible: &str, term: &str, replacement: &str) -> Vec<RedactionEdit> {
    let mut edits = Vec::new();
    let mut char_cursor = 0usize;
    let mut byte_cursor = 0usize;
    let term_chars = term.chars().count();
    for (byte_start, _) in visible.match_indices(term) {
        let start = char_cursor + visible[byte_cursor..byte_start].chars().count();
        let end = start + term_chars;
        edits.push(RedactionEdit {
            start,
            end,
            replacement: replacement.to_owned(),
        });
        char_cursor = end;
        byte_cursor = byte_start + term.len();
    }
    edits
}

fn regex_edits(visible: &str, regex: &Regex, replacement: &str) -> Vec<RedactionEdit> {
    let mut edits = Vec::new();
    let mut char_cursor = 0usize;
    let mut byte_cursor = 0usize;
    for captures in regex.captures_iter(visible) {
        let Some(matched) = captures.get(0) else {
            continue;
        };
        if matched.start() == matched.end() {
            continue;
        }
        let start = char_cursor + visible[byte_cursor..matched.start()].chars().count();
        let end = start + visible[matched.start()..matched.end()].chars().count();
        let mut replacement_text = String::new();
        captures.expand(replacement, &mut replacement_text);
        edits.push(RedactionEdit {
            start,
            end,
            replacement: replacement_text,
        });
        char_cursor = end;
        byte_cursor = matched.end();
    }
    edits
}

fn apply_redaction_edits(pieces: &mut Vec<RedactionPiece>, edits: &[RedactionEdit]) {
    if edits.is_empty() {
        return;
    }
    let mut out = Vec::with_capacity(pieces.len());
    let mut pos = 0usize;
    let mut edit_idx = 0usize;
    let mut replacement_emitted = false;
    for piece in pieces.drain(..) {
        if piece.escape {
            push_redaction_piece(&mut out, piece);
            continue;
        }
        let char_len = piece.text.chars().count();
        if char_len == 0 {
            continue;
        }
        let piece_start = pos;
        let piece_end = pos + char_len;
        pos = piece_end;
        let event = piece.event;
        let mut chars = piece.text.chars();
        let mut local = 0usize;
        let mut new_text = String::with_capacity(piece.text.len());
        while local < char_len {
            if edit_idx >= edits.len() {
                for ch in chars.by_ref() {
                    new_text.push(ch);
                }
                break;
            }
            let edit = &edits[edit_idx];
            let global = piece_start + local;
            if edit.end <= global {
                edit_idx += 1;
                replacement_emitted = false;
                continue;
            }
            if edit.start >= piece_end {
                for ch in chars.by_ref() {
                    new_text.push(ch);
                }
                break;
            }
            if edit.start > global {
                let until = edit.start.saturating_sub(piece_start).min(char_len);
                while local < until {
                    let Some(ch) = chars.next() else {
                        break;
                    };
                    new_text.push(ch);
                    local += 1;
                }
                continue;
            }
            if !replacement_emitted {
                new_text.push_str(&edit.replacement);
                replacement_emitted = true;
            }
            let skip_until = (edit.end.min(piece_end) - piece_start).max(local);
            while local < skip_until {
                if chars.next().is_none() {
                    break;
                }
                local += 1;
            }
            if edit.end <= piece_end {
                edit_idx += 1;
                replacement_emitted = false;
            }
        }
        if !new_text.is_empty() {
            push_redaction_piece(
                &mut out,
                RedactionPiece {
                    text: new_text,
                    event,
                    escape: false,
                },
            );
        }
    }
    *pieces = out;
}

fn redact_recorded_outputs(outputs: &[&str], options: &RedactionOptions) -> Vec<String> {
    if !options.enabled {
        return outputs.iter().map(|output| (*output).to_owned()).collect();
    }
    let mut pieces = tokenize_redaction_stream(outputs);
    for term in &options.extra_terms {
        let term = term.trim();
        if term.is_empty() {
            continue;
        }
        let visible = visible_redaction_text(&pieces);
        if visible.is_empty() {
            continue;
        }
        let edits = literal_edits(&visible, term, REDACTED);
        apply_redaction_edits(&mut pieces, &edits);
    }
    for (regex, replacement) in REDACTION_RULES.iter() {
        let visible = visible_redaction_text(&pieces);
        if visible.is_empty() {
            continue;
        }
        let edits = regex_edits(&visible, regex, replacement);
        apply_redaction_edits(&mut pieces, &edits);
    }
    let mut result = vec![String::new(); outputs.len()];
    for piece in pieces {
        if let Some(slot) = result.get_mut(piece.event) {
            slot.push_str(&piece.text);
        }
    }
    result
}

/// Redacts common credential patterns and optional literal terms from an
/// output stream. Escape framing is preserved and never rewritten, while
/// OSC/DCS string payloads are redacted; patterns can span output events
/// because matching uses the concatenated visible text.
pub fn redact_output(text: &str, options: &RedactionOptions) -> String {
    if !options.enabled {
        return text.to_owned();
    }
    redact_recorded_outputs(&[text], options)
        .into_iter()
        .next()
        .unwrap_or_default()
}

/// Removes ANSI/VT escape sequences and non-printable control bytes for a
/// readable review preview. Malformed or unterminated sequences are consumed
/// safely instead of panicking or leaving raw escape bytes in the preview.
pub fn strip_terminal_sequences(text: &str) -> String {
    let mut out = String::new();
    let mut index = 0;
    while index < text.len() {
        let ch = text[index..]
            .chars()
            .next()
            .expect("index is on a char boundary");
        if ch == '\x1b' {
            let scan = scan_escape_sequence(&text[index..]);
            index += scan.end.max(1);
            continue;
        }
        if ch == '\n' || ch == '\t' {
            out.push(ch);
        } else if ch == '\r' {
            // Keep CRLF as one newline; a lone carriage return acts as a line
            // break in the preview instead of rendering as a raw control byte.
            if !text[index + 1..].starts_with('\n') {
                out.push('\n');
            }
        } else if !ch.is_control() {
            out.push(ch);
        }
        index += ch.len_utf8();
    }
    out
}

/// Writes an asciicast file at the user-selected path. On Unix the file is
/// created and repaired to mode 0600 because recordings can contain sensitive
/// terminal output.
pub fn write_asciicast_file(path: &Path, content: &str) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(content.as_bytes())?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn parse_lines(cast: &str) -> Vec<serde_json::Value> {
        cast.lines()
            .map(|line| serde_json::from_str(line).expect("valid JSON line"))
            .collect()
    }

    #[test]
    fn encodes_asciicast_v2_header_events_and_unicode() {
        let mut recorder = AsciicastRecorder::new(100, 30, Some(1_700_000_000));
        let start = Instant::now();
        recorder.record_output(ms(250), b"hello \xf0\x9f");
        recorder.record_output(ms(500), b"\x98\x80\r\n");
        recorder.record_output(Duration::from_micros(750_500), b"\x1b[2J\x1b[H");
        recorder.record_resize(ms(1000), 120, 40);
        let recording = recorder.finish();
        let cast = recording.to_asciicast(&RedactionOptions::default());
        let lines = parse_lines(&cast);

        assert_eq!(lines[0]["version"], 2);
        assert_eq!(lines[0]["width"], 100);
        assert_eq!(lines[0]["height"], 30);
        assert_eq!(lines[0]["timestamp"], 1_700_000_000u64);
        assert_eq!(lines[1][0], 0.25);
        assert_eq!(lines[1][1], "o");
        assert_eq!(lines[1][2], "hello ");
        assert_eq!(lines[2][0], 0.5);
        assert_eq!(lines[2][1], "o");
        assert_eq!(lines[2][2], "😀\r\n");
        assert_eq!(lines[3][0], 0.7505);
        assert_eq!(lines[3][1], "o");
        assert_eq!(lines[3][2], "\x1b[2J\x1b[H");
        assert_eq!(lines[4][0], 1.0);
        assert_eq!(lines[4][1], "r");
        assert_eq!(lines[4][2], "120x40");
        let _ = start;
    }

    #[test]
    fn ignores_empty_chunks_duplicate_resizes_and_negative_order() {
        let mut recorder = AsciicastRecorder::new(80, 24, None);
        recorder.record_output(ms(50), b"");
        recorder.record_resize(ms(10), 80, 24);
        recorder.record_resize(ms(20), 0, 24);
        recorder.record_output(ms(100), b"a");
        // Out-of-order timestamps are clamped to stay monotonic.
        recorder.record_output(ms(20), b"b");
        recorder.record_resize(ms(10), 90, 30);
        let recording = recorder.finish();
        let lines = parse_lines(&recording.to_asciicast(&RedactionOptions::default()));
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[1][0], 0.1);
        assert_eq!(lines[2][0], 0.1);
        assert_eq!(lines[3][1], "r");
        assert_eq!(lines[3][0], 0.1);
    }

    #[test]
    fn malformed_utf8_and_split_sequences_are_replaced_safely() {
        let mut recorder = AsciicastRecorder::new(80, 24, None);
        // Split a valid 4-byte emoji across three reads.
        recorder.record_output(ms(1), &[0xf0]);
        recorder.record_output(ms(2), &[0x9f, 0x98]);
        recorder.record_output(ms(3), &[0x80]);
        // Invalid bytes produce replacement characters.
        recorder.record_output(ms(4), b"\xffok\xc3");
        let recording = recorder.finish();
        let cast = recording.to_asciicast(&RedactionOptions::default());
        let lines = parse_lines(&cast);
        let output: String = lines[1..]
            .iter()
            .filter(|line| line[1] == "o")
            .map(|line| line[2].as_str().unwrap().to_owned())
            .collect();
        assert!(output.contains('😀'));
        assert!(output.contains('\u{FFFD}'));
        assert!(output.contains("ok\u{FFFD}"));
    }

    #[test]
    fn byte_limit_boundaries_truncate_and_keep_valid_output() {
        let mut recorder = AsciicastRecorder::with_limits(80, 24, None, 5);
        recorder.record_output(ms(1), b"12345");
        assert!(!recorder.is_truncated());
        recorder.record_output(ms(2), b"6");
        assert!(recorder.is_truncated());
        recorder.record_resize(ms(3), 90, 30);
        let recording = recorder.finish();
        assert!(recording.is_truncated());
        assert_eq!(recording.captured_bytes(), 5);
        let cast = recording.to_asciicast(&RedactionOptions::default());
        let lines = parse_lines(&cast);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1][2], "12345");

        let mut zero = AsciicastRecorder::with_limits(80, 24, None, 0);
        zero.record_output(ms(1), b"x");
        let finished = zero.finish();
        assert!(finished.is_truncated());
        assert_eq!(finished.events().len(), 0);
    }

    #[test]
    fn mark_truncated_drops_later_output_for_rejected_queue_chunks() {
        let mut recorder = AsciicastRecorder::new(80, 24, None);
        recorder.record_output(ms(1), b"kept");
        recorder.mark_truncated();
        recorder.record_output(ms(2), b"dropped");
        let recording = recorder.finish();
        assert!(recording.is_truncated());
        assert_eq!(recording.captured_bytes(), 4);
        let cast = recording.to_asciicast(&RedactionOptions::default());
        let lines = parse_lines(&cast);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1][2], "kept");
    }

    #[test]
    fn invalid_or_empty_dimensions_fall_back_to_defaults() {
        let recorder = AsciicastRecorder::new(0, 0, None);
        let recording = recorder.finish();
        assert_eq!(recording.meta().width, DEFAULT_COLS);
        assert_eq!(recording.meta().height, DEFAULT_ROWS);
        let cast = recording.to_asciicast(&RedactionOptions::default());
        let lines = parse_lines(&cast);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["width"], DEFAULT_COLS);
        assert_eq!(lines[0]["height"], DEFAULT_ROWS);
    }

    #[test]
    fn redaction_covers_common_secret_shapes_without_breaking_escapes() {
        let options = RedactionOptions::secrets();
        let github_token = concat!("ghp_", "abcdefghijklmnopqrstuvwxyz");
        let cases = [
            "export API_KEY=super-secret-value",
            "password: hunter2",
            "{\"token\":\"abc123\",\"user\":\"me\"}",
            "Authorization: Bearer abc.def-123",
            "https://alice:s3cr3t@example.com/path",
            github_token,
            "sk-live-1234567890",
            "mysql -u root -psecretpass",
            "mysql --password hunter2",
            "psql --user=alice:secretpw",
        ];
        for case in cases {
            let redacted = redact_output(case, &options);
            assert!(
                redacted.contains(REDACTED),
                "{case:?} was not redacted: {redacted:?}"
            );
            assert!(!redacted.contains("super-secret-value"));
            assert!(!redacted.contains("hunter2"));
            assert!(!redacted.contains("abc123"));
            assert!(!redacted.contains("abc.def-123"));
            assert!(!redacted.contains("s3cr3t"));
            assert!(!redacted.contains(github_token));
            assert!(!redacted.contains("sk-live-1234567890"));
            assert!(!redacted.contains("secretpass"));
            assert!(!redacted.contains("secretpw"));
        }

        let styled = "\x1b[31mAPI_KEY=secret\x1b[0m ok";
        let redacted = redact_output(styled, &options);
        assert_eq!(redacted, "\x1b[31mAPI_KEY=<redacted>\x1b[0m ok");
        // Ordinary words that merely contain a key-like substring are kept.
        assert_eq!(
            redact_output("monkey=banana keyboard", &options),
            "monkey=banana keyboard"
        );
    }

    #[test]
    fn redaction_spans_events_and_preserves_escape_sequences() {
        let mut recorder = AsciicastRecorder::new(80, 24, None);
        recorder.record_output(ms(1), b"export API_");
        recorder.record_output(ms(2), b"KEY=split-secret\r\n");
        recorder.record_output(ms(3), b"API_KEY=\x1b[31mhidden\x1b[0m ok");
        let recording = recorder.finish();
        let cast = recording.to_asciicast(&RedactionOptions::secrets());
        let lines = parse_lines(&cast);
        let output: String = lines[1..]
            .iter()
            .filter(|line| line[1] == "o")
            .map(|line| line[2].as_str().unwrap().to_owned())
            .collect();
        assert!(!output.contains("split-secret"), "{output:?}");
        assert!(!output.contains("hidden"), "{output:?}");
        assert!(output.contains("API_KEY=<redacted>"), "{output:?}");
        assert!(output.contains("\x1b[31m"), "{output:?}");
        assert!(output.contains("\x1b[0m"), "{output:?}");
    }

    #[test]
    fn redaction_covers_osc_hyperlink_titles_and_dcs_payloads() {
        let options = RedactionOptions::secrets();
        let link = "\x1b]8;;https://alice:s3cr3t@example.com/path\x07click\x1b]8;;\x07";
        let redacted = redact_output(link, &options);
        assert!(!redacted.contains("s3cr3t"), "{redacted:?}");
        assert!(
            redacted.contains("\x1b]8;;https://alice:<redacted>@example.com/path\x07"),
            "{redacted:?}"
        );
        assert!(redacted.contains("click"), "{redacted:?}");

        let title = "\x1b]0;password: hunter2\x07";
        assert_eq!(
            redact_output(title, &options),
            "\x1b]0;password: <redacted>\x07"
        );

        let dcs = "\x1bPAPI_KEY=secret\x1b\\";
        assert_eq!(
            redact_output(dcs, &options),
            "\x1bPAPI_KEY=<redacted>\x1b\\"
        );
    }

    #[test]
    fn malformed_escape_sequences_do_not_hide_later_output() {
        let options = RedactionOptions::secrets();
        let malformed_osc = "before\x1b]0;unterminated\nAPI_KEY=secret\nafter";
        let redacted = redact_output(malformed_osc, &options);
        assert!(!redacted.contains("secret"), "{redacted:?}");
        assert!(redacted.contains("API_KEY=<redacted>"), "{redacted:?}");
        assert!(redacted.contains("after"), "{redacted:?}");

        let malformed_csi = "before\x1b[31;\nAPI_KEY=secret";
        let redacted = redact_output(malformed_csi, &options);
        assert!(!redacted.contains("secret"), "{redacted:?}");
        assert!(redacted.contains("API_KEY=<redacted>"), "{redacted:?}");

        let long = format!(
            "\x1b]0;{}\nAPI_KEY=secret",
            "x".repeat(MAX_ESCAPE_SEQUENCE_BYTES + 16)
        );
        let redacted = redact_output(&long, &options);
        assert!(!redacted.contains("secret"), "{redacted:?}");
        assert!(redacted.contains("API_KEY=<redacted>"), "{redacted:?}");

        let mut recorder = AsciicastRecorder::new(80, 24, None);
        recorder.record_output(ms(1), b"\x1b]0;title\n");
        recorder.record_output(ms(2), b"API_KEY=secret\r\n");
        let recording = recorder.finish();
        let cast = recording.to_asciicast(&options);
        assert!(!cast.contains("secret"), "{cast:?}");
        assert!(cast.contains("API_KEY=<redacted>"), "{cast:?}");
        let preview = recording.preview(&options, 200);
        assert!(preview.contains("API_KEY=<redacted>"), "{preview:?}");
        assert!(!preview.contains("secret"), "{preview:?}");
    }

    #[test]
    fn json_redaction_requires_whole_key_or_delimited_keywords() {
        let options = RedactionOptions::secrets();
        assert_eq!(
            redact_output(r#"{"monkey":"banana","keyboard":"us"}"#, &options),
            r#"{"monkey":"banana","keyboard":"us"}"#
        );
        assert_eq!(
            redact_output(r#"{"access_token":"abc123"}"#, &options),
            r#"{"access_token":"<redacted>"}"#
        );
    }

    #[test]
    fn custom_redaction_terms_do_not_rewrite_escape_sequences() {
        let mut options = RedactionOptions::secrets();
        options.extra_terms = parse_extra_terms("31, red");
        let redacted = redact_output("a \x1b[31mred\x1b[0m b", &options);
        assert_eq!(redacted, "a \x1b[31m<redacted>\x1b[0m b");
    }

    #[test]
    fn custom_redaction_terms_and_disabled_mode_work() {
        let mut options = RedactionOptions::secrets();
        options.extra_terms = parse_extra_terms("project-name, my token,, ");
        let redacted = redact_output("building project-name with my token", &options);
        assert_eq!(redacted, "building <redacted> with <redacted>");

        let disabled = RedactionOptions::default();
        assert_eq!(redact_output("API_KEY=secret", &disabled), "API_KEY=secret");
    }

    #[test]
    fn preview_strips_escape_sequences_including_malformed_ones() {
        assert_eq!(
            strip_terminal_sequences("a \x1b[31mred\x1b[0m\r\nb"),
            "a red\nb"
        );
        // Unterminated CSI and OSC sequences must not panic or leak escapes.
        assert_eq!(strip_terminal_sequences("x\x1b["), "x");
        assert_eq!(strip_terminal_sequences("x\x1b]0;title\x07y"), "xy");
        assert_eq!(strip_terminal_sequences("x\x1b]0;unterminated"), "x");
        assert_eq!(strip_terminal_sequences("x\x1bPpayload\x1b\\y"), "xy");

        let mut recorder = AsciicastRecorder::new(80, 24, None);
        recorder.record_output(ms(1), b"\x1b[31mAPI_KEY=secret\x1b[0m hello\r\n");
        let recording = recorder.finish();
        let preview = recording.preview(&RedactionOptions::secrets(), 100);
        assert_eq!(preview, "API_KEY=<redacted> hello\n");
        assert!(!preview.contains('\x1b'));
    }

    #[test]
    fn preview_truncates_by_characters() {
        let mut recorder = AsciicastRecorder::new(80, 24, None);
        recorder.record_output(ms(1), "ééééé".as_bytes());
        let recording = recorder.finish();
        let preview = recording.preview(&RedactionOptions::default(), 3);
        assert!(preview.starts_with("ééé"));
        assert!(preview.contains("truncated"));
    }

    #[cfg(unix)]
    #[test]
    fn saved_file_is_private_and_overwrites_an_existing_broad_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "repterm-recording-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.cast");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        write_asciicast_file(&path, "{\"version\":2}\n").unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"version\":2}\n");
        std::fs::remove_dir_all(&dir).ok();
    }
}
