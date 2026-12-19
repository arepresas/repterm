//! Local parsing of compiler, test-runner and linter output.
//!
//! Parsing is best-effort and deliberately conservative: only well-known
//! formats from cargo/rustc, gcc/clang, tsc, pytest and eslint are recognized.
//! Anything else is ignored, so malformed or unrelated terminal output never
//! disturbs the terminal or produces a problem list. Parsing is local and never
//! executes a fix or sends output anywhere.

use regex::Regex;
use std::sync::OnceLock;

/// Maximum number of diagnostics kept for one command block.
pub const MAX_DIAGNOSTICS: usize = 100;
/// Maximum characters kept from a diagnostic message.
pub const MAX_MESSAGE_CHARS: usize = 500;
/// Output excerpt budget when a diagnostic is sent to the AI chat.
pub const MAX_CONTEXT_CHARS: usize = 8_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub message: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

impl Diagnostic {
    /// `path:line[:column]` for display and the editor link.
    pub fn location(&self) -> Option<String> {
        let file = self.file.as_deref()?.trim();
        if file.is_empty() {
            return None;
        }
        let mut location = file.to_owned();
        if let Some(line) = self.line {
            location.push_str(&format!(":{line}"));
            if let Some(column) = self.column {
                location.push_str(&format!(":{column}"));
            }
        }
        Some(location)
    }
}

/// Parses all recognized diagnostics from a command block's captured output.
pub fn parse(output: &str) -> Vec<Diagnostic> {
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let mut pending_rust = None;
    let mut eslint_file: Option<String> = None;
    let mut pending_panic: Option<usize> = None;

    for raw in output.lines() {
        let line = raw.trim_end_matches('\r');
        if line.trim().is_empty() {
            // A rust location is always adjacent to its message; do not attach
            // an unrelated later `-->` line to an earlier message.
            pending_rust = None;
            continue;
        }

        // A Rust panic normally puts its message on the next non-empty line.
        if let Some(index) = pending_panic.take() {
            if let Some(diagnostic) = diagnostics.get_mut(index) {
                diagnostic.message = clip(format!("{}: {}", diagnostic.message, line.trim()));
            }
            continue;
        }

        // Rust/cargo put the location on the line after `error:`/`warning:`.
        if let Some(captures) = rust_location_regex().captures(line) {
            if let Some((severity, message)) = pending_rust.take() {
                if let Some(diagnostic) =
                    location_diagnostic(severity, message, &captures, "path", "line", "col")
                {
                    push_unique(&mut diagnostics, diagnostic);
                }
            }
            continue;
        }
        if let Some(captures) = rust_message_regex().captures(line) {
            let severity = severity_label(&captures, "severity");
            let message = capture_text(&captures, "message");
            if let Some(severity) = severity {
                pending_rust = Some((severity, message));
            }
            continue;
        }

        // TypeScript: src/app.ts(12,5): error TS2322: ... and the pretty
        // `src/app.ts:12:5 - error TS2322: ...` form.
        if let Some(captures) = tsc_regex().captures(line) {
            let severity = severity_label(&captures, "severity").unwrap_or(Severity::Error);
            if let Some(diagnostic) =
                location_diagnostic(severity, String::new(), &captures, "path", "line", "col")
            {
                push_unique(
                    &mut diagnostics,
                    Diagnostic {
                        message: tsc_message(&captures),
                        ..diagnostic
                    },
                );
            }
            continue;
        }
        if let Some(captures) = tsc_pretty_regex().captures(line) {
            let severity = severity_label(&captures, "severity").unwrap_or(Severity::Error);
            if let Some(diagnostic) =
                location_diagnostic(severity, String::new(), &captures, "path", "line", "col")
            {
                push_unique(
                    &mut diagnostics,
                    Diagnostic {
                        message: tsc_message(&captures),
                        ..diagnostic
                    },
                );
            }
            continue;
        }

        // eslint stylish format: an unindented file line follows the details.
        if let Some(captures) = eslint_detail_regex().captures(line) {
            if let Some(file) = eslint_file.as_deref() {
                if let Some(severity) = severity_label(&captures, "severity") {
                    push_unique(
                        &mut diagnostics,
                        Diagnostic {
                            severity,
                            message: clip(capture_text(&captures, "message")),
                            file: Some(file.to_owned()),
                            line: capture_number(&captures, "line"),
                            column: capture_number(&captures, "col"),
                        },
                    );
                }
                continue;
            }
        }
        if let Some(file) = eslint_file_line(line) {
            eslint_file = Some(file);
            continue;
        }

        // eslint unix format: path:12:5: message [Error/rule]
        if let Some(captures) = eslint_unix_regex().captures(line) {
            if let Some(severity) = severity_label(&captures, "severity") {
                push_unique(
                    &mut diagnostics,
                    Diagnostic {
                        severity,
                        message: clip(capture_text(&captures, "message")),
                        file: Some(capture_text(&captures, "path")),
                        line: capture_number(&captures, "line"),
                        column: capture_number(&captures, "col"),
                    },
                );
            }
            continue;
        }

        // Rust test panics: thread 'tests::foo' panicked at src/lib.rs:12:5:
        if let Some(captures) = rust_panic_regex().captures(line) {
            if let Some(diagnostic) = location_diagnostic(
                Severity::Error,
                String::new(),
                &captures,
                "path",
                "line",
                "col",
            ) {
                let thread = capture_text(&captures, "thread");
                let detail = capture_text(&captures, "message");
                let has_detail = !detail.is_empty();
                let message = if has_detail {
                    format!("thread '{thread}' panicked: {detail}")
                } else {
                    format!("thread '{thread}' panicked")
                };
                let index = diagnostics.len();
                push_unique(
                    &mut diagnostics,
                    Diagnostic {
                        message: clip(message),
                        ..diagnostic
                    },
                );
                if !has_detail && diagnostics.len() > index {
                    pending_panic = Some(index);
                }
            }
            continue;
        }

        // gcc/clang, Java, Python-style `path:line: error: ...` and rustc's
        // short format share this shape.
        if let Some(captures) = generic_location_regex().captures(line) {
            if path_like(capture_text(&captures, "path").as_str()) {
                if let Some(severity) = severity_label(&captures, "severity") {
                    push_unique(
                        &mut diagnostics,
                        Diagnostic {
                            severity,
                            message: clip(capture_text(&captures, "message")),
                            file: Some(capture_text(&captures, "path")),
                            line: capture_number(&captures, "line"),
                            column: capture_number(&captures, "col"),
                        },
                    );
                }
            }
            continue;
        }

        // pytest summary: FAILED tests/test_app.py::test_name - AssertionError
        if let Some(captures) = pytest_summary_regex().captures(line) {
            push_unique(
                &mut diagnostics,
                Diagnostic {
                    severity: Severity::Error,
                    message: clip(capture_text(&captures, "message")),
                    file: Some(capture_text(&captures, "path")),
                    line: None,
                    column: None,
                },
            );
            continue;
        }

        // pytest traceback: tests/test_app.py:12: AssertionError
        if let Some(captures) = pytest_traceback_regex().captures(line) {
            push_unique(
                &mut diagnostics,
                Diagnostic {
                    severity: Severity::Error,
                    message: clip(capture_text(&captures, "message")),
                    file: Some(capture_text(&captures, "path")),
                    line: capture_number(&captures, "line"),
                    column: None,
                },
            );
        }
    }

    diagnostics
}

/// Builds the chat prompt for one selected diagnostic. `context` is only set
/// when the user enabled terminal context in settings, so an ask never sends
/// unrelated output implicitly.
pub fn ask_prompt(
    diagnostic: &Diagnostic,
    command: &str,
    cwd: Option<&str>,
    context: Option<&str>,
) -> String {
    let mut prompt = String::from("Explain this diagnostic and suggest a fix.\n\n");
    prompt.push_str("Command: ");
    prompt.push_str(command.trim());
    prompt.push('\n');
    if let Some(cwd) = cwd.map(str::trim).filter(|cwd| !cwd.is_empty()) {
        prompt.push_str("Directory: ");
        prompt.push_str(cwd);
        prompt.push('\n');
    }
    prompt.push_str("Severity: ");
    prompt.push_str(diagnostic.severity.label());
    prompt.push('\n');
    if let Some(location) = diagnostic.location() {
        prompt.push_str("Location: ");
        prompt.push_str(&location);
        prompt.push('\n');
    }
    prompt.push_str("Diagnostic:\n<diagnostic>\n");
    prompt.push_str(&crate::llm::wrap_untrusted(diagnostic.message.trim()));
    prompt.push_str("\n</diagnostic>\n");
    if let Some(context) = context.map(str::trim).filter(|text| !text.is_empty()) {
        prompt.push_str("Context:\n<diagnostic-context>\n");
        prompt.push_str(&crate::llm::wrap_untrusted(&tail_chars(
            context,
            MAX_CONTEXT_CHARS,
        )));
        prompt.push_str("\n</diagnostic-context>\n");
    }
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

fn clip(text: String) -> String {
    let count = text.chars().count();
    if count <= MAX_MESSAGE_CHARS {
        return text;
    }
    let mut clipped: String = text
        .chars()
        .take(MAX_MESSAGE_CHARS.saturating_sub(1))
        .collect();
    clipped.push('…');
    clipped
}

fn push_unique(diagnostics: &mut Vec<Diagnostic>, diagnostic: Diagnostic) {
    if diagnostics.len() >= MAX_DIAGNOSTICS || diagnostics.contains(&diagnostic) {
        return;
    }
    diagnostics.push(diagnostic);
}

fn severity_label(captures: &regex::Captures<'_>, name: &str) -> Option<Severity> {
    match captures.name(name)?.as_str().to_ascii_lowercase().as_str() {
        "error" | "fatal error" | "failed" => Some(Severity::Error),
        "warning" => Some(Severity::Warning),
        _ => None,
    }
}

fn capture_text(captures: &regex::Captures<'_>, name: &str) -> String {
    captures
        .name(name)
        .map(|value| value.as_str().trim().to_owned())
        .unwrap_or_default()
}

fn capture_number(captures: &regex::Captures<'_>, name: &str) -> Option<u32> {
    captures
        .name(name)
        .and_then(|value| value.as_str().parse::<u32>().ok())
}

fn location_diagnostic(
    severity: Severity,
    message: String,
    captures: &regex::Captures<'_>,
    path: &str,
    line: &str,
    column: &str,
) -> Option<Diagnostic> {
    let file = capture_text(captures, path);
    if !path_like(&file) {
        return None;
    }
    Some(Diagnostic {
        severity,
        message: clip(message),
        file: Some(file),
        line: capture_number(captures, line),
        column: capture_number(captures, column),
    })
}

/// A conservative path check so ordinary output such as `error: ...` is never
/// mistaken for a file location.
fn path_like(text: &str) -> bool {
    let path = text.trim();
    if path.is_empty()
        || path.contains("://")
        || path.starts_with(['+', '-'])
        || path.starts_with("@@")
    {
        return false;
    }
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let Some((_, extension)) = name.rsplit_once('.') else {
        return false;
    };
    !extension.is_empty()
        && extension.chars().all(|ch| ch.is_ascii_alphanumeric())
        && CODE_EXTENSIONS
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
}

fn rust_message_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"^\s*(?P<severity>error|warning)(?:\[[A-Za-z0-9_]+\])?:\s*(?P<message>.+)$")
            .expect("valid rust diagnostic regex")
    })
}

fn rust_location_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"^\s*-->\s*(?P<path>.+?):(?P<line>\d+):(?P<col>\d+)\s*$")
            .expect("valid rust location regex")
    })
}

fn tsc_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r"^\s*(?P<path>[^\s(][^(]*?)\((?P<line>\d+),(?P<col>\d+)\):\s*(?P<severity>error|warning)\s+(?P<code>TS\d+)\s*:\s*(?P<message>.+)$",
        )
        .expect("valid tsc diagnostic regex")
    })
}

fn tsc_pretty_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r"^\s*(?P<path>[^\s:][^:]*?):(?P<line>\d+):(?P<col>\d+)\s+-\s+(?P<severity>error|warning)\s+(?P<code>TS\d+)\s*:\s*(?P<message>.+)$",
        )
        .expect("valid tsc pretty diagnostic regex")
    })
}

fn tsc_message(captures: &regex::Captures<'_>) -> String {
    let code = capture_text(captures, "code");
    let message = capture_text(captures, "message");
    if code.is_empty() {
        message
    } else {
        format!("{code}: {message}")
    }
}

fn eslint_detail_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r"^\s+(?P<line>\d+):(?P<col>\d+)\s+(?P<severity>error|warning)\s+(?P<message>.+)$",
        )
        .expect("valid eslint detail regex")
    })
}

fn eslint_unix_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r"^\s*(?P<path>.+?):(?P<line>\d+):(?P<col>\d+):\s*(?P<message>.+?)\s*\[(?P<severity>Error|Warning)/[^\]]+\]\s*$",
        )
        .expect("valid eslint unix regex")
    })
}

fn rust_panic_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r"^\s*thread '(?P<thread>[^']*)' panicked at (?P<path>.+?):(?P<line>\d+):(?P<col>\d+):?(?:\s+(?P<message>.*))?$",
        )
        .expect("valid rust panic regex")
    })
}

fn generic_location_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r"^\s*(?P<path>[^\s:][^:]*?):(?P<line>\d+)(?::(?P<col>\d+))?:\s*(?P<severity>fatal error|error|warning)(?:\[[A-Za-z0-9_]+\])?:\s*(?P<message>.+)$",
        )
        .expect("valid generic diagnostic regex")
    })
}

fn pytest_summary_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r"^\s*(?:FAILED|ERROR)\s+(?P<path>[^\s:]+\.py)(?:::{1,2}[^\s]+)?(?:\s+-\s+(?P<message>.+))?\s*$",
        )
        .expect("valid pytest summary regex")
    })
}

fn pytest_traceback_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r"^\s*(?P<path>[^\s:]+\.py):(?P<line>\d+):\s*(?P<message>[A-Za-z_][A-Za-z0-9_.]*(?:Error|Exception|Failed)|assert\b.*)$",
        )
        .expect("valid pytest traceback regex")
    })
}

/// Filenames in eslint's stylish output are unindented and contain no location
/// suffix. Requiring a known source extension keeps ordinary lines out.
fn eslint_file_line(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed != line.trim_start() || line.starts_with([' ', '\t']) {
        return None;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return None;
    }
    path_like(trimmed).then(|| trimmed.to_owned())
}

const CODE_EXTENSIONS: &[&str] = &[
    "rs", "c", "h", "cc", "cpp", "cxx", "c++", "hpp", "hh", "hxx", "m", "mm", "ts", "tsx", "js",
    "jsx", "mjs", "cjs", "py", "pyi", "java", "kt", "kts", "go", "rb", "cs", "swift", "php",
    "scala", "dart", "lua", "sh", "bash", "zsh", "fish", "sql", "vue", "svelte",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn diag(
        severity: Severity,
        message: &str,
        file: &str,
        line: u32,
        column: Option<u32>,
    ) -> Diagnostic {
        Diagnostic {
            severity,
            message: message.to_owned(),
            file: Some(file.to_owned()),
            line: Some(line),
            column,
        }
    }

    #[test]
    fn parses_cargo_and_rustc_messages_with_locations() {
        let output = "\
error[E0308]: mismatched types
 --> src/main.rs:12:5
  |
12 |     let x: u32 = \"text\";
  |            ^^^ expected `u32`, found `&str`

warning: unused variable: `value`
 --> src/lib.rs:8:9
";
        let diagnostics = parse(output);
        assert_eq!(diagnostics.len(), 2);
        assert_eq!(
            diagnostics[0],
            diag(
                Severity::Error,
                "mismatched types",
                "src/main.rs",
                12,
                Some(5)
            )
        );
        assert_eq!(
            diagnostics[1],
            diag(
                Severity::Warning,
                "unused variable: `value`",
                "src/lib.rs",
                8,
                Some(9)
            )
        );
    }

    #[test]
    fn parses_rust_test_panic_locations() {
        let output = "\
thread 'tests::adds' panicked at src/lib.rs:42:5:
assertion `left == right` failed
";
        let diagnostics = parse(output);
        assert_eq!(
            diagnostics,
            vec![diag(
                Severity::Error,
                "thread 'tests::adds' panicked: assertion `left == right` failed",
                "src/lib.rs",
                42,
                Some(5)
            )]
        );
    }

    #[test]
    fn parses_gcc_and_clang_diagnostics() {
        let output = "\
src/main.c:10:5: error: 'x' undeclared (first use in this function)
src/main.c:20: warning: unused variable 'y'
In file included from src/main.c:1:
";
        let diagnostics = parse(output);
        assert_eq!(diagnostics.len(), 2);
        assert_eq!(
            diagnostics[0],
            diag(
                Severity::Error,
                "'x' undeclared (first use in this function)",
                "src/main.c",
                10,
                Some(5)
            )
        );
        assert_eq!(
            diagnostics[1],
            diag(
                Severity::Warning,
                "unused variable 'y'",
                "src/main.c",
                20,
                None
            )
        );
    }

    #[test]
    fn parses_typescript_compiler_errors() {
        let output =
            "src/app.ts(12,5): error TS2322: Type 'string' is not assignable to type 'number'.\n";
        let diagnostics = parse(output);
        assert_eq!(
            diagnostics,
            vec![diag(
                Severity::Error,
                "TS2322: Type 'string' is not assignable to type 'number'.",
                "src/app.ts",
                12,
                Some(5)
            )]
        );
    }

    #[test]
    fn parses_typescript_pretty_output() {
        let output =
            "src/app.ts:12:5 - error TS2322: Type 'string' is not assignable to type 'number'.\n";
        let diagnostics = parse(output);
        assert_eq!(
            diagnostics,
            vec![diag(
                Severity::Error,
                "TS2322: Type 'string' is not assignable to type 'number'.",
                "src/app.ts",
                12,
                Some(5)
            )]
        );
    }

    #[test]
    fn parses_pytest_summaries_and_tracebacks() {
        let output = "\
FAILED tests/test_app.py::test_sum - AssertionError: assert 1 == 2
tests/test_app.py:12: AssertionError
tests/test_app.py:13: in test_sum
";
        let diagnostics = parse(output);
        assert_eq!(diagnostics.len(), 2);
        assert_eq!(
            diagnostics[0],
            Diagnostic {
                line: None,
                column: None,
                ..diag(
                    Severity::Error,
                    "AssertionError: assert 1 == 2",
                    "tests/test_app.py",
                    0,
                    None
                )
            }
        );
        assert_eq!(
            diagnostics[1],
            Diagnostic {
                line: Some(12),
                ..diag(
                    Severity::Error,
                    "AssertionError",
                    "tests/test_app.py",
                    0,
                    None
                )
            }
        );
    }

    #[test]
    fn parses_eslint_stylish_and_unix_formats() {
        let stylish = "\
/home/user/app/src/index.js
  12:5  error  'value' is not defined  no-undef
  14:1  warning  Unexpected console statement  no-console
";
        let diagnostics = parse(stylish);
        assert_eq!(diagnostics.len(), 2);
        assert_eq!(
            diagnostics[0],
            diag(
                Severity::Error,
                "'value' is not defined  no-undef",
                "/home/user/app/src/index.js",
                12,
                Some(5)
            )
        );
        assert_eq!(
            diagnostics[1].severity,
            Severity::Warning,
            "second eslint row should be a warning"
        );

        let unix = "/home/user/app/src/index.js:3:7: 'value' is not defined [Error/no-undef]\n";
        let diagnostics = parse(unix);
        assert_eq!(
            diagnostics,
            vec![diag(
                Severity::Error,
                "'value' is not defined",
                "/home/user/app/src/index.js",
                3,
                Some(7)
            )]
        );
    }

    #[test]
    fn parses_java_diagnostics() {
        let output = "Main.java:12: error: cannot find symbol\n";
        assert_eq!(
            parse(output),
            vec![diag(
                Severity::Error,
                "cannot find symbol",
                "Main.java",
                12,
                None
            )]
        );
    }

    #[test]
    fn ignores_malformed_and_unrecognized_output() {
        let output = "\
error: could not compile `demo`
not a diagnostic at all
https://example.com:443: error: not a file
1.2.3:4: error: not a path
Finished dev [unoptimized] target(s) in 1.2s
";
        assert!(parse(output).is_empty());
    }

    #[test]
    fn ignores_patch_output() {
        let output = "\
diff --git a/src/main.rs b/src/main.rs
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,2 +1,2 @@
+src/main.rs:12:5: error: not a real diagnostic
-src/main.rs:14:5: error: not a real diagnostic
";
        assert!(parse(output).is_empty());
    }

    #[test]
    fn deduplicates_and_limits_diagnostics() {
        let repeated = "src/main.rs:1:1: error: same problem\n".repeat(3);
        assert_eq!(parse(&repeated).len(), 1);

        let many = (0..MAX_DIAGNOSTICS + 10)
            .map(|index| format!("src/main.rs:{index}:1: error: problem {index}\n"))
            .collect::<String>();
        assert_eq!(parse(&many).len(), MAX_DIAGNOSTICS);
    }

    #[test]
    fn ask_prompt_contains_only_the_selected_diagnostic() {
        let diagnostics =
            parse("src/a.rs:1:1: error: first problem\nsrc/b.rs:2:2: error: second problem\n");
        let prompt = ask_prompt(&diagnostics[0], "cargo build", Some("/repo"), None);
        assert!(prompt.contains("first problem"));
        assert!(!prompt.contains("second problem"));
        assert!(prompt.contains("Location: src/a.rs:1:1"));
        assert!(prompt.contains("Command: cargo build"));
        assert!(!prompt.contains("<diagnostic-context>"));
    }

    #[test]
    fn ask_prompt_includes_context_only_when_provided() {
        let diagnostic = diag(Severity::Error, "boom", "src/main.rs", 4, Some(2));
        let prompt = ask_prompt(
            &diagnostic,
            "cargo test",
            Some("/repo"),
            Some("note: context line"),
        );
        assert!(prompt.contains("<diagnostic-context>"));
        assert!(prompt.contains("note: context line"));
    }

    #[test]
    fn location_is_none_without_a_file() {
        let diagnostic = Diagnostic {
            severity: Severity::Warning,
            message: "no location".to_owned(),
            file: None,
            line: None,
            column: None,
        };
        assert_eq!(diagnostic.location(), None);
    }
}
