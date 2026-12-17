//! Offline command explanations from installed man pages and optional tldr cache.
//!
//! The lookup only reads local documentation. It never executes the command
//! being explained, never invokes a shell, and never calls a network client.
//! `tldr` is invoked with the client's offline/cached-only flag (`--offline`
//! for tlrc, `--no-auto-update` for tealdeer) so it only reads its local cache.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Maximum characters accepted from the command input box or terminal selection.
pub const MAX_INPUT_CHARS: usize = 512;
/// Maximum number of lines shown in the explanation panel.
pub const MAX_OUTPUT_LINES: usize = 200;
/// Maximum number of characters shown in the explanation panel.
pub const MAX_OUTPUT_CHARS: usize = 16_000;
/// Maximum characters kept on a single rendered line.
pub const MAX_LINE_CHARS: usize = 500;
/// Maximum lines extracted from the man page OPTIONS section.
pub const MAX_OPTION_LINES: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocSource {
    Man,
    Tldr,
}

impl DocSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Man => "man",
            Self::Tldr => "tldr",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandQuery {
    /// Executable name used for the documentation lookup.
    pub command: String,
    /// Original trimmed input, kept for display and the explicit Ask AI action.
    pub input: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Explanation {
    pub command: String,
    pub source: DocSource,
    /// Version reported by the local documentation tool when available.
    pub version: Option<String>,
    pub title: Option<String>,
    pub synopsis: Option<String>,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExplainError {
    EmptyInput,
    InputTooLong,
    UnsafeInput(String),
    InvalidCommand,
    MissingTools,
    NotFound { command: String },
    Failed(String),
}

impl ExplainError {
    /// Actionable guidance shown in the panel. Local failures never suggest
    /// sending data anywhere unless the user chooses the separate AI action.
    pub fn guidance(&self) -> String {
        match self {
            Self::EmptyInput => "Enter a command to look up, for example `grep`.".to_owned(),
            Self::InputTooLong => format!(
                "Command text is too long (maximum {MAX_INPUT_CHARS} characters)."
            ),
            Self::UnsafeInput(reason) => format!(
                "Command input was rejected for safety: {reason}. Enter one simple command name without shell operators."
            ),
            Self::InvalidCommand => {
                "Could not find a valid command name. Enter a command name such as `ls` or `git`."
                    .to_owned()
            }
            Self::MissingTools => {
                "No local documentation tools were found. Install `man` (for example man-db) for man pages, and optionally `tldr` (for example tealdeer with cached pages). Local explanations never use the network."
                    .to_owned()
            }
            Self::NotFound { command } => format!(
                "No local man page or cached tldr entry was found for `{command}`. Check the spelling, install the command's documentation package, or try `man -k {command}` to search installed man pages. Local explanations never use the network."
            ),
            Self::Failed(detail) => {
                format!("Local documentation lookup failed: {detail}")
            }
        }
    }
}

impl std::fmt::Display for ExplainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.guidance())
    }
}

impl std::error::Error for ExplainError {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolPaths {
    pub man: Option<PathBuf>,
    pub tldr: Option<PathBuf>,
}

impl ToolPaths {
    /// Discovers `man` and `tldr` on `PATH`.
    pub fn discover() -> Self {
        let Some(path) = std::env::var_os("PATH") else {
            return Self::default();
        };
        Self::from_path(&path)
    }

    /// Builds tool paths from a `PATH`-formatted value. Exposed for tests and
    /// callers that need deterministic discovery.
    pub fn from_path(path: &OsStr) -> Self {
        Self {
            man: find_executable("man", path),
            tldr: find_executable("tldr", path),
        }
    }
}

/// Extracts a safe command name from selected text or typed input.
///
/// The command is never passed to a shell. Shell control operators and control
/// characters are rejected so a selected command chain cannot become an
/// unexpected lookup, and only a simple executable name is returned.
pub fn parse_command(input: &str) -> Result<CommandQuery, ExplainError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ExplainError::EmptyInput);
    }
    if trimmed.chars().count() > MAX_INPUT_CHARS {
        return Err(ExplainError::InputTooLong);
    }
    if let Some(ch) = trimmed.chars().find(|ch| ch.is_control()) {
        return Err(ExplainError::UnsafeInput(format!(
            "control character U+{:04X}",
            ch as u32
        )));
    }
    if let Some(ch) = trimmed.chars().find(|ch| {
        matches!(
            ch,
            ';' | '&' | '|' | '<' | '>' | '`' | '$' | '(' | ')' | '{' | '}'
        )
    }) {
        return Err(ExplainError::UnsafeInput(format!("shell operator `{ch}`")));
    }

    let token = trimmed.split_whitespace().next().unwrap_or_default();
    let token = strip_matching_quotes(token);
    if token.is_empty() {
        return Err(ExplainError::InvalidCommand);
    }
    if token.starts_with('-') {
        return Err(ExplainError::UnsafeInput(
            "options cannot be used as a command name".to_owned(),
        ));
    }
    if token.contains('/') || token.contains('\\') {
        return Err(ExplainError::UnsafeInput(
            "command paths are not accepted; enter the command name only".to_owned(),
        ));
    }
    if token.chars().count() > 128
        || !token
            .chars()
            .enumerate()
            .all(|(i, ch)| valid_command_char(i, ch))
    {
        return Err(ExplainError::InvalidCommand);
    }
    if token == "." || token == ".." {
        return Err(ExplainError::InvalidCommand);
    }
    Ok(CommandQuery {
        command: token.to_owned(),
        input: trimmed.to_owned(),
    })
}

fn valid_command_char(index: usize, ch: char) -> bool {
    if index == 0 {
        ch.is_ascii_alphanumeric()
    } else {
        ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '+' | '-')
    }
}

fn strip_matching_quotes(token: &str) -> &str {
    let bytes = token.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return &token[1..token.len() - 1];
        }
    }
    token
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManSummary {
    pub name: Option<String>,
    pub synopsis: Option<String>,
    pub description: Option<String>,
    pub options: Option<String>,
    /// Concise, sanitized, bounded text ready for the panel.
    pub body: String,
}

/// Removes ANSI/VT escape sequences, overstrike backspaces and unsafe control
/// characters from terminal or man-page output.
pub fn sanitize_terminal_text(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\u{1b}' => {
                i += 1;
                match chars.get(i).copied() {
                    Some('[') => {
                        i += 1;
                        while i < chars.len() {
                            let next = chars[i];
                            i += 1;
                            if ('@'..='~').contains(&next) {
                                break;
                            }
                        }
                    }
                    Some(']') => {
                        i += 1;
                        while i < chars.len() {
                            if chars[i] == '\u{7}' {
                                i += 1;
                                break;
                            }
                            if chars[i] == '\u{1b}' && chars.get(i + 1) == Some(&'\\') {
                                i += 2;
                                break;
                            }
                            i += 1;
                        }
                    }
                    Some(_) => i += 1,
                    None => {}
                }
            }
            '\u{9b}' => {
                i += 1;
                while i < chars.len() {
                    let next = chars[i];
                    i += 1;
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            '\u{8}' => {
                i += 1;
                if !out.is_empty() && !out.ends_with('\n') {
                    out.pop();
                }
            }
            '\r' => {
                i += 1;
                if chars.get(i) == Some(&'\n') {
                    // Normalize CRLF to a single LF on the next iteration.
                } else {
                    out.push('\n');
                }
            }
            '\n' => {
                out.push('\n');
                i += 1;
            }
            '\t' => {
                i += 1;
                let column = out
                    .rsplit('\n')
                    .next()
                    .map(|line| line.chars().count())
                    .unwrap_or(0);
                let spaces = 8 - (column % 8);
                for _ in 0..spaces {
                    out.push(' ');
                }
            }
            ch if ch.is_control() => {
                i += 1;
            }
            ch => {
                out.push(ch);
                i += 1;
            }
        }
    }
    out
}

fn normalized_lines(raw: &str) -> Vec<String> {
    let sanitized = sanitize_terminal_text(raw);
    let mut lines = Vec::new();
    let mut previous_blank = false;
    for line in sanitized.lines() {
        let trimmed = line.trim_end();
        let blank = trimmed.trim().is_empty();
        if blank {
            if !previous_blank && !lines.is_empty() {
                lines.push(String::new());
            }
            previous_blank = true;
        } else {
            lines.push(trimmed.to_owned());
            previous_blank = false;
        }
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines
}

fn is_man_heading(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.len() < 2 || trimmed.len() > 40 || line != trimmed {
        return false;
    }
    let mut has_alpha = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_uppercase() {
            has_alpha = true;
        } else if !(ch.is_ascii_digit() || matches!(ch, ' ' | '-' | '&' | '/' | ',')) {
            return false;
        }
    }
    has_alpha
}

/// Extracts a concise summary (NAME, SYNOPSIS, DESCRIPTION and an OPTIONS
/// excerpt) from formatted man output. Falls back to the sanitized bounded page
/// when the page does not use recognizable section headings.
pub fn extract_man_summary(raw: &str) -> ManSummary {
    let lines = normalized_lines(raw);
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    let mut current: Option<(String, Vec<String>)> = None;
    for line in &lines {
        if is_man_heading(line) {
            if let Some(section) = current.take() {
                sections.push(section);
            }
            current = Some((line.trim().to_owned(), Vec::new()));
        } else if let Some((_, body)) = current.as_mut() {
            body.push(line.clone());
        }
    }
    if let Some(section) = current.take() {
        sections.push(section);
    }

    let find = |name: &str| -> Option<&[String]> {
        sections
            .iter()
            .find(|(heading, _)| heading.eq_ignore_ascii_case(name))
            .map(|(_, body)| body.as_slice())
    };

    let name = find("NAME").and_then(join_paragraph);
    let synopsis = find("SYNOPSIS").and_then(|body| trim_block(body, 20));
    let description = find("DESCRIPTION")
        .and_then(first_paragraph)
        .or_else(|| find("DESCRIPTION").and_then(join_paragraph));
    let options = find("OPTIONS").and_then(|body| trim_block(body, MAX_OPTION_LINES));

    let mut rendered = String::new();
    push_man_section(&mut rendered, "NAME", name.as_deref());
    push_man_section(&mut rendered, "SYNOPSIS", synopsis.as_deref());
    push_man_section(&mut rendered, "DESCRIPTION", description.as_deref());
    push_man_section(&mut rendered, "OPTIONS", options.as_deref());

    if rendered.is_empty() {
        rendered = bound_output(&lines.join("\n"), MAX_OUTPUT_LINES, MAX_OUTPUT_CHARS);
    } else {
        rendered = bound_output(&rendered, MAX_OUTPUT_LINES, MAX_OUTPUT_CHARS);
    }

    ManSummary {
        name,
        synopsis,
        description,
        options,
        body: rendered,
    }
}

fn push_man_section(out: &mut String, heading: &str, body: Option<&str>) {
    let Some(body) = body.map(str::trim).filter(|body| !body.is_empty()) else {
        return;
    };
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(heading);
    out.push('\n');
    for line in body.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            out.push('\n');
        } else {
            out.push_str("  ");
            out.push_str(line);
            out.push('\n');
        }
    }
    // Remove the trailing newline; the next section adds the separator.
    if out.ends_with('\n') {
        out.pop();
    }
}

fn join_paragraph(lines: &[String]) -> Option<String> {
    let paragraph: Vec<&str> = lines
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect();
    if paragraph.is_empty() {
        None
    } else {
        Some(paragraph.join(" "))
    }
}

fn first_paragraph(lines: &[String]) -> Option<String> {
    let start = lines.iter().position(|line| !line.trim().is_empty())?;
    let mut paragraph = Vec::new();
    for line in &lines[start..] {
        if line.trim().is_empty() {
            break;
        }
        paragraph.push(line.trim());
    }
    if paragraph.is_empty() {
        None
    } else {
        Some(paragraph.join(" "))
    }
}

fn trim_block(lines: &[String], max_lines: usize) -> Option<String> {
    let mut lines: Vec<String> = lines
        .iter()
        .map(|line| line.trim_end().to_owned())
        .collect();
    while lines.first().is_some_and(|line| line.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        return None;
    }
    let common_indent = lines
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.chars().take_while(|ch| *ch == ' ').count())
        .min()
        .unwrap_or(0);
    let lines: Vec<String> = lines
        .into_iter()
        .map(|line| {
            if line.trim().is_empty() {
                String::new()
            } else {
                line.chars().skip(common_indent).collect()
            }
        })
        .collect();
    let mut block: Vec<String> = lines.into_iter().take(max_lines).collect();
    if block.len() > 1 {
        // Collapse runs of blank lines inside the section.
        let mut compact = Vec::with_capacity(block.len());
        let mut previous_blank = false;
        for line in block.drain(..) {
            let blank = line.trim().is_empty();
            if blank && previous_blank {
                continue;
            }
            previous_blank = blank;
            compact.push(line);
        }
        block = compact;
    }
    Some(block.join("\n"))
}

fn build_man_explanation(command: &str, raw: &str, version: Option<String>) -> Explanation {
    let summary = extract_man_summary(raw);
    Explanation {
        command: command.to_owned(),
        source: DocSource::Man,
        version,
        title: summary.name.clone(),
        synopsis: summary.synopsis.clone(),
        body: summary.body,
    }
}

fn build_tldr_explanation(command: &str, raw: &str, version: Option<String>) -> Explanation {
    let lines = normalized_lines(raw);
    let title = lines
        .iter()
        .find_map(|line| line.strip_prefix("# ").map(|title| title.trim().to_owned()))
        .filter(|title| !title.is_empty());
    let body = bound_output(&lines.join("\n"), MAX_OUTPUT_LINES, MAX_OUTPUT_CHARS);
    Explanation {
        command: command.to_owned(),
        source: DocSource::Tldr,
        version,
        title,
        synopsis: None,
        body,
    }
}

/// Clips text to line and character budgets without splitting UTF-8 code points.
pub fn bound_output(text: &str, max_lines: usize, max_chars: usize) -> String {
    const MARKER: &str = "\n... (output truncated)";
    if max_lines == 0 || max_chars == 0 {
        return String::new();
    }

    let mut lines: Vec<String> = Vec::new();
    let mut used_chars = 0usize;
    let mut truncated = false;
    let marker_chars = MARKER.chars().count();

    for raw_line in text.lines() {
        if lines.len() >= max_lines {
            truncated = true;
            break;
        }
        let separator = usize::from(!lines.is_empty());
        let remaining = max_chars.saturating_sub(used_chars + separator);
        if remaining == 0 {
            truncated = true;
            break;
        }
        let line = clip_chars(raw_line, MAX_LINE_CHARS.min(remaining));
        let line_len = line.chars().count();
        used_chars += separator + line_len;
        lines.push(line);
        if line_len == remaining && raw_line.chars().count() > remaining {
            truncated = true;
            break;
        }
    }

    if truncated && max_lines >= 2 && max_chars > marker_chars {
        while !lines.is_empty() {
            if used_chars + marker_chars <= max_chars && lines.len() < max_lines {
                break;
            }
            let removed = lines.pop().unwrap_or_default();
            used_chars = used_chars
                .saturating_sub(removed.chars().count())
                .saturating_sub(usize::from(!lines.is_empty()));
        }
        if lines.is_empty() {
            return clip_chars(MARKER.trim_start(), max_chars);
        }
        if used_chars + marker_chars <= max_chars && lines.len() < max_lines {
            let mut result = lines.join("\n");
            result.push_str(MARKER);
            return result;
        }
    }

    let mut result = lines.join("\n");
    if result.chars().count() > max_chars {
        result = clip_chars(&result, max_chars);
    }
    result
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    if max_chars == 1 {
        return "…".to_owned();
    }
    let mut clipped: String = text.chars().take(max_chars - 1).collect();
    clipped.push('…');
    clipped
}

/// Finds local man/tldr tools and looks up `input` without executing it.
pub fn lookup_command(input: &str) -> Result<Explanation, ExplainError> {
    let query = parse_command(input)?;
    let tools = ToolPaths::discover();
    lookup_query_with_tools(&query, &tools)
}

/// Looks up `input` using explicit tool paths. Useful for deterministic tests
/// and callers with a restricted `PATH`.
pub fn lookup_command_with_tools(
    input: &str,
    tools: &ToolPaths,
) -> Result<Explanation, ExplainError> {
    let query = parse_command(input)?;
    lookup_query_with_tools(&query, tools)
}

fn lookup_query_with_tools(
    query: &CommandQuery,
    tools: &ToolPaths,
) -> Result<Explanation, ExplainError> {
    if tools.man.is_none() && tools.tldr.is_none() {
        return Err(ExplainError::MissingTools);
    }

    let mut last_error: Option<String> = None;
    let mut ran_without_page = false;

    if let Some(man) = tools.man.as_deref() {
        match run_man(man, &query.command) {
            Ok(Some(raw)) => {
                let version = tool_version(man, &["--version"]);
                return Ok(build_man_explanation(&query.command, &raw, version));
            }
            Ok(None) => ran_without_page = true,
            Err(err) => last_error = Some(err.to_string()),
        }
    }

    if let Some(tldr) = tools.tldr.as_deref() {
        match run_tldr(tldr, &query.command) {
            Ok(TldrOutcome::Found(raw)) => {
                let version = tool_version(tldr, &["--version"]);
                return Ok(build_tldr_explanation(&query.command, &raw, version));
            }
            Ok(TldrOutcome::NotFound) => ran_without_page = true,
            Ok(TldrOutcome::UnsupportedClient) => {
                last_error = Some(format!(
                    "`{}` does not support an offline cache-only lookup flag",
                    tldr.display()
                ));
            }
            Err(err) => last_error = Some(err.to_string()),
        }
    }

    if !ran_without_page {
        if let Some(err) = last_error {
            return Err(ExplainError::Failed(err));
        }
    }
    Err(ExplainError::NotFound {
        command: query.command.clone(),
    })
}

struct ToolRun {
    success: bool,
    stdout: String,
    stderr: String,
}

fn run_man(program: &Path, command: &str) -> io::Result<Option<String>> {
    let output = run_tool(program, &[OsString::from("--"), OsString::from(command)])?;
    if output.success && !output.stdout.trim().is_empty() {
        Ok(Some(output.stdout))
    } else {
        Ok(None)
    }
}

enum TldrOutcome {
    Found(String),
    NotFound,
    UnsupportedClient,
}

/// Detects the cache-only lookup flag supported by the installed tldr client.
/// tealdeer uses `--no-auto-update` while tlrc and other clients use
/// `--offline`. Returns `None` when the client supports neither, so callers can
/// skip it instead of mistaking the error for a missing page.
fn tldr_offline_flag(program: &Path) -> io::Result<Option<&'static str>> {
    let output = run_tool(program, &[OsString::from("--help")])?;
    let help = format!("{}\n{}", output.stdout, output.stderr);
    if help.contains("--no-auto-update") {
        Ok(Some("--no-auto-update"))
    } else if help.contains("--offline") {
        Ok(Some("--offline"))
    } else {
        Ok(None)
    }
}

fn run_tldr(program: &Path, command: &str) -> io::Result<TldrOutcome> {
    let Some(flag) = tldr_offline_flag(program)? else {
        return Ok(TldrOutcome::UnsupportedClient);
    };
    let output = run_tool(
        program,
        &[
            OsString::from(flag),
            OsString::from("--"),
            OsString::from(command),
        ],
    )?;
    if output.success && !output.stdout.trim().is_empty() {
        Ok(TldrOutcome::Found(output.stdout))
    } else {
        Ok(TldrOutcome::NotFound)
    }
}

fn tool_version(program: &Path, args: &[&str]) -> Option<String> {
    let output = run_tool(
        program,
        &args.iter().map(OsString::from).collect::<Vec<_>>(),
    )
    .ok()?;
    if !output.success {
        return None;
    }
    let sanitized = sanitize_terminal_text(&output.stdout);
    let first_line = sanitized
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let line = clip_chars(first_line, 80);
    (!line.is_empty()).then_some(line)
}

fn run_tool(program: &Path, args: &[OsString]) -> io::Result<ToolRun> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .env("PAGER", "cat")
        .env("MANPAGER", "cat")
        .env("MANWIDTH", "78")
        .env_remove("MAN_KEEP_FORMATTING")
        .env("GROFF_NO_SGR", "1")
        .env("NO_COLOR", "1")
        .env("TERM", "dumb")
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env_remove("MANOPT")
        .env_remove("LESS");
    let output = command.output()?;
    Ok(ToolRun {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn find_executable(name: &str, path: &OsStr) -> Option<PathBuf> {
    for directory in std::env::split_paths(path) {
        if directory.as_os_str().is_empty() {
            continue;
        }
        let candidate = directory.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            for extension in ["exe", "cmd", "bat"] {
                let candidate = directory.join(format!("{name}.{extension}"));
                if is_executable_file(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_MAN: &str = "LS(1)                            User Commands\n\nNAME\n       ls - list directory contents\n\nSYNOPSIS\n       ls [OPTION]... [FILE]...\n\nDESCRIPTION\n       List information about the FILEs (the current directory by default).\n       Sort entries alphabetically.\n\nOPTIONS\n       -a, --all\n              do not ignore entries starting with .\n\n       -l     use a long listing format\n\nSEE ALSO\n       full documentation <https://example.invalid/ls>\n";

    #[test]
    fn parses_command_names_and_ignores_arguments() {
        let query = parse_command("  ls -la --color=auto  ").unwrap();
        assert_eq!(query.command, "ls");
        assert_eq!(query.input, "ls -la --color=auto");
        assert_eq!(parse_command("'grep' -n foo").unwrap().command, "grep");
        assert_eq!(parse_command("git status").unwrap().command, "git");
    }

    #[test]
    fn rejects_empty_oversized_unsafe_and_invalid_input() {
        assert_eq!(parse_command("   "), Err(ExplainError::EmptyInput));
        assert_eq!(
            parse_command(&"a".repeat(MAX_INPUT_CHARS + 1)),
            Err(ExplainError::InputTooLong)
        );
        for unsafe_input in [
            "ls; rm -rf /",
            "ls | cat",
            "ls && whoami",
            "$(id)",
            "`uname`",
            "ls > out",
            "ls\nwhoami",
            "ls\0x",
            "-rf",
            "../ls",
            "/usr/bin/ls",
            "ls;",
        ] {
            assert!(
                matches!(
                    parse_command(unsafe_input),
                    Err(ExplainError::UnsafeInput(_)) | Err(ExplainError::InvalidCommand)
                ),
                "expected unsafe input to be rejected: {unsafe_input:?}"
            );
        }
        assert_eq!(parse_command("..."), Err(ExplainError::InvalidCommand));
        assert!(matches!(
            parse_command("bad$name"),
            Err(ExplainError::UnsafeInput(_))
        ));
    }

    #[test]
    fn sanitizes_ansi_osc_backspaces_and_controls() {
        let raw = "\x1b[1mls\x1b[0m\x1b]0;title\x07\r\nline\t2\nnext\x00line";
        let clean = sanitize_terminal_text(raw);
        assert_eq!(clean, "ls\nline    2\nnextline");
        assert!(!clean.contains('\x1b'));
        assert!(!clean.contains('\x07'));
    }

    #[test]
    fn strips_overstrike_formatting() {
        let raw = "l\u{8}li\u{8}is\u{8}st";
        assert_eq!(sanitize_terminal_text(raw), "list");
    }

    #[test]
    fn extracts_concise_man_sections() {
        let summary = extract_man_summary(SAMPLE_MAN);
        assert_eq!(
            summary.name.as_deref(),
            Some("ls - list directory contents")
        );
        assert_eq!(
            summary.synopsis.as_deref(),
            Some("ls [OPTION]... [FILE]...")
        );
        assert!(summary
            .description
            .as_deref()
            .unwrap()
            .contains("current directory by default"));
        assert!(summary.options.as_deref().unwrap().contains("--all"));
        assert!(summary.body.contains("NAME"));
        assert!(summary.body.contains("SYNOPSIS"));
        assert!(summary.body.contains("OPTIONS"));
        assert!(!summary.body.contains("SEE ALSO"));
        assert!(!summary.body.contains("example.invalid"));
    }

    #[test]
    fn man_summary_falls_back_when_sections_are_missing() {
        let summary = extract_man_summary("plain help output\nsecond line");
        assert_eq!(summary.name, None);
        assert_eq!(summary.body, "plain help output\nsecond line");
    }

    #[test]
    fn renders_tldr_output_and_extracts_title() {
        let explanation = build_tldr_explanation(
            "ls",
            "# ls\n\n> List directory contents.\n\n- Show all files:\n\n`ls -a`\n",
            Some("tealdeer 1.6.1".to_owned()),
        );
        assert_eq!(explanation.source, DocSource::Tldr);
        assert_eq!(explanation.title.as_deref(), Some("ls"));
        assert_eq!(explanation.version.as_deref(), Some("tealdeer 1.6.1"));
        assert!(explanation.body.contains("List directory contents"));
        assert!(explanation.body.contains("`ls -a`"));
    }

    #[test]
    fn bounds_output_by_lines_and_characters_on_unicode_boundaries() {
        let lines = (0..MAX_OUTPUT_LINES + 20)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let bounded = bound_output(&lines, MAX_OUTPUT_LINES, MAX_OUTPUT_CHARS);
        assert!(bounded.lines().count() <= MAX_OUTPUT_LINES);
        assert!(bounded.chars().count() <= MAX_OUTPUT_CHARS);
        assert!(bounded.contains("truncated"));

        let unicode = "é".repeat(100);
        let clipped = bound_output(&unicode, 10, 20);
        assert!(clipped.chars().count() <= 20);
        assert!(clipped.is_char_boundary(clipped.len()));

        let many = "x".repeat(1000);
        let clipped = bound_output(&many, 10, 25);
        assert!(clipped.chars().count() <= 25);
        assert!(clipped.is_char_boundary(clipped.len()));

        let long_line = "a".repeat(MAX_LINE_CHARS + 50);
        let clipped = bound_output(&long_line, 10, MAX_OUTPUT_CHARS);
        assert!(clipped.chars().count() <= MAX_LINE_CHARS);

        let tiny = bound_output("abcdefgh", 10, 4);
        assert_eq!(tiny, "abc…");
        assert_eq!(tiny.chars().count(), 4);
    }

    #[test]
    fn missing_tools_returns_actionable_guidance() {
        let error = lookup_command_with_tools("ls", &ToolPaths::default()).unwrap_err();
        assert_eq!(error, ExplainError::MissingTools);
        let guidance = error.guidance();
        assert!(guidance.contains("man"));
        assert!(guidance.contains("tldr"));
        assert!(guidance.contains("never use the network"));
    }

    #[test]
    fn unsafe_input_is_rejected_before_running_tools() {
        let tools = ToolPaths {
            man: Some(PathBuf::from("/bin/false")),
            tldr: None,
        };
        let error = lookup_command_with_tools("ls; rm -rf /", &tools).unwrap_err();
        assert!(matches!(error, ExplainError::UnsafeInput(_)));
    }

    #[cfg(unix)]
    #[test]
    fn missing_page_falls_back_with_actionable_guidance() {
        let tools = ToolPaths {
            man: Some(PathBuf::from("/bin/false")),
            tldr: Some(PathBuf::from("/bin/false")),
        };
        let error = lookup_command_with_tools("no-such-command-xyz", &tools).unwrap_err();
        assert_eq!(
            error,
            ExplainError::NotFound {
                command: "no-such-command-xyz".to_owned()
            }
        );
        let guidance = error.guidance();
        assert!(guidance.contains("No local man page"));
        assert!(guidance.contains("man -k"));
        assert!(guidance.contains("never use the network"));
    }

    #[cfg(unix)]
    fn write_fake_tool(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn successful_man_lookup_includes_source_version_and_summary() {
        let dir =
            std::env::temp_dir().join(format!("repterm-manpages-success-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let man = write_fake_tool(
            &dir,
            "man",
            r#"if [ "$1" = "--version" ]; then echo "man 9.9.9"; exit 0; fi
printf 'NAME\n       demo - demonstrate the demo\n\nSYNOPSIS\n       demo [OPTION]\n\nDESCRIPTION\n       Runs a local demonstration.\n'
"#,
        );
        let tools = ToolPaths {
            man: Some(man),
            tldr: None,
        };
        let explanation = lookup_command_with_tools("demo --flag", &tools).unwrap();
        assert_eq!(explanation.command, "demo");
        assert_eq!(explanation.source, DocSource::Man);
        assert_eq!(explanation.version.as_deref(), Some("man 9.9.9"));
        assert!(explanation.body.contains("demonstrate the demo"));
        assert!(explanation.body.contains("demo [OPTION]"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn missing_man_page_falls_back_to_offline_tldr_cache() {
        let dir =
            std::env::temp_dir().join(format!("repterm-manpages-tldr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tldr = write_fake_tool(
            &dir,
            "tldr",
            r#"if [ "$1" = "--version" ]; then echo "tealdeer 1.6.1"; exit 0; fi
if [ "$1" = "--help" ]; then printf 'Options:\n  --no-auto-update  Do not auto-update\n'; exit 0; fi
if [ "$1" != "--no-auto-update" ]; then exit 2; fi
printf '# demo\n\n> Demo command.\n\n- Run it:\n\n`demo`\n'
"#,
        );
        let tools = ToolPaths {
            man: Some(PathBuf::from("/bin/false")),
            tldr: Some(tldr),
        };
        let explanation = lookup_command_with_tools("demo", &tools).unwrap();
        assert_eq!(explanation.source, DocSource::Tldr);
        assert_eq!(explanation.version.as_deref(), Some("tealdeer 1.6.1"));
        assert_eq!(explanation.title.as_deref(), Some("demo"));
        assert!(explanation.body.contains("`demo`"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn supports_tlrc_offline_flag_and_skips_unsupported_clients() {
        let dir =
            std::env::temp_dir().join(format!("repterm-manpages-tlrc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tldr = write_fake_tool(
            &dir,
            "tldr",
            r#"if [ "$1" = "--help" ]; then printf 'Usage: tldr [OPTIONS] <COMMAND>\n  --offline  Read cache only\n'; exit 0; fi
if [ "$1" != "--offline" ]; then exit 2; fi
printf '# demo\n\n> Demo command.\n'
"#,
        );
        let tools = ToolPaths {
            man: Some(PathBuf::from("/bin/false")),
            tldr: Some(tldr),
        };
        let explanation = lookup_command_with_tools("demo", &tools).unwrap();
        assert_eq!(explanation.source, DocSource::Tldr);

        let unsupported = write_fake_tool(
            &dir,
            "tldr-unsupported",
            r#"if [ "$1" = "--help" ]; then echo "no offline flags"; exit 0; fi
exit 2
"#,
        );
        let tools = ToolPaths {
            man: None,
            tldr: Some(unsupported),
        };
        let error = lookup_command_with_tools("demo", &tools).unwrap_err();
        assert!(matches!(error, ExplainError::Failed(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn discovered_tool_paths_only_include_executables() {
        use std::os::unix::fs::PermissionsExt;

        let dir =
            std::env::temp_dir().join(format!("repterm-manpages-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let man = dir.join("man");
        std::fs::write(&man, "#!/bin/sh\nexit 0\n").unwrap();
        let mut permissions = std::fs::metadata(&man).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&man, permissions).unwrap();
        let tldr = dir.join("tldr");
        std::fs::write(&tldr, "not executable").unwrap();

        let tools = ToolPaths::from_path(dir.as_os_str());
        assert_eq!(tools.man.as_deref(), Some(man.as_path()));
        assert_eq!(tools.tldr, None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
