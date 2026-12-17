//! Opt-in asciicast v2 terminal session recording.
//!
//! The recorder stores raw PTY output events and resize events in the
//! [asciicast v2](https://docs.asciinema.org/manual/asciicast/v2/) JSON-lines
//! format. It never records keyboard input, never starts implicitly, and never
//! writes or uploads anything until the caller explicitly saves a finished
//! recording.
//!
//! Assumptions for the simplest predictable behaviour:
//! - Recording is output-only. Shell echo covers normal typing while avoiding
//!   passwords or other non-echoed input.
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
        for event in &self.events {
            let (code, data) = match &event.kind {
                RecordingEventKind::Output(text) => {
                    let text = if redaction.enabled {
                        redact_output(text, redaction)
                    } else {
                        text.clone()
                    };
                    ("o", text)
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
        let mut output = String::new();
        for event in &self.events {
            if let RecordingEventKind::Output(text) = &event.kind {
                let text = if redaction.enabled {
                    redact_output(text, redaction)
                } else {
                    text.clone()
                };
                output.push_str(&strip_terminal_sequences(&text));
            }
        }
        let normalized = output;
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
                r#"(?i)("(?:[^"\\\x1b\x07]|\\.)*(?:TOKEN|SECRET|PASSWORD|PASSWD|PASSPHRASE|API_?KEY|ACCESS_KEY|PRIVATE_KEY|KEY|AUTH|AUTHORIZATION|CREDENTIALS?|COOKIE|SESSION|PWD|PASS|DATABASE_URL|CONNECTION_STRING)(?:[^"\\\x1b\x07]|\\.)*"\s*:\s*)"(?:[^"\\\x1b\x07]|\\.)*""#,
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

/// Redacts common credential patterns and optional literal terms from one
/// output event. Escape sequences outside a matched value are preserved; the
/// pass is intentionally conservative and never sends data anywhere.
pub fn redact_output(text: &str, options: &RedactionOptions) -> String {
    if !options.enabled {
        return text.to_owned();
    }
    let mut output = text.to_owned();
    for term in &options.extra_terms {
        let term = term.trim();
        if term.is_empty() {
            continue;
        }
        output = output.replace(term, REDACTED);
    }
    for (regex, replacement) in REDACTION_RULES.iter() {
        output = regex.replace_all(&output, *replacement).into_owned();
    }
    output
}

/// Removes ANSI/VT escape sequences and non-printable control bytes for a
/// readable review preview. Malformed or unterminated sequences are consumed
/// safely instead of panicking or leaving raw escape bytes in the preview.
pub fn strip_terminal_sequences(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\x1b' {
            index += 1;
            match chars.get(index).copied() {
                Some('[') => {
                    // CSI: parameters/intermediates until a final byte.
                    index += 1;
                    while index < chars.len() {
                        let current = chars[index];
                        index += 1;
                        if ('@'..='~').contains(&current) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    // OSC: ends at BEL or ST (ESC \).
                    index += 1;
                    while index < chars.len() {
                        let current = chars[index];
                        index += 1;
                        if current == '\x07' {
                            break;
                        }
                        if current == '\x1b' && chars.get(index) == Some(&'\\') {
                            index += 1;
                            break;
                        }
                    }
                }
                Some('P' | '^' | '_' | 'X') => {
                    // DCS/SOS/PM/APC strings end at ST.
                    index += 1;
                    while index < chars.len() {
                        let current = chars[index];
                        index += 1;
                        if current == '\x1b' && chars.get(index) == Some(&'\\') {
                            index += 1;
                            break;
                        }
                    }
                }
                Some(_) => {
                    // Two-character escape sequences.
                    index += 1;
                }
                None => {}
            }
            continue;
        }
        if ch == '\n' || ch == '\t' {
            out.push(ch);
        } else if ch == '\r' {
            // Keep CRLF as one newline; a lone carriage return acts as a line
            // break in the preview instead of rendering as a raw control byte.
            if chars.get(index + 1).copied() != Some('\n') {
                out.push('\n');
            }
        } else if !ch.is_control() {
            out.push(ch);
        }
        index += 1;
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
        let cases = [
            "export API_KEY=super-secret-value",
            "password: hunter2",
            "{\"token\":\"abc123\",\"user\":\"me\"}",
            "Authorization: Bearer abc.def-123",
            "https://alice:s3cr3t@example.com/path",
            "ghp_abcdefghijklmnopqrstuvwxyz",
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
            assert!(!redacted.contains("ghp_abcdefghijklmnopqrstuvwxyz"));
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
